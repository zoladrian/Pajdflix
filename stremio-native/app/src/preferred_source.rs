//! Confirmed identities are stored outside the downloaded movie cache.
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    sync::{Mutex, RwLock},
    time::{SystemTime, UNIX_EPOCH},
};
use stremio_core::{models::player::Selected, types::resource::StreamSource};

const TTL: u64 = 14 * 24 * 60 * 60;
pub(crate) const USER_REJECTED: &str = "user_rejected_source";
static PROFILE: RwLock<Option<String>> = RwLock::new(None);
static STORE: Mutex<Option<Store>> = Mutex::new(None);

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct Entry {
    name: String,
    updated_at: u64,
    source_id: Option<String>,
    retry_after: u64,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Store {
    schema_version: u32,
    entries: HashMap<String, Entry>,
    failures: HashMap<String, FailedAttempt>,
    rejected_releases: HashSet<String>,
    season_video_probes: HashMap<String, Vec<String>>,
}

pub(crate) fn season_probe_key(selection: &Selected) -> Option<String> {
    let request = selection.stream_request.as_ref()?;
    if request.path.r#type != "series" { return None; }
    let profile = PROFILE.read().ok()?.clone()?;
    Some(serde_json::json!([profile, request.path.id]).to_string())
}

pub(crate) fn season_probe_identity(selection: &Selected) -> Option<String> {
    let StreamSource::Torrent { info_hash, file_idx, .. } = &selection.stream.source else { return None; };
    Some(serde_json::json!([hex::encode(info_hash), file_idx]).to_string())
}

pub(crate) fn season_probes(key: &str) -> Vec<String> {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    load(&mut guard).season_video_probes.get(key).cloned().unwrap_or_default()
}

pub(crate) fn remember_season_probes(key: String, verified: Vec<String>) {
    if verified.is_empty() { return; }
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let store = load(&mut guard);
    let verified = crate::season_queue::best_three(verified,
        store.season_video_probes.get(&key).map(Vec::as_slice).unwrap_or_default());
    if store.season_video_probes.get(&key) != Some(&verified) {
        store.season_video_probes.insert(key, verified);
        save(store);
    }
}

#[derive(Deserialize, Serialize)]
struct FailedAttempt {
    failed_at: u64,
    retry_after: u64,
    reason: String,
    #[serde(default = "legacy_penalty")]
    penalty: u8,
    /// `AttemptAssessment::category`; absent in entries written before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    category: Option<String>,
}

fn legacy_penalty() -> u8 { 2 }

fn failure_key(configuration: &str, identity: &str) -> String {
    format!("{configuration}\n{identity}")
}

/// A torrent that never delivered its file list is dead for the whole title,
/// not just one episode: season packs are shared by every episode, and the
/// same info hash is often listed by several add-ons. Keyed by the title (all
/// other settings kept) and the bare info hash.
fn title_torrent_key(configuration: &str, identity: &str) -> Option<String> {
    let mut value = serde_json::from_str::<serde_json::Value>(configuration).ok()?;
    let content = value.get("content")?.as_str()?;
    let mut parts = content.splitn(3, ':');
    let title = format!("{}:{}", parts.next()?, parts.next()?);
    value["content"] = serde_json::Value::String(title);
    let hash = identity
        .split(':')
        .find(|part| part.len() == 40 && part.bytes().all(|byte| byte.is_ascii_hexdigit()))?;
    Some(format!("{value}\n#torrent:{}", hash.to_ascii_lowercase()))
}

fn title_torrent_penalty(store: &Store, configuration: &str, identity: &str, timestamp: u64) -> u8 {
    title_torrent_key(configuration, identity)
        .and_then(|key| store.failures.get(&key))
        .filter(|entry| entry.retry_after > timestamp)
        .map_or(0, |entry| entry.penalty)
}

fn source_cooling(store: &Store, configuration: &str, identity: &str, timestamp: u64) -> bool {
    source_penalty(store, configuration, identity, timestamp) > 0
}

fn source_penalty(store: &Store, configuration: &str, identity: &str, timestamp: u64) -> u8 {
    let attempt = store
        .failures
        .get(&failure_key(configuration, identity))
        .filter(|entry| entry.retry_after > timestamp)
        .map_or(0, |entry| entry.penalty);
    let remembered = store.entries.get(configuration).is_some_and(|entry| {
            entry.source_id.as_deref() == Some(identity) && entry.retry_after > timestamp
        });
    attempt
        .max(u8::from(remembered))
        .max(title_torrent_penalty(store, configuration, identity, timestamp))
}

fn rejection_active(store: &Store, configuration: &str, identity: &str, timestamp: u64) -> bool {
    store.failures.get(&failure_key(configuration, identity))
        .is_some_and(|entry| entry.reason == USER_REJECTED && entry.retry_after > timestamp)
}

pub fn set_profile_id(id: &str) {
    *PROFILE.write().unwrap_or_else(|e| e.into_inner()) = Some(id.to_owned());
}

fn path() -> std::path::PathBuf {
    crate::paths::get().root().join("preferred_sources.json")
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn load(guard: &mut Option<Store>) -> &mut Store {
    let store = guard.get_or_insert_with(|| {
        fs::read_to_string(path())
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default()
    });
    store.schema_version = 2;
    store
}

fn save(store: &Store) -> bool {
    let target = path();
    let temporary = target.with_extension("json.tmp");
    let result = (|| -> std::io::Result<()> {
        let text = serde_json::to_vec(store)?;
        let mut file = fs::File::create(&temporary)?;
        file.write_all(&text)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, &target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
        tracing::warn!("preferred_source_save_failed");
    }
    result.is_ok()
}

pub fn content_key_from_parts(meta_type: &str, meta_id: &str, video_id: Option<&str>) -> String {
    match video_id.filter(|id| !id.is_empty() && *id != meta_id) {
        Some(video) => format!("{meta_type}:{meta_id}:{video}"),
        None => format!("{meta_type}:{meta_id}"),
    }
}

pub fn content_key_from_selected(selected: &Selected) -> Option<String> {
    let meta = selected.meta_request.as_ref()?;
    Some(content_key_from_parts(
        &meta.path.r#type,
        &meta.path.id,
        selected.stream_request.as_ref().map(|r| r.path.id.as_str()),
    ))
}

pub fn identity(selected: &Selected) -> Option<String> {
    let provider = selected.stream_request.as_ref()?.base.host_str()?;
    match &selected.stream.source {
        StreamSource::Torrent {
            info_hash,
            file_idx: Some(index),
            ..
        } => Some(format!("{provider}:{}:{index}", hex::encode(info_hash))),
        // Add-ons such as Torrentio often omit fileIdx and let the server pick
        // the episode file by name. Without an identity such a source could
        // neither be remembered after it played nor penalized after it failed.
        // The configuration key already names the episode, so the hash is enough.
        StreamSource::Torrent {
            info_hash,
            file_idx: None,
            ..
        } => Some(format!("{provider}:{}", hex::encode(info_hash))),
        StreamSource::Url { url } if url.scheme() == "https" => Some(format!(
            "{provider}:url:{}",
            blake3::hash(url.as_str().as_bytes()).to_hex()
        )),
        _ => None,
    }
}

fn release_key(selected: &Selected) -> Option<String> {
    let profile = PROFILE.read().unwrap_or_else(|e| e.into_inner()).clone()?;
    let episode = selected.stream_request.as_ref().filter(|request| request.path.r#type == "series");
    let content = episode.map(|request| format!("series:{}", request.path.id))
        .or_else(|| content_key_from_selected(selected))
        .or_else(|| selected.stream_request.as_ref().map(|request| format!("{}:{}", request.path.r#type, request.path.id)))
        .unwrap_or_else(|| "direct".to_owned());
    let release = match &selected.stream.source {
        StreamSource::Torrent { info_hash, .. } => hex::encode(info_hash),
        StreamSource::Url { url } if matches!(url.scheme(), "http" | "https") =>
            format!("url:{}", blake3::hash(url.as_str().as_bytes()).to_hex()),
        _ => return None,
    };
    Some(serde_json::json!([profile, content, release]).to_string())
}

pub(crate) fn release_rejected(selected: &Selected) -> bool {
    let Some(key) = release_key(selected) else { return false; };
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    load(&mut guard).rejected_releases.contains(&key)
}

pub(crate) fn reject_releases(selections: &[Selected]) -> bool {
    let keys = selections.iter().filter_map(release_key).collect::<Vec<_>>();
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let store = load(&mut guard);
    let previous_count = store.rejected_releases.len();
    store.rejected_releases.extend(keys);
    previous_count != store.rejected_releases.len()
}

pub(crate) fn persist_rejected_releases() -> bool {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    save(load(&mut guard))
}

pub fn configuration(
    selected: &Selected,
    version: &str,
    quality: &str,
    provider: &str,
    access: &str,
) -> Option<String> {
    let profile = PROFILE.read().unwrap_or_else(|e| e.into_inner()).clone()?;
    Some(
        serde_json::json!({"profile":profile, "content":content_key_from_selected(selected)?,
        "version":version, "quality_policy":quality, "provider":provider, "access":access,
        "children":crate::config::with_config(|c| c.children_recommendations)})
        .to_string(),
    )
}

fn valid(entry: &Entry, timestamp: u64) -> bool {
    timestamp >= entry.updated_at
        && timestamp - entry.updated_at <= TTL
        && entry.retry_after <= timestamp
}

pub fn preferred(configuration: &str) -> Option<String> {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let store = load(&mut guard);
    let entry = store.entries.get(configuration)?;
    let identity = entry.source_id.as_ref()?;
    (valid(entry, now()) && !source_cooling(store, configuration, identity, now()))
        .then(|| identity.clone())
}

pub fn ranking_penalty(configuration: &str, identity: &str) -> u8 {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    source_penalty(load(&mut guard), configuration, identity, now())
}

pub(crate) fn rejected(configuration: &str, identity: &str) -> bool {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    rejection_active(load(&mut guard), configuration, identity, now())
}

/// Legacy release names remain weak ranking hints until playback confirms an identity.
/// Drop short/provider-like labels so they cannot override Smart ranking.
pub fn get(content_key: &str) -> Option<String> {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let entry = load(&mut guard).entries.get(content_key)?;
    let name = entry.name.trim();
    (entry.source_id.is_none()
        && valid(entry, now())
        && name.len() >= 16
        && !looks_like_provider_label(name))
    .then(|| name.to_owned())
}

fn looks_like_provider_label(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let words = lower.split_whitespace().count();
    words <= 2
        && [
            "torrentio",
            "knightcrawler",
            "mediafusion",
            "comet",
            "aiostreams",
            "stremio",
            "thepiratebay",
            "rarbg",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
}

pub fn remember_identity(configuration: &str, source_id: &str) -> bool {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let store = load(&mut guard);
    if rejection_active(store, configuration, source_id, now()) {
        return false;
    }
    store
        .failures
        .remove(&failure_key(configuration, source_id));
    // It played, so it is alive again for every episode of the title.
    if let Some(key) = title_torrent_key(configuration, source_id) {
        store.failures.remove(&key);
    }
    // Confirmed identity supersedes any legacy release-name hint for the same content.
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(configuration)
        && let Some(content) = value.get("content").and_then(|v| v.as_str())
    {
        store.entries.retain(|key, entry| {
            key != content || entry.source_id.is_some()
        });
    }
    store.entries.insert(
        configuration.to_owned(),
        Entry {
            source_id: Some(source_id.to_owned()),
            updated_at: now(),
            ..Entry::default()
        },
    );
    while store.entries.len() > 500 {
        let oldest = store
            .entries
            .iter()
            .min_by_key(|(_, e)| e.updated_at)
            .map(|(k, _)| k.clone());
        if let Some(key) = oldest {
            store.entries.remove(&key);
        }
    }
    save(store)
}

pub fn failure(configuration: &str, identity: &str, reason: &str, assessment: stream_ranking::startup::AttemptAssessment) {
    if assessment.cooldown_ms == 0 {
        return;
    }
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let store = load(&mut guard);
    let timestamp = now();
    if reason != USER_REJECTED && rejection_active(store, configuration, identity, timestamp) {
        return;
    }
    record_failure(store, configuration, identity, reason, assessment, timestamp);
    while store.failures.len() > 500 {
        let oldest = store
            .failures
            .iter()
            .min_by_key(|(_, entry)| entry.failed_at)
            .map(|(key, _)| key.clone());
        if let Some(key) = oldest {
            store.failures.remove(&key);
        }
    }
    save(store);
}

fn record_failure(
    store: &mut Store,
    configuration: &str,
    identity: &str,
    reason: &str,
    assessment: stream_ranking::startup::AttemptAssessment,
    timestamp: u64,
) {
    let entry = || FailedAttempt {
        failed_at: timestamp,
        retry_after: timestamp + assessment.cooldown_ms / 1_000,
        reason: reason.to_owned(),
        penalty: assessment.penalty,
        category: Some(assessment.category.to_owned()),
    };
    store.failures.insert(failure_key(configuration, identity), entry());
    if assessment.category == "no_metadata"
        && let Some(key) = title_torrent_key(configuration, identity)
    {
        store.failures.insert(key, entry());
    }
}

/// A source preview found the file list of this torrent: it is alive again,
/// so the "no metadata" penalty is lifted for every title and episode.
/// Other failures (no video data, user rejection) stay.
pub fn torrent_has_metadata(info_hash: &str) {
    let mut guard = STORE.lock().unwrap_or_else(|e| e.into_inner());
    let store = load(&mut guard);
    if lift_no_metadata(store, info_hash) {
        save(store);
    }
}

fn lift_no_metadata(store: &mut Store, info_hash: &str) -> bool {
    let hash = info_hash.to_ascii_lowercase();
    if hash.len() != 40 {
        return false;
    }
    let before = store.failures.len();
    store.failures.retain(|key, entry| {
        !(entry.category.as_deref() == Some("no_metadata") && key.to_ascii_lowercase().contains(&hash))
    });
    store.failures.len() != before
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn episode_keys_and_ttl() {
        assert_eq!(
            content_key_from_parts("series", "tt1", Some("tt1:1:2")),
            "series:tt1:tt1:1:2"
        );
        let entry = Entry {
            updated_at: 100,
            ..Entry::default()
        };
        assert!(valid(&entry, 100 + TTL));
        assert!(!valid(&entry, 101 + TTL));
        assert!(!valid(&entry, 99));
        assert!(!valid(
            &Entry {
                retry_after: 200,
                ..entry
            },
            150
        ));
    }
    #[test]
    fn migrates_legacy_name() {
        let store: Store =
            serde_json::from_str(r#"{"entries":{"movie:tt1":{"name":"old","updated_at":123}}}"#)
                .unwrap();
        assert!(store.entries["movie:tt1"].source_id.is_none());
        assert_eq!(store.entries["movie:tt1"].name, "old");
    }

    fn torrent_selection(file_idx: Option<u16>) -> Selected {
        use stremio_core::types::{
            addon::{ResourcePath, ResourceRequest},
            resource::{Stream, StreamBehaviorHints},
        };
        let mut info_hash = [0u8; 20];
        info_hash[0] = 0x4b;
        info_hash[19] = 0x10;
        Selected {
            stream: Stream {
                source: StreamSource::Torrent {
                    info_hash,
                    file_idx,
                    announce: Vec::new(),
                    file_must_include: Vec::new(),
                },
                name: None,
                description: None,
                thumbnail: None,
                subtitles: Vec::new(),
                behavior_hints: StreamBehaviorHints::default(),
            },
            stream_request: Some(ResourceRequest {
                base: url::Url::parse("https://torrentio.strem.fun/manifest.json").unwrap(),
                path: ResourcePath {
                    resource: "stream".into(),
                    r#type: "series".into(),
                    id: "tt7278862:1:3".into(),
                    extra: vec![],
                },
            }),
            meta_request: None,
            subtitles_path: None,
        }
    }

    #[test]
    fn torrent_without_file_index_still_has_an_identity() {
        let hash = "4b00000000000000000000000000000000000010";
        assert_eq!(
            identity(&torrent_selection(Some(3))).as_deref(),
            Some(format!("torrentio.strem.fun:{hash}:3").as_str())
        );
        // Regression: the KONTRAST release of "My Brilliant Friend" S01E03 played
        // but was never remembered because its stream had no fileIdx.
        assert_eq!(
            identity(&torrent_selection(None)).as_deref(),
            Some(format!("torrentio.strem.fun:{hash}").as_str())
        );
        assert_ne!(identity(&torrent_selection(None)), identity(&torrent_selection(Some(0))));
    }

    fn episode_configuration(episode: u8) -> String {
        serde_json::json!({"profile":"p", "content":format!("series:tt7278862:tt7278862:1:{episode}"),
            "version":"Napisy", "quality_policy":"auto", "provider":"", "access":"a", "children":false})
            .to_string()
    }

    #[test]
    fn a_torrent_without_metadata_is_ranked_behind_for_every_episode_and_provider() {
        use stream_ranking::startup::{TransferEvidence, assess_attempt};
        let hash = "d8e7f5406da5de210354cd4a007718c104a1189d";
        let comet = format!("comet.feels.legal:{hash}");
        let torrentio = format!("torrentio.strem.fun:{}:4", hash.to_ascii_uppercase());
        let (e2, e3) = (episode_configuration(2), episode_configuration(3));
        let mut store = Store::default();
        let dead = assess_attempt("torrent_engine_timeout", TransferEvidence::NoMetadata);
        record_failure(&mut store, &e2, &comet, "torrent_engine_timeout", dead, 1_000);
        let expires = 1_000 + dead.cooldown_ms / 1_000;
        assert_eq!(source_penalty(&store, &e2, &comet, 1_001), 2);
        assert_eq!(source_penalty(&store, &e3, &comet, 1_001), 2, "same pack, next episode");
        assert_eq!(source_penalty(&store, &e3, &torrentio, 1_001), 2, "same hash, other add-on");
        assert_eq!(source_penalty(&store, &e3, &torrentio, expires), 0, "only for a few hours");
        let other = "comet.feels.legal:07b0955da2bccffc2cd712d69f45e26f4bede9e6";
        assert_eq!(source_penalty(&store, &e3, other, 1_001), 0);
        let movie = serde_json::json!({"profile":"p","content":"movie:tt0137523"}).to_string();
        assert_eq!(source_penalty(&store, &movie, &comet, 1_001), 0, "other title");

        // A later preview finds its file list: the source is alive again everywhere,
        // while an unrelated failure of another kind stays.
        let empty = assess_attempt("video_start_timeout", TransferEvidence::Empty);
        record_failure(&mut store, &e3, other, "video_start_timeout", empty, 1_000);
        assert!(!lift_no_metadata(&mut store, "short"));
        assert!(lift_no_metadata(&mut store, &hash.to_ascii_uppercase()));
        assert_eq!(source_penalty(&store, &e2, &comet, 1_001), 0);
        assert_eq!(source_penalty(&store, &e3, &torrentio, 1_001), 0);
        assert_eq!(source_penalty(&store, &e3, other, 1_001), 2);
        assert!(!lift_no_metadata(&mut store, hash), "nothing left to lift");
    }

    #[test]
    fn an_ordinary_failure_stays_specific_to_its_episode() {
        use stream_ranking::startup::{TransferEvidence, assess_attempt};
        let id = "comet.feels.legal:d8e7f5406da5de210354cd4a007718c104a1189d";
        let mut store = Store::default();
        let empty = assess_attempt("video_start_timeout", TransferEvidence::Empty);
        record_failure(&mut store, &episode_configuration(2), id, "video_start_timeout", empty, 1_000);
        assert_eq!(source_penalty(&store, &episode_configuration(2), id, 1_001), 2);
        assert_eq!(source_penalty(&store, &episode_configuration(3), id, 1_001), 0);
        assert!(title_torrent_key("not json", id).is_none());
        assert!(title_torrent_key(&episode_configuration(2), "provider:url:abc").is_none());
    }

    #[test]
    fn weak_provider_labels_are_not_ranking_hints() {
        assert!(looks_like_provider_label("Torrentio 1080p"));
        assert!(!looks_like_provider_label(
            "Buddy.2026.1080p.AMZN.WEB-DL.DDP5.1.H.264-FLUX"
        ));
    }
}
