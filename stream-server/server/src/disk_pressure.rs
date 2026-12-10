//! Per-torrent storage failures shared by the embedded HTTP server and players.
use crate::{AppState, cache_cleaner, playback_cache};
use axum::{
    Json,
    extract::{MatchedPath, Request, State},
    http::{Method, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};
use enginefs::cache_space::{self, SYSTEM_RESERVE, Shortage};
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

const RECENT_TTL: Duration = Duration::from_secs(45);
static LAST: LazyLock<Mutex<HashMap<String, (Instant, Shortage)>>> =
    LazyLock::new(Default::default);
static CLEANUP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub fn recent(hash: &str) -> Option<Shortage> {
    let hash = hash.to_ascii_lowercase();
    if let Some(shortage) = cache_space::recent_write_shortage(&hash) {
        return Some(shortage);
    }
    LAST.lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&hash)
        .and_then(|(at, shortage)| (at.elapsed() <= RECENT_TTL).then_some(*shortage))
}

pub fn clear() {
    LAST.lock().unwrap_or_else(|e| e.into_inner()).clear();
    cache_space::clear_write_shortages();
}

// The outer preflight owns the retry. Its inner read lease has been released
// by the time it starts cleaning and replays this GET or HEAD.
pub(crate) fn stream_shortage(shortage: Shortage) -> Response {
    (StatusCode::INSUFFICIENT_STORAGE, axum::Extension(shortage)).into_response()
}

pub fn response(hash: &str, shortage: Shortage) -> Response {
    let key = hash.to_ascii_lowercase();
    let mut notes = LAST.lock().unwrap_or_else(|e| e.into_inner());
    notes.retain(|_, (at, _)| at.elapsed() <= RECENT_TTL);
    notes.insert(key, (Instant::now(), shortage));
    drop(notes);
    tracing::warn!(
        info_hash = hash,
        reason = "storage_full",
        available_bytes = shortage.available_bytes,
        required_bytes = shortage.required_bytes,
        "download_cache_disk_pressure"
    );
    (
        StatusCode::INSUFFICIENT_STORAGE,
        Json(serde_json::json!({
            "reason": "storage_full",
            "available_bytes": shortage.available_bytes,
            "required_bytes": shortage.required_bytes,
            "message": shortage.message(),
        })),
    )
        .into_response()
}

fn torrent_hash<'a>(matched_path: &str, uri_path: &'a str) -> Option<&'a str> {
    let route = uri_path.strip_prefix('/')?;
    let path = match matched_path {
        "/stream/{infoHash}/{fileIdx}" => route.strip_prefix("stream/")?,
        "/{infoHash}/{fileIdx}" | "/{infoHash}/create" => route,
        _ => return None,
    };
    let (hash, _) = path.split_once('/')?;
    playback_cache::valid_hash(hash).then_some(hash)
}

/// Runs after authentication and before the cache read lease or torrent open.
pub async fn preflight(State(state): State<AppState>, request: Request, next: Next) -> Response {
    preflight_with_reserve(state, request, next, SYSTEM_RESERVE).await
}

async fn preflight_with_reserve(
    state: AppState,
    request: Request,
    next: Next,
    reserve: u64,
) -> Response {
    let target = request
        .extensions()
        .get::<MatchedPath>()
        .and_then(|path| torrent_hash(path.as_str(), request.uri().path()))
        .map(str::to_ascii_lowercase);
    let Some(hash) = target else { return next.run(request).await; };
    let engine = state.stream_engine();
    let root = &engine.download_dir;
    let cleanup = |needed| {
        let state = &state;
        let hash = hash.as_str();
        async move {
            let queued = Instant::now();
            let _single_cleanup = CLEANUP.lock().await;
            let started = Instant::now();
            if cache_space::available(root).is_ok_and(|free| free < needed) {
                cache_cleaner::emergency_free_space_except(state, root, needed, Some(hash)).await;
            }
            tracing::info!(event = "playback_storage_cleanup", info_hash = %hash,
                queue_ms = started.duration_since(queued).as_millis() as u64,
                cleanup_ms = started.elapsed().as_millis() as u64);
        }
    };
    let checking = Instant::now();
    crate::startup_ranges::http_request_stage(&request, "checking_storage");
    let preflight = cache_space::check(root, reserve, cleanup(reserve)).await;
    let preflight_ms = checking.elapsed().as_millis() as u64;
    if preflight_ms >= 100 {
        tracing::info!(event = "playback_storage_preflight", info_hash = %hash, preflight_ms);
    }
    match preflight {
        Ok(Some(shortage)) => return response(&hash, shortage),
        Ok(None) => {}
        Err(error) => {
            tracing::error!(%error, path = %root.display(), "download cache space check failed");
            return (StatusCode::INTERNAL_SERVER_ERROR, "Nie udało się sprawdzić miejsca na cache pobierania.")
                .into_response();
        }
    }

    let retry = if matches!(*request.method(), Method::GET | Method::HEAD) {
        let mut retry = Request::new(axum::body::Body::empty());
        *retry.method_mut() = request.method().clone();
        *retry.uri_mut() = request.uri().clone();
        *retry.version_mut() = request.version();
        *retry.headers_mut() = request.headers().clone();
        *retry.extensions_mut() = request.extensions().clone();
        Some(retry)
    } else {
        None
    };
    let first = next.clone().run(request).await;
    let Some(shortage) = first.extensions().get::<Shortage>().copied() else { return first; };
    drop(first);
    if let Some(retry) = &retry { crate::startup_ranges::http_request_stage(retry, "cleaning_storage_for_retry"); }
    cleanup(shortage.required_bytes).await;
    let available_bytes = cache_space::available(root).unwrap_or(shortage.available_bytes);
    if let Some(retry) = retry
        && available_bytes >= shortage.required_bytes
    {
        let result = next.run(retry).await;
        return match result.extensions().get::<Shortage>() {
            Some(shortage) => response(&hash, *shortage),
            None => result,
        };
    }
    response(&hash, Shortage { available_bytes, ..shortage })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preflight_targets_only_torrent_opening_routes() {
        let hash = "ab".repeat(20);
        assert_eq!(
            torrent_hash("/{infoHash}/{fileIdx}", &format!("/{hash}/1")),
            Some(hash.as_str())
        );
        assert_eq!(
            torrent_hash("/stream/{infoHash}/{fileIdx}", &format!("/stream/{hash}/1")),
            Some(hash.as_str())
        );
        assert_eq!(
            torrent_hash("/{infoHash}/create", &format!("/{hash}/create")),
            Some(hash.as_str())
        );
        assert!(torrent_hash("/{infoHash}/stats.json", &format!("/{hash}/stats.json")).is_none());
        assert!(torrent_hash("/{infoHash}/{fileIdx}", "/invalid/0").is_none());
    }

    #[test]
    fn response_carries_structured_storage_failure_for_that_torrent() {
        let hash = "bc".repeat(20);
        let shortage = Shortage {
            available_bytes: 10,
            required_bytes: 512,
        };
        assert_eq!(
            response(&hash, shortage).status(),
            StatusCode::INSUFFICIENT_STORAGE
        );
        assert_eq!(recent(&hash), Some(shortage));
        assert!(recent(&"ba".repeat(20)).is_none());
    }

    #[tokio::test]
    async fn cleanup_precedes_read_lease_and_refusal_prevents_opening() {
        use axum::{
            Router,
            body::{Body, to_bytes},
            middleware,
            routing::get,
        };
        use std::sync::Arc;
        use tower::ServiceExt;

        let temp = tempfile::tempdir().unwrap();
        let engine = Arc::new(
            enginefs::EngineFS::new_disk_backed(
                temp.path().to_path_buf(),
                Default::default(),
                None,
            )
            .await
            .unwrap(),
        );
        let old = engine.download_dir.join("e1".repeat(20));
        tokio::fs::create_dir(&old).await.unwrap();
        tokio::fs::write(old.join("stale.mkv"), b"test")
            .await
            .unwrap();
        let mut state = AppState::new(engine, Default::default(), temp.path().join("config"));
        state.download_engine_disk_backed = true;
        let handler = Router::new()
            .route("/{infoHash}/{fileIdx}", get(|| async { StatusCode::OK }))
            .layer(middleware::from_fn(playback_cache::guard_request))
            .layer(middleware::from_fn_with_state(
                state,
                |State(state), request, next| async move {
                    preflight_with_reserve(state, request, next, u64::MAX).await
                },
            ));
        let hash = "d1".repeat(20);
        let request = Request::builder()
            .uri(format!("/{hash}/0"))
            .body(Body::empty())
            .unwrap();
        let result = handler.oneshot(request).await.unwrap();
        assert_eq!(result.status(), StatusCode::INSUFFICIENT_STORAGE);
        assert!(
            !old.exists(),
            "inactive payload must be cleaned before the request takes a read lease"
        );
        let body = to_bytes(result.into_body(), 4096).await.unwrap();
        let json = serde_json::from_slice::<serde_json::Value>(&body).unwrap();
        assert_eq!(json["reason"], "storage_full");
        assert_eq!(json["required_bytes"].as_u64(), Some(u64::MAX));
    }
}
