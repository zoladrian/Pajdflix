use crate::{ServerConfig, ServerHandle};
use jni::Env;
use jni::EnvUnowned;
use jni::objects::{JClass, JObject, JString};
use jni::sys::jstring;
use once_cell::sync::Lazy;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Mutex;

static SERVER_HANDLE: Lazy<Mutex<Option<ServerHandle>>> = Lazy::new(|| Mutex::new(None));

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_stremio_mobile_server_JniStreamingServerController_recentStorageFailureNative(
    mut env: EnvUnowned, _class: JClass, hash: JString,
) -> jstring {
    env.with_env(|env| -> jni::errors::Result<jstring> {
        let hash = hash.try_to_string(env)?;
        let Some(shortage) = crate::disk_pressure::recent(&hash) else { return Ok(std::ptr::null_mut()); };
        let payload = serde_json::json!({
            "available_bytes": shortage.available_bytes,
            "required_bytes": shortage.required_bytes,
            "message": shortage.message(),
        });
        Ok(env.new_string(payload.to_string())?.into_raw())
    }).resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_stremio_mobile_server_JniStreamingServerController_startupRangeFlagsNative(
    mut env: EnvUnowned, _class: JClass, hash: JString, file_index: i32, stall_ms: i64,
) -> i32 {
    env.with_env(|env| -> jni::errors::Result<i32> {
        let hash = hash.try_to_string(env)?;
        let window_ms = stall_ms.max(0) as u64;
        let progress = crate::startup_ranges::sample_in_window(
            &hash, usize::try_from(file_index).ok(), window_ms,
        );
        let flags = progress.flags(window_ms);
        // Mask 4 qualifies payload by volume. Mask 8 marks a reader ready for data.
        Ok(flags | ((flags & 1) << 2) | (i32::from(progress.reading) << 3))
    }).resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_stremio_mobile_server_JniStreamingServerController_startupRangeDiagnosticsNative(
    mut env: EnvUnowned, _class: JClass, hash: JString, file_index: i32,
) -> jstring {
    env.with_env(|env| -> jni::errors::Result<jstring> {
        let hash = hash.try_to_string(env)?;
        let progress = crate::startup_ranges::sample(&hash, usize::try_from(file_index).ok());
        let Some(range) = progress.requested_range else { return Ok(std::ptr::null_mut()); };
        Ok(env.new_string(serde_json::json!(range).to_string())?.into_raw())
    }).resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

#[cfg(target_os = "android")]
struct SourcePreview {
    token: i64,
    task: tokio::task::JoinHandle<()>,
    replies: std::collections::VecDeque<SourcePreviewReply>,
}

#[cfg(target_os = "android")]
enum SourcePreviewReply {
    Json(String),
    Preview(crate::source_preview::Outcome, bool),
    Done,
}

#[cfg(target_os = "android")]
// Wave/legacy batch and handoff can run together. Each kind keeps one request.
static SOURCE_PREVIEWS: Mutex<[Option<SourcePreview>; 2]> = Mutex::new([None, None]);

#[cfg(target_os = "android")]
#[derive(serde::Deserialize)]
#[serde(untagged)]
enum SourcePreviewRequest {
    Batch(Vec<crate::source_preview::Candidate>),
    Wave {
        previews: Vec<crate::source_preview::WaveCandidate>,
        fresh_payload_for_ms: u64,
        primary: Option<crate::source_preview::PreviewPrimary>,
        #[serde(default)]
        rescue: bool,
    },
    Handoff {
        primary_hash: String,
        candidates: Vec<crate::source_preview::HandoffCandidate>,
        remaining_ms: u64,
        zero_payload_primary: Option<crate::source_preview::PreviewPrimary>,
    },
}

#[cfg(target_os = "android")]
fn publish_preview_reply(token: i64, reply: SourcePreviewReply) -> bool {
    let mut requests = SOURCE_PREVIEWS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = requests.iter_mut().flatten().find(|entry| entry.token == token) else { return false; };
    entry.replies.push_back(reply);
    true
}

#[cfg(target_os = "android")]
fn cancel_preview(token: Option<i64>) {
    let mut requests = SOURCE_PREVIEWS.lock().unwrap_or_else(|e| e.into_inner());
    for slot in requests.iter_mut() {
        if slot.as_ref().is_some_and(|entry| token.is_none_or(|token| entry.token == token))
            && let Some(entry) = slot.take()
        {
            entry.task.abort();
        }
    }
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_stremio_mobile_server_JniStreamingServerController_startSourcePreviewNative(
    mut env: EnvUnowned, _class: JClass, token: i64, raw: JString,
) -> jni::sys::jboolean {
    env.with_env(|env| -> jni::errors::Result<jni::sys::jboolean> {
        let raw = raw.try_to_string(env)?;
        let Ok(request) = serde_json::from_str::<SourcePreviewRequest>(&raw) else {
            return Ok(false);
        };
        let server = SERVER_HANDLE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(server) = server.as_ref() else { return Ok(false); };
        let Some(state) = crate::GLOBAL_STATE.read().ok().and_then(|state| state.clone()) else {
            return Ok(false);
        };
        static ADMISSION: Lazy<anyhow::Result<()>> = Lazy::new(|| {
            crate::torrent_admission::install_preview(std::sync::Arc::new(|hash| Box::pin(async move {
                anyhow::ensure!(hash.is_some(), "Invalid torrent preview");
                Ok(())
            })))
        });
        if ADMISSION.is_err() { return Ok(false); }

        let mut requests = SOURCE_PREVIEWS.lock().unwrap_or_else(|e| e.into_inner());
        let slot = &mut requests[usize::from(matches!(&request, SourcePreviewRequest::Handoff { .. }))];
        if let Some(previous) = slot.take() { previous.task.abort(); }
        let task = server.runtime.spawn(async move {
            let result = match request {
                SourcePreviewRequest::Batch(candidates) =>
                    serde_json::to_string(&crate::source_preview::batch(&state, candidates).await),
                SourcePreviewRequest::Wave { previews, fresh_payload_for_ms, primary, rescue } => {
                    use stream_ranking::startup::PreviewSchedule;
                    let schedule = if rescue { PreviewSchedule::Rescue } else { PreviewSchedule::default() };
                    crate::source_preview::preview_wave(&state, previews, fresh_payload_for_ms, primary, schedule, |outcome, supplemental| {
                        publish_preview_reply(token, SourcePreviewReply::Preview(outcome, supplemental))
                    }).await;
                    publish_preview_reply(token, SourcePreviewReply::Done);
                    return;
                }
                SourcePreviewRequest::Handoff { primary_hash, candidates, remaining_ms, zero_payload_primary } =>
                    serde_json::to_string(&crate::source_preview::confirm_handoffs(
                        &state, &primary_hash, candidates, remaining_ms, zero_payload_primary.as_ref(), Default::default(),
                    ).await),
            };
            if let Ok(result) = result {
                publish_preview_reply(token, SourcePreviewReply::Json(result));
            }
        });
        *slot = Some(SourcePreview { token, task, replies: Default::default() });
        Ok(true)
    }).resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_stremio_mobile_server_JniStreamingServerController_takeSourcePreviewNative(
    mut env: EnvUnowned, _class: JClass, token: i64,
) -> jstring {
    env.with_env(|env| -> jni::errors::Result<jstring> {
        let reply = SOURCE_PREVIEWS.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().flatten()
            .find(|entry| entry.token == token).and_then(|entry| entry.replies.pop_front());
        let result = match reply {
            Some(SourcePreviewReply::Json(result)) => result,
            Some(SourcePreviewReply::Preview(outcome, supplemental)) => serde_json::json!({
                "age_ms": outcome.checked_at.elapsed().as_millis() as u64,
                "preview": outcome,
                "supplemental": supplemental,
            }).to_string(),
            Some(SourcePreviewReply::Done) => "null".to_owned(),
            None => return Ok(std::ptr::null_mut()),
        };
        Ok(env.new_string(result)?.into_raw())
    }).resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

#[cfg(target_os = "android")]
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_stremio_mobile_server_JniStreamingServerController_cancelSourcePreviewNative(
    _env: EnvUnowned, _class: JClass, token: i64,
) {
    cancel_preview(Some(token));
}

#[cfg(target_os = "android")]
fn init_android_tls_verifier(env: &mut Env, context: JObject) -> jni::errors::Result<()> {
    rustls_platform_verifier::android::init_with_env(env, context)
}

#[cfg(not(target_os = "android"))]
fn init_android_tls_verifier(_env: &mut Env, _context: JObject) -> jni::errors::Result<()> {
    Ok(())
}

#[unsafe(no_mangle)]
/// Starts the embedded server from a JVM native call.
///
/// # Safety
///
/// The JNI environment and object handles must be valid for the duration of
/// this call and must originate from the invoking JVM thread.
pub unsafe extern "C" fn Java_com_stremio_mobile_server_JniStreamingServerController_startServerNative(
    mut env: EnvUnowned,
    _class: JClass,
    context: JObject,
    config_dir: JString,
    cache_dir: JString,
    port: jni::sys::jint,
) -> jstring {
    env.with_env(|env| -> jni::errors::Result<jstring> {
        init_android_tls_verifier(env, context)?;

        let config_dir_str: String = match config_dir.try_to_string(env) {
            Ok(s) => s,
            Err(_) => {
                let _ = env.throw_new(
                    jni::jni_str!("java/lang/IllegalArgumentException"),
                    jni::jni_str!("Invalid configDir string"),
                );
                return Ok(std::ptr::null_mut());
            }
        };

        let cache_dir_str: String = match cache_dir.try_to_string(env) {
            Ok(s) => s,
            Err(_) => {
                let _ = env.throw_new(
                    jni::jni_str!("java/lang/IllegalArgumentException"),
                    jni::jni_str!("Invalid cacheDir string"),
                );
                return Ok(std::ptr::null_mut());
            }
        };

        let mut handle_lock = SERVER_HANDLE.lock().unwrap();
        if handle_lock.is_some() {
            let bound_addr = handle_lock.as_ref().unwrap().bound_http_addr();
            let url = format!("http://{}", bound_addr);
            return Ok(env.new_string(url)?.into_raw());
        }

        let mut cfg = ServerConfig::embedded();
        cfg.config_dir = Some(PathBuf::from(config_dir_str));
        cfg.cache_dir = Some(PathBuf::from(cache_dir_str));
        cfg.http_addr = SocketAddr::from(([127, 0, 0, 1], port as u16));
        cfg.init_logging = true;

        match crate::start(cfg) {
            Ok(handle) => {
                #[cfg(target_os = "android")]
                {
                    // The phone app starts a local server per playback source.
                    // Enable its head-and-tail reader before signing any player URL.
                    enginefs::backend::set_playback_assist_enabled(true);
                }
                let bound_addr = handle.bound_http_addr();
                let url = format!("http://{}", bound_addr);
                *handle_lock = Some(handle);
                Ok(env.new_string(url)?.into_raw())
            }
            Err(err) => {
                let err_msg = format!("Failed to start server: {}", err);
                let jni_err_msg = jni::strings::JNIString::from(err_msg);
                let _ = env.throw_new(jni::jni_str!("java/lang/RuntimeException"), jni_err_msg);
                Ok(std::ptr::null_mut())
            }
        }
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
/// Signs a loopback media URL with the session capability used by the local server.
///
/// # Safety
///
/// The JNI environment and string handle must originate from the invoking JVM thread.
pub unsafe extern "C" fn Java_com_stremio_mobile_server_JniStreamingServerController_authorizeLocalMediaUrlNative(
    mut env: EnvUnowned,
    _class: JClass,
    raw: JString,
) -> jstring {
    env.with_env(|env| -> jni::errors::Result<jstring> {
        let raw_str: String = match raw.try_to_string(env) {
            Ok(value) => value,
            Err(_) => {
                let _ = env.throw_new(
                    jni::jni_str!("java/lang/IllegalArgumentException"),
                    jni::jni_str!("Invalid media URL"),
                );
                return Ok(std::ptr::null_mut());
            }
        };
        match crate::security::authorize_local_media_url(&raw_str) {
            Ok(signed) => Ok(env.new_string(signed)?.into_raw()),
            Err(err) => {
                let message = jni::strings::JNIString::from(err.to_string());
                let _ = env.throw_new(jni::jni_str!("java/lang/IllegalStateException"), message);
                Ok(std::ptr::null_mut())
            }
        }
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}

#[unsafe(no_mangle)]
/// Stops the embedded server from a JVM native call.
///
/// # Safety
///
/// The JNI environment and class handle must originate from the invoking JVM
/// thread.
pub unsafe extern "C" fn Java_com_stremio_mobile_server_JniStreamingServerController_stopServerNative(
    _env: EnvUnowned,
    _class: JClass,
) {
    let mut handle_lock = SERVER_HANDLE.lock().unwrap();
    #[cfg(target_os = "android")]
    cancel_preview(None);
    if let Some(handle) = handle_lock.take() {
        let _ = handle.shutdown();
        let _ = handle.join();
    }
    crate::disk_pressure::clear();
}

#[unsafe(no_mangle)]
/// Returns the embedded server URL to a JVM native caller.
///
/// # Safety
///
/// The JNI environment and class handle must be valid for the duration of this
/// call and must originate from the invoking JVM thread.
pub unsafe extern "C" fn Java_com_stremio_mobile_server_JniStreamingServerController_getServerUrlNative(
    mut env: EnvUnowned,
    _class: JClass,
) -> jstring {
    env.with_env(|env| -> jni::errors::Result<jstring> {
        let handle_lock = SERVER_HANDLE.lock().unwrap();
        if let Some(handle) = handle_lock.as_ref() {
            let bound_addr = handle.bound_http_addr();
            let url = format!("http://{}", bound_addr);
            Ok(env.new_string(url)?.into_raw())
        } else {
            Ok(std::ptr::null_mut())
        }
    })
    .resolve::<jni::errors::ThrowRuntimeExAndDefault>()
}
