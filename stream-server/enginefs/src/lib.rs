use crate::engine::Engine;
use anyhow::Result;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tracing::debug;

pub mod backend;
pub mod cache;
pub mod cache_space;
pub mod disk_cache;
pub mod engine;
pub mod files;
pub mod hls;
pub mod hwaccel;
pub mod metadata_cache;
pub mod metadata_pins;
pub mod media_policy;
pub mod content_sniff;
pub mod source_file_review;
#[cfg(feature = "librqbit")]
pub mod source_preview;
pub mod file_scan;
pub mod piece_cache;
pub mod piece_waiter;
pub mod subtitles;
pub mod tracker_prober;
pub mod trackers;
pub mod torrent_admission;

// Re-export TrackerStorage for use by server crate
pub use trackers::TrackerStorage;

#[cfg(all(feature = "librqbit", not(feature = "libtorrent")))]
use crate::backend::librqbit::LibrqbitBackend;
#[cfg(feature = "libtorrent")]
use crate::backend::libtorrent::LibtorrentBackend;

use crate::backend::{
    BackendMemoryDiagnostics, HotFilePriorityPlan, TorrentBackend, TorrentFilePriorityPlan,
    TorrentHandle, TorrentSource,
};

const INACTIVE_TORRENT_REMOVE_TIMEOUT: Duration = Duration::from_secs(300); // 5 minutes
const INACTIVE_TORRENT_PAUSE_GRACE: Duration = Duration::from_secs(15);
/// Player polls /stats every ~2s while MPV is still loading. Those polls touch
/// last_accessed but do not open a byte stream, so without this window the
/// no-seed idle policy pauses the torrent mid-buffer and download drops to 0.
#[cfg(not(test))]
const STATS_POLL_KEEPALIVE: Duration = Duration::from_secs(90);
#[cfg(test)]
const STATS_POLL_KEEPALIVE: Duration = Duration::from_secs(1);
const HLS_PLAYBACK_LEASE_TTL: Duration = Duration::from_secs(300);
const LIBTORRENT_HLS_PLAYBACK_LEASE_TTL: Duration = Duration::from_secs(15);

static START_TIME: OnceLock<Instant> = OnceLock::new();

type EngineRegistry<H> = Arc<RwLock<HashMap<String, Arc<Engine<H>>>>>;
type EngineLocks = Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>;

pub fn now_secs() -> u64 {
    START_TIME.get_or_init(Instant::now).elapsed().as_secs()
}

fn hls_playback_lease_ttl_secs() -> u64 {
    HLS_PLAYBACK_LEASE_TTL.as_secs()
}

fn playback_lease_is_active(lease: &PlaybackLease, now: u64) -> bool {
    lease.expires_at_secs > now
}

fn recently_touched_within(last_accessed: u64, now: u64, window_secs: u64) -> bool {
    now.saturating_sub(last_accessed) < window_secs
}

fn recently_touched_for_stats(engine: &Engine<impl TorrentHandle>, now: u64) -> bool {
    recently_touched_within(
        engine.last_accessed.load(Ordering::SeqCst),
        now,
        STATS_POLL_KEEPALIVE.as_secs(),
    )
}

const DEFAULT_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://9.rarbg.com:2810/announce",
    "udp://tracker.openbittorrent.com:80/announce",
    "http://tracker.openbittorrent.com:80/announce",
    "udp://opentracker.i2p.rocks:6969/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://tracker.tiny-vps.com:6969/announce",
    "udp://tracker.moeking.me:6969/announce",
    "udp://ipv4.tracker.harry.lu:80/announce",
];

pub struct BackendEngineFS<B: TorrentBackend> {
    pub backend: Arc<B>,
    engines: EngineRegistry<B::Handle>,
    engine_open_locks: Arc<EngineLocks>,
    // A URL or blob without a known hash can add any torrent.
    unknown_source_gate: Arc<RwLock<()>>,
    tracker_manager: Arc<crate::trackers::TrackerManager>,
    pub cache_dir: std::path::PathBuf,
    pub download_dir: std::path::PathBuf,
    /// Track active streams per info_hash for legacy compatibility
    active_streams: Arc<RwLock<HashMap<String, usize>>>,
    /// Track active requests per specific streamed file so cleanup does not race probe retries.
    active_file_streams: Arc<RwLock<HashMap<(String, usize), usize>>>,
    /// Tracks the most recently active streamed file for legacy diagnostics.
    /// Active scheduling is driven by active_file_streams so several torrents can stream at once.
    active_file: Arc<RwLock<Option<(String, usize)>>>,
    /// HLS playback is made of short segment reads. A lease keeps the file wanted
    /// while the player is buffered and no response body is currently open.
    active_playback_leases: Arc<RwLock<HashMap<(String, usize), PlaybackLease>>>,
    /// For multi-file torrents, only the latest requested file is allowed to be
    /// wanted at a time. Single-file torrents bypass this selector.
    active_multifile_files: Arc<RwLock<HashMap<String, MultiFileActiveSelection>>>,
    priority_generation: Arc<AtomicU64>,
    /// Optional disk cache for persisting completed files
    disk_cache: Option<Arc<disk_cache::DiskCacheManager>>,
    /// When false, torrents are paused once their download completes.
    seeding_enabled: Arc<AtomicBool>,
    /// Optional head+index streaming assist. Default off; does not change the
    /// existing download path until the user enables it in settings.
    playback_assist_enabled: Arc<AtomicBool>,
}

#[derive(Debug, Clone)]
struct PlaybackLease {
    last_seen_secs: u64,
    expires_at_secs: u64,
}

#[derive(Debug, Clone)]
struct MultiFileActiveSelection {
    file_idx: usize,
    generation: u64,
    source: &'static str,
    last_seen_secs: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ActiveFileStreamSnapshot {
    pub info_hash: String,
    pub file_idx: usize,
    pub count: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ActiveFileSnapshot {
    pub info_hash: String,
    pub file_idx: usize,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ActivePlaybackLeaseSnapshot {
    pub info_hash: String,
    pub file_idx: usize,
    pub last_seen_secs: u64,
    pub expires_in_secs: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct MultiFileActiveSelectionSnapshot {
    pub info_hash: String,
    pub file_idx: usize,
    pub generation: u64,
    pub source: String,
    pub last_seen_secs: u64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct StreamActivitySnapshot {
    pub uptime_secs: u64,
    pub engine_count: usize,
    pub engine_active_streams: usize,
    pub active_file_priority_generation: u64,
    pub active_streams: HashMap<String, usize>,
    pub active_file_streams: Vec<ActiveFileStreamSnapshot>,
    pub active_file: Option<ActiveFileSnapshot>,
    pub active_playback_leases: Vec<ActivePlaybackLeaseSnapshot>,
    pub active_multifile_selections: Vec<MultiFileActiveSelectionSnapshot>,
    pub idle_paused_torrents: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EngineDiagnosticsSnapshot {
    pub uptime_secs: u64,
    pub streams: StreamActivitySnapshot,
    pub memory: BackendMemoryDiagnostics,
}

#[cfg(all(feature = "librqbit", not(feature = "libtorrent")))]
pub type EngineFS = BackendEngineFS<LibrqbitBackend>;

#[cfg(feature = "libtorrent")]
pub type EngineFS = BackendEngineFS<LibtorrentBackend>;

impl<B: TorrentBackend + 'static> BackendEngineFS<B> {
    pub fn new_with_backend(
        backend: B,
        restored_handles: HashMap<String, B::Handle>,
        cache_dir: std::path::PathBuf,
        download_dir: std::path::PathBuf,
    ) -> Self {
        Self::new_with_backend_and_storage(backend, restored_handles, cache_dir, download_dir, None)
    }

    pub fn new_with_backend_and_storage(
        backend: B,
        restored_handles: HashMap<String, B::Handle>,
        cache_dir: std::path::PathBuf,
        download_dir: std::path::PathBuf,
        tracker_storage: Option<Arc<dyn crate::trackers::TrackerStorage>>,
    ) -> Self {
        let mut engines_map = HashMap::new();
        for (hash, handle) in restored_handles {
            engines_map.insert(
                hash.clone(),
                Arc::new(Engine::new_with_handle(handle, &hash)),
            );
        }

        let engines = Arc::new(RwLock::new(engines_map));

        // Create tracker manager with or without storage
        let tracker_manager = match tracker_storage {
            Some(storage) => Arc::new(crate::trackers::TrackerManager::new_with_storage(storage)),
            None => Arc::new(crate::trackers::TrackerManager::new()),
        };

        let efs = Self {
            backend: Arc::new(backend),
            engines: engines.clone(),
            engine_open_locks: Arc::new(Mutex::new(HashMap::new())),
            unknown_source_gate: Arc::new(RwLock::new(())),
            tracker_manager,
            cache_dir,
            download_dir: download_dir.clone(),
            active_streams: Arc::new(RwLock::new(HashMap::new())),
            active_file_streams: Arc::new(RwLock::new(HashMap::new())),
            active_file: Arc::new(RwLock::new(None)),
            active_playback_leases: Arc::new(RwLock::new(HashMap::new())),
            active_multifile_files: Arc::new(RwLock::new(HashMap::new())),
            priority_generation: Arc::new(AtomicU64::new(0)),
            disk_cache: None,
            seeding_enabled: Arc::new(AtomicBool::new(!cfg!(feature = "secure"))),
            playback_assist_enabled: Arc::new(AtomicBool::new(false)),
        };

        let engines_clone = engines.clone();
        let backend_clone = efs.backend.clone();
        let engine_open_locks = efs.engine_open_locks.clone();
        let unknown_source_gate = efs.unknown_source_gate.clone();
        let active_streams_clone = efs.active_streams.clone();
        let active_file_streams_clone = efs.active_file_streams.clone();
        let active_file_clone = efs.active_file.clone();
        let active_playback_leases_clone = efs.active_playback_leases.clone();
        let active_multifile_files_clone = efs.active_multifile_files.clone();
        let seeding_flag = efs.seeding_enabled.clone();
        tokio::spawn(async move {
            loop {
                // Run fairly frequently so seeding stops promptly after the
                // user disables it; torrent removal is still gated by the much
                // longer inactivity timeout below, so this only changes how
                // quickly the seeding-disabled pause reacts.
                tokio::time::sleep(Duration::from_secs(15)).await;
                let mut to_remove = Vec::new();
                let now = now_secs();

                let expired_leases = {
                    let mut leases = active_playback_leases_clone.write().await;
                    let expired = leases
                        .iter()
                        .filter(|(_, lease)| !playback_lease_is_active(lease, now))
                        .map(|(key, _)| key.clone())
                        .collect::<Vec<_>>();
                    for key in &expired {
                        leases.remove(key);
                    }
                    expired
                };
                for (info_hash, file_idx) in expired_leases {
                    tracing::info!(
                        info_hash = %info_hash,
                        file_idx,
                        ttl_secs = hls_playback_lease_ttl_secs(),
                        "HLS playback lease expired"
                    );

                    let still_active = {
                        let streams = active_file_streams_clone.read().await;
                        streams
                            .get(&(info_hash.clone(), file_idx))
                            .copied()
                            .unwrap_or(0)
                            > 0
                    };
                    if still_active {
                        continue;
                    }

                    let active_selection = {
                        let mut selections = active_multifile_files_clone.write().await;
                        match selections.get(&info_hash).cloned() {
                            Some(selection) if selection.file_idx == file_idx => {
                                selections.remove(&info_hash);
                                tracing::info!(
                                    info_hash = %info_hash,
                                    file_idx,
                                    generation = selection.generation,
                                    reason = "hls-lease-expired",
                                    "multifile_active_file_cleared"
                                );
                                None
                            }
                            Some(selection) => Some(selection),
                            None => None,
                        }
                    };

                    {
                        let mut active = active_file_clone.write().await;
                        if let Some((ref h, idx)) = *active
                            && h == &info_hash
                            && idx == file_idx
                        {
                            *active = active_selection
                                .as_ref()
                                .map(|selection| (info_hash.clone(), selection.file_idx));
                        }
                    }

                    let engine = {
                        let engines = engines_clone.read().await;
                        engines.get(&info_hash).cloned()
                    };
                    if let Some(engine) = engine {
                        if engine.handle.manages_playback_lifecycle() {
                            // The libtorrent coordinator expires its own
                            // generation-scoped HLS lease and performs the
                            // acknowledged pause. Shared delayed cleanup must
                            // not race it.
                            continue;
                        }
                        let reconciled = Self::reconcile_multifile_engine(
                            engine.clone(),
                            active_selection
                                .as_ref()
                                .map(|selection| selection.file_idx),
                            None,
                            active_selection
                                .as_ref()
                                .map(|selection| selection.generation)
                                .unwrap_or(0),
                            "hls-lease-expired",
                        )
                        .await;
                        if reconciled {
                            continue;
                        }

                        if let Err(err) = engine.handle.clear_file_streaming(file_idx).await {
                            tracing::warn!(
                                info_hash = %info_hash,
                                file_idx,
                                error = %err,
                                "Failed to clear file priorities after HLS playback lease expired"
                            );
                        } else {
                            tracing::info!(
                                info_hash = %info_hash,
                                file_idx,
                                "Cleared file priorities after HLS playback lease expired"
                            );
                        }
                    }
                }

                {
                    let read = engines_clone.read().await;
                    for (hash, engine) in read.iter() {
                        let engine_active_streams = engine
                            .active_streams
                            .load(std::sync::atomic::Ordering::SeqCst);
                        let last = engine
                            .last_accessed
                            .load(std::sync::atomic::Ordering::SeqCst);
                        let age_secs = now.saturating_sub(last);
                        if age_secs <= INACTIVE_TORRENT_REMOVE_TIMEOUT.as_secs() {
                            continue;
                        }

                        let active_stream_count = {
                            let streams = active_streams_clone.read().await;
                            streams.get(hash).copied().unwrap_or(0)
                        };
                        let active_file_stream_count = {
                            let streams = active_file_streams_clone.read().await;
                            streams
                                .iter()
                                .filter(|((stream_hash, _), _)| stream_hash == hash)
                                .map(|(_, count)| *count)
                                .sum::<usize>()
                        };
                        let active_playback_lease_count = {
                            let leases = active_playback_leases_clone.read().await;
                            leases
                                .iter()
                                .filter(|((stream_hash, _), lease)| {
                                    stream_hash == hash && playback_lease_is_active(lease, now)
                                })
                                .count()
                        };
                        let active_file_matches = {
                            let active = active_file_clone.read().await;
                            active
                                .as_ref()
                                .map(|(stream_hash, _)| stream_hash == hash)
                                .unwrap_or(false)
                        };
                        let active_multifile_matches = {
                            let selections = active_multifile_files_clone.read().await;
                            selections.contains_key(hash)
                        };

                        let skip_reason = if engine_active_streams > 0 {
                            Some("engine_active_streams")
                        } else if active_stream_count > 0 {
                            Some("active_streams")
                        } else if active_file_stream_count > 0 {
                            Some("active_file_streams")
                        } else if active_playback_lease_count > 0 {
                            Some("active_playback_leases")
                        } else if active_file_matches {
                            Some("active_file")
                        } else if active_multifile_matches {
                            Some("active_multifile_file")
                        } else {
                            None
                        };

                        if let Some(skip_reason) = skip_reason {
                            tracing::debug!(
                                info_hash = %hash,
                                age_secs,
                                engine_active_streams,
                                active_stream_count,
                                active_file_stream_count,
                                active_playback_lease_count,
                                active_multifile_matches,
                                removed = false,
                                skip_reason,
                                "Skipping inactive-engine cleanup"
                            );
                        } else {
                            tracing::debug!(
                                info_hash = %hash,
                                age_secs,
                                engine_active_streams,
                                active_stream_count,
                                active_file_stream_count,
                                active_playback_lease_count,
                                active_multifile_matches,
                                removed = true,
                                "Scheduling inactive-engine cleanup"
                            );
                            to_remove.push(hash.clone());
                        }
                    }
                }

                for hash in to_remove {
                    let _source_gate = unknown_source_gate.read().await;
                    let _retiring = Self::engine_lock(&engine_open_locks, &hash).lock_owned().await;
                    let engine = {
                        let engines = engines_clone.write().await;
                        let Some(engine) = engines.get(&hash) else { continue };
                        if Arc::strong_count(engine) > 1
                            || engine.active_streams.load(Ordering::SeqCst) > 0
                            || recently_touched_for_stats(engine, now_secs())
                        {
                            continue;
                        }
                        engine.retiring.store(true, Ordering::Relaxed);
                        engine.clone()
                    };
                    if let Err(e) = backend_clone.remove_torrent(&hash).await {
                        engine.retiring.store(false, Ordering::Relaxed);
                        tracing::warn!(info_hash = %hash, error = %e, "Failed to remove inactive torrent from backend");
                    } else {
                        engines_clone.write().await.remove(&hash);
                        tracing::info!(info_hash = %hash, "Removed inactive torrent from backend");
                    }
                }

                // Stop all torrent activity when seeding is disabled and no
                // playback is active. A later playback request resumes the
                // torrent before making its requested file wanted.
                if !seeding_flag.load(Ordering::Relaxed) {
                    let read = engines_clone.read().await.clone();
                    for (hash, engine) in read.iter() {
                        if engine.retiring.load(Ordering::Relaxed) || engine.handle.manages_playback_lifecycle() {
                            continue;
                        }
                        let hash_active = {
                            let streams = active_streams_clone.read().await;
                            streams.get(hash).copied().unwrap_or(0) > 0
                        };
                        let file_active = {
                            let streams = active_file_streams_clone.read().await;
                            streams
                                .iter()
                                .any(|((stream_hash, _), count)| stream_hash == hash && *count > 0)
                        };
                        let playback_active = {
                            let leases = active_playback_leases_clone.read().await;
                            leases.iter().any(|((stream_hash, _), lease)| {
                                stream_hash == hash && playback_lease_is_active(lease, now)
                            })
                        };
                        let multifile_active = {
                            let selections = active_multifile_files_clone.read().await;
                            selections.contains_key(hash)
                        };
                        let reader_active = engine.active_streams.load(Ordering::SeqCst) > 0;
                        if hash_active
                            || file_active
                            || playback_active
                            || multifile_active
                            || reader_active
                            || recently_touched_for_stats(engine, now)
                        {
                            continue;
                        }

                        // A magnet that is still fetching its info dictionary
                        // must remain connected to the swarm. Inactive engines
                        // are removed by the separate cleanup policy.
                        if !engine.handle.stats().await.has_metadata {
                            continue;
                        }

                        if engine.idle_paused.swap(true, Ordering::Relaxed) {
                            continue;
                        }

                        tracing::info!(
                            info_hash = %hash,
                            "torrent_paused_idle"
                        );
                        if let Err(e) = engine.handle.pause_torrent().await {
                            tracing::warn!(
                                info_hash = %hash,
                                error = %e,
                                "Failed to pause idle torrent"
                            );
                            engine.idle_paused.store(false, Ordering::Relaxed);
                        }
                    }
                }
            }
        });

        efs
    }

    pub async fn add_torrent(
        &self,
        source: TorrentSource,
        extra_trackers: Option<Vec<String>>,
    ) -> Result<Arc<Engine<B::Handle>>> {
        let trackers = self.trackers_for_torrent(extra_trackers).await;
        self.add_torrent_with_trackers(source, trackers).await
    }

    async fn trackers_for_torrent(&self, extra_trackers: Option<Vec<String>>) -> Vec<String> {
        // Start with default trackers
        let mut trackers: Vec<String> = DEFAULT_TRACKERS.iter().map(|s| s.to_string()).collect();

        // Add cached trackers from tracker manager (already ranked by RTT)
        let cached_trackers = self.tracker_manager.get_trackers().await;
        trackers.extend(cached_trackers);

        // Add any extra trackers provided
        if let Some(extra) = extra_trackers {
            trackers.extend(extra);
        }
        trackers.sort();
        trackers.dedup();

        debug!(count = trackers.len(), "Adding torrent with trackers");

        trackers
    }

    /// Explicit tracker selection for controlled swarms. All backend metadata
    /// and download-only policies remain mandatory.
    pub async fn add_torrent_with_trackers(
        &self,
        source: TorrentSource,
        trackers: Vec<String>,
    ) -> Result<Arc<Engine<B::Handle>>> {
        if let Some(hash) = crate::torrent_admission::source_hash(&source) {
            let _opening = Self::engine_lock(&self.engine_open_locks, &hash).lock_owned().await;
            self.add_torrent_to_registry(source, trackers).await
        } else {
            let _opening = self.unknown_source_gate.write().await;
            self.add_torrent_to_registry(source, trackers).await
        }
    }

    async fn add_torrent_to_registry(
        &self,
        source: TorrentSource,
        trackers: Vec<String>,
    ) -> Result<Arc<Engine<B::Handle>>> {
        let handle = self.backend.add_torrent(source, trackers).await?;
        Ok(self.register_engine(handle).await)
    }

    async fn register_engine(&self, handle: B::Handle) -> Arc<Engine<B::Handle>> {
        let info_hash = handle.info_hash();

        let mut engines = self.engines.write().await;
        if let Some(engine) = engines.get(&info_hash) {
            engine.touch();
            return engine.clone();
        }

        let engine = Arc::new(Engine::new_with_handle(handle, &info_hash));
        engines.insert(info_hash.clone(), engine.clone());
        engine
    }

    pub async fn open_playback_file(
        &self,
        info_hash: &str,
        trackers: Vec<String>,
        select: &crate::backend::SelectPlaybackFile<'_>,
    ) -> Result<(Arc<Engine<B::Handle>>, usize)> {
        let info_hash = info_hash.to_ascii_lowercase();
        let _source_gate = self.unknown_source_gate.read().await;
        let lock = Self::engine_lock(&self.engine_open_locks, &info_hash);
        let _opening = lock.lock().await;
        let engine = match self.get_engine(&info_hash).await {
            Some(engine) => engine,
            None => {
                let source = TorrentSource::Url(format!("magnet:?xt=urn:btih:{info_hash}"));
                let trackers = self.trackers_for_torrent(Some(trackers)).await;
                let handle = self.backend.add_torrent_for_playback(source, trackers, select).await?;
                self.register_engine(handle).await
            }
        };
        let index = select(&engine.handle.get_files().await)?;
        engine.handle.select_playback_file(index).await?;
        Ok((engine, index))
    }

    pub async fn get_engine(&self, info_hash: &str) -> Option<Arc<Engine<B::Handle>>> {
        let engines = self.engines.read().await;
        let engine = engines.get(&info_hash.to_lowercase())
            .filter(|engine| !engine.retiring.load(Ordering::Relaxed))
            .cloned();
        if let Some(engine) = &engine {
            engine.touch();
        }
        engine
    }

    /// Returns the file picked by the HTTP route when there is one active file
    /// for this torrent. Multiple range requests for the same file count once.
    pub async fn active_read_file_index(&self, info_hash: &str) -> Option<usize> {
        let streams = self.active_file_streams.read().await;
        let mut files = streams.iter().filter_map(|((hash, index), count)| {
            (*count > 0 && hash.eq_ignore_ascii_case(info_hash)).then_some(*index)
        });
        let file = files.next()?;
        files.next().is_none().then_some(file)
    }

    /// Stats polls mean the player is still waiting on this torrent. Keep the
    /// swarm warm under the no-seed idle policy so download does not drop to 0
    /// before MPV opens a byte range.
    pub async fn keep_alive_for_stats(&self, info_hash: &str) {
        let Some(engine) = self.get_engine(info_hash).await else {
            return;
        };
        if !engine.idle_paused.load(Ordering::Relaxed) {
            return;
        }
        if let Err(err) = engine.handle.resume_torrent().await {
            tracing::warn!(
                info_hash = %info_hash,
                error = %err,
                "Failed to resume idle torrent for stats poll"
            );
            return;
        }
        engine.idle_paused.store(false, Ordering::Relaxed);
        tracing::info!(info_hash = %info_hash, "torrent_resumed_for_stats_poll");
    }

    pub async fn get_or_add_engine(&self, info_hash: &str) -> Result<Arc<Engine<B::Handle>>> {
        self.get_or_add_engine_with_trackers(info_hash, Vec::new()).await
    }

    pub async fn get_or_add_engine_with_trackers(
        &self,
        info_hash: &str,
        trackers: Vec<String>,
    ) -> Result<Arc<Engine<B::Handle>>> {
        if let Some(engine) = self.get_engine(info_hash).await {
            return Ok(engine);
        }
        let info_hash = info_hash.to_ascii_lowercase();
        let source = TorrentSource::Url(format!("magnet:?xt=urn:btih:{info_hash}"));
        if crate::torrent_admission::source_hash(&source).is_none() {
            return self.add_torrent(source, Some(trackers)).await;
        }
        let lock = Self::engine_lock(&self.engine_open_locks, &info_hash);
        let _opening = lock.lock().await;
        if let Some(engine) = self.get_engine(&info_hash).await {
            return Ok(engine);
        }
        let trackers = self.trackers_for_torrent(Some(trackers)).await;
        self.add_torrent_to_registry(source, trackers).await
    }

    fn engine_lock(locks: &EngineLocks, info_hash: &str) -> Arc<tokio::sync::Mutex<()>> {
        let mut locks = locks.lock().unwrap_or_else(|err| err.into_inner());
        locks.retain(|_, lock| lock.strong_count() > 0);
        let entry = locks.entry(info_hash.to_owned()).or_default();
        entry.upgrade().unwrap_or_else(|| {
            let lock = Arc::new(tokio::sync::Mutex::new(()));
            *entry = Arc::downgrade(&lock);
            lock
        })
    }

    pub async fn remove_engine(&self, info_hash: &str) {
        if let Err(error) = self.stop_torrent(info_hash).await {
            tracing::error!(%error, "Could not stop removed torrent; stopping the session");
            self.backend.stop_session().await;
        }
    }

    /// Retire idle engines left behind by failover while protecting readers
    /// and leases that belong to overlapping playback requests.
    pub async fn focus_playback_torrent(&self, keep_hash: &str) {
        let keep = keep_hash.to_lowercase();
        let victims: Vec<_> = self.engines.read().await.iter()
            .filter(|(hash, engine)| *hash != &keep && !engine.retiring.load(Ordering::Relaxed))
            .map(|(hash, _)| hash.clone())
            .collect();
        for hash in victims {
            match self.retire_unreferenced_engine(&hash).await {
                Ok(true) => tracing::debug!(info_hash = %hash, "retired idle playback engine"),
                Ok(false) => (),
                Err(error) => tracing::warn!(info_hash = %hash, %error, "could not retire idle playback engine"),
            }
        }
    }

    /// Any reader, probe or in-flight metadata owner keeps its Arc and
    /// prevents retirement.
    pub async fn retire_unreferenced_engine(&self, info_hash: &str) -> Result<bool> {
        self.retire_unreferenced_engine_then(info_hash, || Ok(true)).await
    }

    /// Run storage cleanup after retirement while this hash still cannot be reopened.
    pub async fn retire_unreferenced_engine_then(
        &self,
        info_hash: &str,
        cleanup: impl FnOnce() -> Result<bool> + Send + 'static,
    ) -> Result<bool> {
        let info_hash = info_hash.to_ascii_lowercase();
        let _source_gate = self.unknown_source_gate.clone().read_owned().await;
        let _retiring = Self::engine_lock(&self.engine_open_locks, &info_hash).lock_owned().await;
        let engine = {
            let engines = self.engines.write().await;
            let Some(engine) = engines.get(&info_hash) else {
                drop(engines);
                return cleanup();
            };
            if engine.active_streams.load(Ordering::SeqCst) > 0 || Arc::strong_count(engine) > 1 {
                return Ok(false);
            }
            let streams = self.active_streams.read().await;
            let file_streams = self.active_file_streams.read().await;
            let leases = self.active_playback_leases.read().await;
            if streams.get(&info_hash).copied().unwrap_or(0) > 0
                || file_streams.iter().any(|((hash, _), count)| hash == &info_hash && *count > 0)
                || leases.iter().any(|((hash, _), lease)| {
                    hash == &info_hash && playback_lease_is_active(lease, now_secs())
                })
            {
                return Ok(false);
            }
            // Keep the entry visible to cache cleanup until the backend is done.
            engine.retiring.store(true, Ordering::Relaxed);
            engine.clone()
        };
        let backend = self.backend.clone();
        let engines = self.engines.clone();
        // Finish the transaction even if the original request is cancelled.
        // Other hashes can be opened and sampled while the backend removes this one.
        tokio::spawn(async move {
            let (_source_gate, _retiring) = (_source_gate, _retiring);
            if let Err(error) = backend.remove_torrent(&info_hash).await {
                engine.retiring.store(false, Ordering::Relaxed);
                return Err(error);
            }
            engines.write().await.remove(&info_hash);
            cleanup()
        }).await?
    }

    /// Inspect backend torrents, not just the UI engine map. In-flight magnet
    /// metadata requests also require the OS kill switch: polling cannot stop
    /// every packet atomically when a route disappears.
    pub async fn session_torrent_hashes(&self) -> Vec<String> {
        self.backend.list_torrents().await
    }

    pub async fn stop_torrent(&self, info_hash: &str) -> Result<()> {
        let info_hash = info_hash.to_ascii_lowercase();
        let _source_gate = self.unknown_source_gate.read().await;
        let _stopping = Self::engine_lock(&self.engine_open_locks, &info_hash).lock_owned().await;
        self.backend.remove_torrent(&info_hash).await?;
        let mut engines = self.engines.write().await;
        engines.remove(&info_hash);
        Ok(())
    }

    pub async fn get_all_statistics(&self) -> HashMap<String, crate::backend::EngineStats> {
        let engines = self.engines.read().await.clone();
        let mut stats = HashMap::new();
        for (hash, engine) in engines {
            if engine.retiring.load(Ordering::Relaxed) {
                continue;
            }
            stats.insert(hash, engine.get_statistics().await);
        }
        stats
    }

    pub async fn list_engines(&self) -> Vec<String> {
        let engines = self.engines.read().await;
        engines.keys().cloned().collect()
    }

    pub async fn stream_activity_snapshot(&self) -> StreamActivitySnapshot {
        let engines = self.engines.read().await;
        let engine_count = engines.len();
        let engine_active_streams = engines
            .values()
            .map(|engine| {
                engine
                    .active_streams
                    .load(std::sync::atomic::Ordering::SeqCst)
            })
            .sum();
        let idle_paused_torrents = engines
            .iter()
            .filter(|(_, engine)| engine.idle_paused.load(Ordering::Relaxed))
            .map(|(hash, _)| hash.clone())
            .collect();
        drop(engines);

        let active_streams = self.active_streams.read().await.clone();
        let active_file_streams = self
            .active_file_streams
            .read()
            .await
            .iter()
            .map(|((info_hash, file_idx), count)| ActiveFileStreamSnapshot {
                info_hash: info_hash.clone(),
                file_idx: *file_idx,
                count: *count,
            })
            .collect();
        let active_file = self
            .active_file
            .read()
            .await
            .as_ref()
            .map(|(info_hash, file_idx)| ActiveFileSnapshot {
                info_hash: info_hash.clone(),
                file_idx: *file_idx,
            });
        let now = now_secs();
        let active_playback_leases = self
            .active_playback_leases
            .read()
            .await
            .iter()
            .filter(|(_, lease)| playback_lease_is_active(lease, now))
            .map(
                |((info_hash, file_idx), lease)| ActivePlaybackLeaseSnapshot {
                    info_hash: info_hash.clone(),
                    file_idx: *file_idx,
                    last_seen_secs: lease.last_seen_secs,
                    expires_in_secs: lease.expires_at_secs.saturating_sub(now),
                },
            )
            .collect();
        let active_multifile_selections = self
            .active_multifile_files
            .read()
            .await
            .iter()
            .map(|(info_hash, selection)| MultiFileActiveSelectionSnapshot {
                info_hash: info_hash.clone(),
                file_idx: selection.file_idx,
                generation: selection.generation,
                source: selection.source.to_string(),
                last_seen_secs: selection.last_seen_secs,
            })
            .collect();

        StreamActivitySnapshot {
            uptime_secs: now,
            engine_count,
            engine_active_streams,
            active_file_priority_generation: self.priority_generation.load(Ordering::Relaxed),
            active_streams,
            active_file_streams,
            active_file,
            active_playback_leases,
            active_multifile_selections,
            idle_paused_torrents,
        }
    }

    pub async fn diagnostics_snapshot(&self) -> EngineDiagnosticsSnapshot {
        let streams = self.stream_activity_snapshot().await;
        let memory = self.backend.memory_diagnostics().await;

        EngineDiagnosticsSnapshot {
            uptime_secs: now_secs(),
            streams,
            memory,
        }
    }

    /// Called when a stream starts for a torrent file.
    /// Several torrent files may be active at once; cleanup is per file stream.
    pub async fn on_stream_start(&self, info_hash: &str, file_idx: usize) {
        let info_hash = info_hash.to_lowercase();
        let native_lifecycle = self
            .get_engine(&info_hash)
            .await
            .is_some_and(|engine| engine.handle.manages_playback_lifecycle());
        if native_lifecycle {
            if let Some(engine) = self.get_engine(&info_hash).await {
                engine.touch();
            }
            *self.active_file.write().await = Some((info_hash.clone(), file_idx));
        } else {
            self.activate_file(&info_hash, file_idx, false, "stream")
                .await;
        }

        // Also update legacy active_streams counter
        {
            let mut streams = self.active_streams.write().await;
            let count = streams.entry(info_hash.clone()).or_insert(0);
            *count += 1;
        }
        {
            let mut streams = self.active_file_streams.write().await;
            let count = streams.entry((info_hash.clone(), file_idx)).or_insert(0);
            *count += 1;
        }

        tracing::debug!(
            "Stream started for {} file_idx={} (shared mode)",
            info_hash,
            file_idx
        );
    }

    async fn activate_file(
        &self,
        info_hash: &str,
        file_idx: usize,
        keep_file_downloading: bool,
        source: &'static str,
    ) {
        let mut is_multifile = false;
        if let Some(engine) = self.get_engine(info_hash).await {
            engine.touch();
            if engine.handle.manages_playback_lifecycle() {
                *self.active_file.write().await = Some((info_hash.to_string(), file_idx));
                return;
            }
            is_multifile = engine.handle.file_count().await > 1;

            // Any new playback activity must resume a torrent that was paused
            // by the idle seeding-disabled policy.
            if let Err(err) = engine.handle.resume_torrent().await {
                tracing::warn!(
                    info_hash = %info_hash,
                    file_idx,
                    error = %err,
                    source,
                    "Failed to resume torrent for active stream"
                );
            } else if engine.idle_paused.swap(false, Ordering::Relaxed) {
                tracing::info!(
                    info_hash = %info_hash,
                    file_idx,
                    source,
                    "torrent_resumed_for_stream"
                );
            }

            if keep_file_downloading
                && !is_multifile
                && let Err(err) = engine.handle.keep_file_downloading(file_idx).await
            {
                tracing::warn!(
                    info_hash = %info_hash,
                    file_idx,
                    error = %err,
                    source,
                    "Failed to keep HLS playback file downloading"
                );
            }
        }

        {
            let mut active = self.active_file.write().await;
            *active = Some((info_hash.to_string(), file_idx));
        }

        if is_multifile {
            self.activate_multifile_file(info_hash, file_idx, None, source)
                .await;
        }
    }

    pub async fn activate_multifile_file_for_playback(
        &self,
        info_hash: &str,
        file_idx: usize,
        hot_file: Option<HotFilePriorityPlan>,
        source: &'static str,
    ) {
        let info_hash = info_hash.to_lowercase();
        if self
            .get_engine(&info_hash)
            .await
            .is_some_and(|engine| engine.handle.manages_playback_lifecycle())
        {
            return;
        }
        self.activate_multifile_file(&info_hash, file_idx, hot_file, source)
            .await;
    }

    async fn activate_multifile_file(
        &self,
        info_hash: &str,
        file_idx: usize,
        hot_file: Option<HotFilePriorityPlan>,
        source: &'static str,
    ) {
        let Some(engine) = self.get_engine(info_hash).await else {
            return;
        };

        if engine.handle.file_count().await <= 1 {
            return;
        }

        let generation = self.priority_generation.fetch_add(1, Ordering::SeqCst) + 1;
        let now = now_secs();
        let previous_file_idx = {
            let mut selections = self.active_multifile_files.write().await;
            selections
                .insert(
                    info_hash.to_string(),
                    MultiFileActiveSelection {
                        file_idx,
                        generation,
                        source,
                        last_seen_secs: now,
                    },
                )
                .map(|selection| selection.file_idx)
        };

        {
            let mut leases = self.active_playback_leases.write().await;
            leases.retain(|(hash, idx), _| hash.as_str() != info_hash || *idx == file_idx);
        }
        {
            let mut streams = self.active_file_streams.write().await;
            streams.retain(|(hash, idx), _| hash.as_str() != info_hash || *idx == file_idx);
        }
        {
            let mut active = self.active_file.write().await;
            *active = Some((info_hash.to_string(), file_idx));
        }

        engine.touch();
        if let Err(err) = engine.handle.resume_torrent().await {
            tracing::warn!(
                info_hash = %info_hash,
                file_idx,
                generation,
                error = %err,
                source,
                "Failed to resume torrent for multi-file active file"
            );
        } else {
            engine.idle_paused.store(false, Ordering::Relaxed);
        }

        Self::reconcile_multifile_engine(engine, Some(file_idx), hot_file, generation, source)
            .await;

        tracing::debug!(
            info_hash = %info_hash,
            file_idx,
            previous_file_idx,
            generation,
            source,
            "multifile_active_file_selected"
        );
    }

    async fn reconcile_multifile_engine(
        engine: Arc<Engine<B::Handle>>,
        active_file: Option<usize>,
        hot_file: Option<HotFilePriorityPlan>,
        generation: u64,
        reason: &'static str,
    ) -> bool {
        if engine.handle.manages_playback_lifecycle() {
            return true;
        }
        if engine.handle.file_count().await <= 1 {
            return false;
        }

        if let Err(err) = engine
            .handle
            .reconcile_file_priorities(TorrentFilePriorityPlan {
                active_file,
                hot_file,
                generation,
                reason,
            })
            .await
        {
            tracing::warn!(
                info_hash = %engine.info_hash,
                generation,
                reason,
                error = %err,
                "Failed to reconcile multi-file priorities"
            );
        }

        true
    }

    /// Refresh an HLS playback lease. HLS segment reads are short-lived, so this
    /// keeps the requested file wanted while the player is buffered.
    pub async fn refresh_hls_playback(
        &self,
        info_hash: &str,
        file_idx: usize,
        source: &'static str,
    ) {
        let info_hash = info_hash.to_lowercase();
        let now = now_secs();
        let engine = self.get_engine(&info_hash).await;
        let native_lifecycle = engine
            .as_ref()
            .is_some_and(|engine| engine.handle.manages_playback_lifecycle());
        let ttl = if native_lifecycle {
            LIBTORRENT_HLS_PLAYBACK_LEASE_TTL
        } else {
            HLS_PLAYBACK_LEASE_TTL
        };
        {
            let mut leases = self.active_playback_leases.write().await;
            leases.insert(
                (info_hash.clone(), file_idx),
                PlaybackLease {
                    last_seen_secs: now,
                    expires_at_secs: now.saturating_add(ttl.as_secs()),
                },
            );
        }

        if let Some(engine) = engine {
            engine.touch();
            if native_lifecycle {
                *self.active_file.write().await = Some((info_hash.clone(), file_idx));
                if let Err(error) = engine.handle.refresh_hls_activity(file_idx, source).await {
                    tracing::warn!(
                        info_hash = %info_hash,
                        file_idx,
                        source,
                        %error,
                        "Failed to refresh libtorrent HLS playback"
                    );
                }
            } else {
                self.activate_file(&info_hash, file_idx, true, source).await;
            }
        }

        tracing::debug!(
            info_hash = %info_hash,
            file_idx,
            source,
            ttl_secs = ttl.as_secs(),
            "HLS playback lease refreshed"
        );
    }

    /// Refresh a lease only if playback is already known to be active. This is
    /// used by stats.json so a progress poll cannot create a new download.
    pub async fn refresh_existing_hls_playback(
        &self,
        info_hash: &str,
        file_idx: usize,
        source: &'static str,
    ) -> bool {
        let info_hash = info_hash.to_lowercase();
        let now = now_secs();
        let engine = self.get_engine(&info_hash).await;
        let native_lifecycle = engine
            .as_ref()
            .is_some_and(|engine| engine.handle.manages_playback_lifecycle());
        let ttl = if native_lifecycle {
            LIBTORRENT_HLS_PLAYBACK_LEASE_TTL
        } else {
            HLS_PLAYBACK_LEASE_TTL
        };
        let refreshed = {
            let mut leases = self.active_playback_leases.write().await;
            let key = (info_hash.clone(), file_idx);
            match leases.get_mut(&key) {
                Some(lease) if playback_lease_is_active(lease, now) => {
                    lease.last_seen_secs = now;
                    lease.expires_at_secs = now.saturating_add(ttl.as_secs());
                    true
                }
                Some(_) => {
                    leases.remove(&key);
                    false
                }
                None => false,
            }
        };

        if refreshed {
            if let Some(engine) = engine {
                if native_lifecycle {
                    engine.touch();
                    if let Err(error) = engine.handle.refresh_hls_activity(file_idx, source).await {
                        tracing::warn!(
                            info_hash = %info_hash,
                            file_idx,
                            source,
                            %error,
                            "Failed to refresh existing libtorrent HLS playback"
                        );
                    }
                } else {
                    self.activate_file(&info_hash, file_idx, true, source).await;
                }
            }
            tracing::debug!(
                info_hash = %info_hash,
                file_idx,
                source,
                "Existing HLS playback lease refreshed"
            );
        }

        refreshed
    }

    /// End an HLS playback lease immediately when the client sends an explicit
    /// destroy signal. Silent page closes are handled by lease expiry.
    pub async fn end_hls_playback(&self, info_hash: &str, file_idx: usize, reason: &'static str) {
        let info_hash = info_hash.to_lowercase();
        let removed = {
            let mut leases = self.active_playback_leases.write().await;
            leases.remove(&(info_hash.clone(), file_idx)).is_some()
        };

        let engine = self.get_engine(&info_hash).await;
        let native_lifecycle = engine
            .as_ref()
            .is_some_and(|engine| engine.handle.manages_playback_lifecycle());

        if removed || native_lifecycle {
            tracing::info!(
                info_hash = %info_hash,
                file_idx,
                reason,
                "HLS playback lease ended"
            );
            if let Some(engine) = engine
                && native_lifecycle
            {
                if let Err(error) = engine.handle.end_hls_activity(file_idx, reason).await {
                    tracing::warn!(
                        info_hash = %info_hash,
                        file_idx,
                        reason,
                        %error,
                        "Failed to end libtorrent HLS playback"
                    );
                }
                return;
            }
            self.schedule_file_cleanup(info_hash.clone(), file_idx)
                .await;
            self.schedule_torrent_pause(info_hash);
        }
    }

    /// Called when a stream ends for a torrent file
    pub async fn on_stream_end(&self, info_hash: &str, file_idx: usize) {
        let info_hash = info_hash.to_lowercase();

        let hash_streams_remaining = {
            let mut streams = self.active_streams.write().await;
            if let Some(count) = streams.get_mut(&info_hash) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    streams.remove(&info_hash);
                    0
                } else {
                    *count
                }
            } else {
                0
            }
        };

        let file_streams_remaining = {
            let mut streams = self.active_file_streams.write().await;
            let key = (info_hash.clone(), file_idx);
            if let Some(count) = streams.get_mut(&key) {
                *count = count.saturating_sub(1);
                if *count == 0 {
                    streams.remove(&key);
                    0
                } else {
                    *count
                }
            } else {
                0
            }
        };

        let native_lifecycle = if let Some(engine) = self.get_engine(&info_hash).await {
            // Reset idle age so removal happens after the stream becomes
            // inactive, not after the stream originally started.
            engine.touch();
            engine.handle.manages_playback_lifecycle()
        } else {
            false
        };

        if !native_lifecycle && hash_streams_remaining == 0 && file_streams_remaining == 0 {
            self.schedule_torrent_pause(info_hash.clone());
        }

        if !native_lifecycle && file_streams_remaining == 0 {
            self.schedule_file_cleanup(info_hash.clone(), file_idx)
                .await;
        }

        let remaining = self.active_streams.read().await.values().sum::<usize>();
        tracing::debug!(
            "Stream ended for {} file_idx={}, total active streams: {}, file streams remaining: {}",
            info_hash,
            file_idx,
            remaining,
            file_streams_remaining
        );
    }

    /// Promptly pause an idle torrent shortly after the last stream on it ends
    /// when seeding is disabled. A later playback request resumes it before
    /// selecting the requested file.
    fn schedule_torrent_pause(&self, info_hash: String) {
        // Dropping a Tokio JoinHandle detaches the task instead of cancelling it.
        drop(self.schedule_torrent_pause_after(info_hash, INACTIVE_TORRENT_PAUSE_GRACE));
    }

    fn schedule_torrent_pause_after(
        &self,
        info_hash: String,
        delay: Duration,
    ) -> tokio::task::JoinHandle<()> {
        let engines = self.engines.clone();
        let active_streams = self.active_streams.clone();
        let active_file_streams = self.active_file_streams.clone();
        let active_playback_leases = self.active_playback_leases.clone();
        let active_multifile_files = self.active_multifile_files.clone();
        let seeding_enabled = self.seeding_enabled.clone();

        tokio::spawn(async move {
            tokio::time::sleep(delay).await;

            if seeding_enabled.load(Ordering::Relaxed) {
                return;
            }

            let hash_active = {
                let streams = active_streams.read().await;
                streams.get(&info_hash).copied().unwrap_or(0) > 0
            };
            let file_active = {
                let streams = active_file_streams.read().await;
                streams
                    .iter()
                    .any(|((hash, _), count)| hash == &info_hash && *count > 0)
            };
            let playback_active = {
                let now = now_secs();
                let leases = active_playback_leases.read().await;
                leases.iter().any(|((hash, _), lease)| {
                    hash == &info_hash && playback_lease_is_active(lease, now)
                })
            };
            let multifile_active = {
                let selections = active_multifile_files.read().await;
                selections.contains_key(&info_hash)
            };
            if hash_active || file_active || playback_active || multifile_active {
                tracing::debug!(
                    info_hash = %info_hash,
                    hash_active,
                    file_active,
                    playback_active,
                    multifile_active,
                    "Skipping idle pause because stream activity resumed"
                );
                return;
            }

            let engine = {
                let engines = engines.read().await;
                engines.get(&info_hash).cloned()
            };
            if let Some(engine) = engine {
                let reader_active = engine.active_streams.load(Ordering::SeqCst) > 0;
                if reader_active {
                    tracing::debug!(
                        info_hash = %info_hash,
                        reader_active,
                        "Skipping idle pause because a file or metadata reader is active"
                    );
                    return;
                }
                let now = now_secs();
                if recently_touched_for_stats(&engine, now) {
                    tracing::debug!(
                        info_hash = %info_hash,
                        "Skipping idle pause because stats/playback touched the torrent recently"
                    );
                    return;
                }
                if !engine.handle.stats().await.has_metadata {
                    tracing::debug!(
                        info_hash = %info_hash,
                        "Skipping idle pause while torrent metadata is unresolved"
                    );
                    return;
                }
                engine.touch();
                if engine.idle_paused.swap(true, Ordering::Relaxed) {
                    return;
                }
                tracing::info!(
                    info_hash = %info_hash,
                    "torrent_paused_idle"
                );
                if let Err(err) = engine.handle.pause_torrent().await {
                    tracing::warn!(
                        info_hash = %info_hash,
                        error = %err,
                        "Failed to pause inactive torrent after grace period"
                    );
                    engine.idle_paused.store(false, Ordering::Relaxed);
                }
            }
        })
    }

    async fn schedule_file_cleanup(&self, info_hash: String, file_idx: usize) {
        drop(
            self.schedule_file_cleanup_after(info_hash, file_idx, Duration::from_secs(5))
                .await,
        );
    }

    async fn schedule_file_cleanup_after(
        &self,
        info_hash: String,
        file_idx: usize,
        delay: Duration,
    ) -> Option<tokio::task::JoinHandle<()>> {
        if self
            .get_engine(&info_hash)
            .await
            .is_some_and(|engine| engine.handle.manages_playback_lifecycle())
        {
            return None;
        }
        let engines = self.engines.clone();
        let active_file = self.active_file.clone();
        let active_file_streams = self.active_file_streams.clone();
        let active_playback_leases = self.active_playback_leases.clone();
        let active_multifile_files = self.active_multifile_files.clone();
        let scheduled_generation = {
            let selections = self.active_multifile_files.read().await;
            selections
                .get(&info_hash)
                .filter(|selection| selection.file_idx == file_idx)
                .map(|selection| selection.generation)
        };

        Some(tokio::spawn(async move {
            tokio::time::sleep(delay).await;

            let key = (info_hash.clone(), file_idx);
            let still_active = {
                let streams = active_file_streams.read().await;
                streams.get(&key).copied().unwrap_or(0) > 0
            };
            if still_active {
                tracing::debug!(
                    "Skipping delayed cleanup for {} idx={} because a new stream started",
                    info_hash,
                    file_idx
                );
                return;
            }
            let playback_active = {
                let now = now_secs();
                let leases = active_playback_leases.read().await;
                leases
                    .get(&key)
                    .map(|lease| playback_lease_is_active(lease, now))
                    .unwrap_or(false)
            };
            if playback_active {
                tracing::info!(
                    info_hash = %info_hash,
                    file_idx,
                    "Skipping delayed cleanup because HLS playback lease is active"
                );
                return;
            }

            let active_selection = {
                let mut selections = active_multifile_files.write().await;
                match selections.get(&info_hash).cloned() {
                    Some(selection) if selection.file_idx == file_idx => {
                        if scheduled_generation == Some(selection.generation) {
                            selections.remove(&info_hash);
                            tracing::info!(
                                info_hash = %info_hash,
                                file_idx,
                                generation = selection.generation,
                                reason = "delayed-cleanup",
                                "multifile_active_file_cleared"
                            );
                            None
                        } else {
                            tracing::debug!(
                                info_hash = %info_hash,
                                file_idx,
                                scheduled_generation,
                                active_generation = selection.generation,
                                "Skipping delayed cleanup because multi-file selection is newer"
                            );
                            return;
                        }
                    }
                    Some(selection) => Some(selection),
                    None => None,
                }
            };

            {
                let mut active = active_file.write().await;
                if let Some((ref h, idx)) = *active
                    && h == &info_hash
                    && idx == file_idx
                {
                    tracing::info!(
                        "Delayed cleanup: clearing active file for {} file_idx={}",
                        info_hash,
                        file_idx
                    );
                    *active = active_selection
                        .as_ref()
                        .map(|selection| (info_hash.clone(), selection.file_idx));
                }
            }

            let engine = {
                let engines = engines.read().await;
                engines.get(&info_hash).cloned()
            };
            if let Some(engine) = engine {
                let reconciled = Self::reconcile_multifile_engine(
                    engine.clone(),
                    active_selection
                        .as_ref()
                        .map(|selection| selection.file_idx),
                    None,
                    active_selection
                        .as_ref()
                        .map(|selection| selection.generation)
                        .or(scheduled_generation)
                        .unwrap_or(0),
                    "delayed-cleanup",
                )
                .await;
                if reconciled {
                    tracing::info!(
                        info_hash = %info_hash,
                        file_idx,
                        active_file = active_selection.as_ref().map(|selection| selection.file_idx),
                        "Delayed cleanup: reconciled multi-file priorities"
                    );
                    return;
                }

                if let Err(e) = engine.handle.clear_file_streaming(file_idx).await {
                    tracing::warn!(
                        "Failed to clear file priorities for {} idx={}: {}",
                        info_hash,
                        file_idx,
                        e
                    );
                } else {
                    tracing::info!(
                        "Delayed cleanup: cleared file priorities for {} idx={}",
                        info_hash,
                        file_idx
                    );
                }
            }
        }))
    }

    /// Get a reference to the backend for direct access
    pub fn get_backend(&self) -> &Arc<B> {
        &self.backend
    }

    pub fn set_playback_assist_enabled(&self, enabled: bool) {
        self.playback_assist_enabled
            .store(enabled, Ordering::Relaxed);
        crate::backend::set_playback_assist_enabled(enabled);
        tracing::info!(enabled, "Playback assist setting updated");
    }

    pub fn playback_assist_enabled(&self) -> bool {
        self.playback_assist_enabled.load(Ordering::Relaxed)
    }
}

#[cfg(all(feature = "librqbit", not(feature = "libtorrent")))]
impl BackendEngineFS<LibrqbitBackend> {
    pub async fn new(
        root_dir: std::path::PathBuf,
        config: crate::backend::BackendConfig,
    ) -> Result<Self> {
        Self::new_with_storage(root_dir, config, None).await
    }

    pub async fn new_with_storage(
        root_dir: std::path::PathBuf,
        config: crate::backend::BackendConfig,
        storage: Option<Arc<dyn TrackerStorage>>,
    ) -> Result<Self> {
        Self::create(root_dir, config, storage, false).await
    }

    /// The application's playback engine. Unlike the other constructors (also
    /// used by tests) it follows `bt_enable_dht`, read once at start.
    pub async fn new_playback(root: std::path::PathBuf, config: crate::backend::BackendConfig,
        storage: Option<Arc<dyn TrackerStorage>>) -> Result<Self> {
        let dht = config.privacy.bt_enable_dht;
        Self::create(root, config, storage, dht).await
    }

    async fn create(
        root_dir: std::path::PathBuf,
        config: crate::backend::BackendConfig,
        storage: Option<Arc<dyn TrackerStorage>>,
        dht: bool,
    ) -> Result<Self> {
        anyhow::ensure!(config.privacy.bt_proxy_type == crate::backend::TorrentProxyType::None,
            "This download-only backend does not support the legacy proxy settings; refusing an unprotected fallback");
        anyhow::ensure!(config.privacy.bt_outgoing_interfaces.is_empty(),
            "Legacy outgoing-interface settings are unsupported; configure and verify the system VPN kill switch");
        let download_dir = root_dir.join("rqbit-downloads");
        let (backend, restored) = if dht {
            LibrqbitBackend::new_for_playback(download_dir.clone(), true).await?
        } else {
            LibrqbitBackend::new(download_dir.clone()).await?
        };
        Ok(Self::new_with_backend_and_storage(
            backend,
            restored,
            root_dir.join("cache"),
            download_dir,
            storage,
        ))
    }

    pub async fn new_disk_backed(root: std::path::PathBuf, config: crate::backend::BackendConfig,
        storage: Option<Arc<dyn TrackerStorage>>) -> Result<Self> {
        Self::new_with_storage(root, config, storage).await
    }

    pub fn set_seeding_enabled(&self, _enabled: bool) {
        self.seeding_enabled.store(false, Ordering::Relaxed);
    }
    pub fn seeding_enabled(&self) -> bool { false }
    pub async fn update_torrent_settings(&self, _speed: &crate::backend::TorrentSpeedProfile,
        _privacy: &crate::backend::TorrentPrivacyConfig) {
        tracing::warn!("Secure torrent session policies cannot be relaxed by runtime settings");
    }
    pub async fn update_speed_profile(&self, speed: &crate::backend::TorrentSpeedProfile) {
        self.update_torrent_settings(speed, &Default::default()).await;
    }
    pub async fn focus_torrent(&self, hash: &str) {
        if let Some(engine) = self.get_engine(hash).await {
            if let Err(error) = engine.handle.resume_torrent().await { tracing::warn!(%error, "resume failed"); }
        }
    }
    pub async fn pause_all_torrents(&self) {
        let engines: Vec<_> = self.engines.read().await.values().cloned().collect();
        for engine in engines { let _ = engine.handle.pause_torrent().await; }
    }
    pub async fn resume_all_torrents(&self) {
        let engines: Vec<_> = self.engines.read().await.values().cloned().collect();
        for engine in engines { let _ = engine.handle.resume_torrent().await; }
    }
    pub async fn set_streaming_mode(&self, _enabled: bool) {}
    pub async fn stop(&self) { self.backend.stop().await; }
}

#[cfg(feature = "libtorrent")]
impl BackendEngineFS<LibtorrentBackend> {
    pub async fn new(
        root_dir: std::path::PathBuf,
        config: crate::backend::BackendConfig,
    ) -> Result<Self> {
        Self::new_with_storage(root_dir, config, None).await
    }

    pub async fn new_with_storage(
        root_dir: std::path::PathBuf,
        config: crate::backend::BackendConfig,
        tracker_storage: Option<Arc<dyn crate::trackers::TrackerStorage>>,
    ) -> Result<Self> {
        let download_dir = root_dir.join("libtorrent-downloads");
        let cache_size = config.cache.size;
        let backend = LibtorrentBackend::new(download_dir.clone(), config)?;

        let mut efs = Self::new_with_backend_and_storage(
            backend,
            HashMap::new(),
            download_dir.clone(),
            download_dir,
            tracker_storage,
        );

        // Set up disk cache for conditional file persistence
        let disk_cache_dir = root_dir.join("disk-cache");
        efs.disk_cache = Some(Arc::new(disk_cache::DiskCacheManager::new(
            disk_cache_dir,
            cache_size,
        )));

        Ok(efs)
    }

    /// Same as `new_disk_backed`: the legacy backend applies DHT settings itself.
    pub async fn new_playback(
        root_dir: std::path::PathBuf,
        config: crate::backend::BackendConfig,
        tracker_storage: Option<Arc<dyn crate::trackers::TrackerStorage>>,
    ) -> Result<Self> {
        Self::new_disk_backed(root_dir, config, tracker_storage).await
    }

    pub async fn new_disk_backed(
        root_dir: std::path::PathBuf,
        config: crate::backend::BackendConfig,
        tracker_storage: Option<Arc<dyn crate::trackers::TrackerStorage>>,
    ) -> Result<Self> {
        let download_dir = root_dir.join("torrent-cache");
        let backend = LibtorrentBackend::new_disk_backed(download_dir.clone(), config)?;

        Ok(Self::new_with_backend_and_storage(
            backend,
            HashMap::new(),
            download_dir.clone(),
            download_dir,
            tracker_storage,
        ))
    }

    /// Update session settings dynamically (called when user changes torrent profile)
    pub async fn update_speed_profile(&self, profile: &crate::backend::TorrentSpeedProfile) {
        self.backend
            .update_session_settings(profile, &crate::backend::TorrentPrivacyConfig::default())
            .await;
    }

    /// Update session settings dynamically (called when user changes torrent settings)
    pub async fn update_torrent_settings(
        &self,
        profile: &crate::backend::TorrentSpeedProfile,
        privacy: &crate::backend::TorrentPrivacyConfig,
    ) {
        self.backend.update_session_settings(profile, privacy).await;
    }

    pub fn set_seeding_enabled(&self, enabled: bool) {
        self.seeding_enabled.store(enabled, Ordering::Relaxed);
        self.backend.set_seeding_enabled(enabled);
        tracing::info!(seeding_enabled = enabled, "Seeding policy updated");

        // When seeding is turned back on, resume torrents the seeding-disabled
        // policy had paused so they can seed again. Turning seeding off is
        // handled lazily by the periodic loop / schedule_torrent_pause.
        if enabled {
            let engines = self.engines.clone();
            tokio::spawn(async move {
                let read = engines.read().await;
                for engine in read.values() {
                    if engine.handle.manages_playback_lifecycle() {
                        continue;
                    }
                    if engine.idle_paused.swap(false, Ordering::Relaxed)
                        && let Err(err) = engine.handle.resume_torrent().await
                    {
                        tracing::warn!(
                            info_hash = %engine.info_hash,
                            error = %err,
                            "Failed to resume torrent after re-enabling seeding"
                        );
                        engine.idle_paused.store(true, Ordering::Relaxed);
                    }
                }
            });
        }
    }

    pub fn seeding_enabled(&self) -> bool {
        self.seeding_enabled.load(Ordering::Relaxed)
    }

    /// Mark the torrent as active without pausing other active torrents.
    pub async fn focus_torrent(&self, target_info_hash: &str) {
        if self
            .get_engine(&target_info_hash.to_lowercase())
            .await
            .is_some_and(|engine| engine.handle.manages_playback_lifecycle())
        {
            return;
        }
        self.backend.set_streaming_mode(true).await;
        // focus_torrent resumes the torrent and reannounces to the swarm. Only
        // do that when the torrent still needs the swarm (not finished) or when
        // seeding is enabled. A finished torrent with seeding disabled is served
        // from disk and must stay paused so it is not re-seeded.
        let needs_swarm = match self.get_engine(&target_info_hash.to_lowercase()).await {
            Some(engine) => !engine.handle.is_finished().await,
            None => false,
        };
        if needs_swarm || self.seeding_enabled.load(Ordering::Relaxed) {
            self.backend.focus_torrent(target_info_hash).await;
        }
    }

    /// Resume all paused torrents (called when streaming ends)
    /// Also disables streaming mode (restores normal upload)
    pub async fn resume_all_torrents(&self) {
        self.backend.resume_all_torrents().await;
    }

    /// Pause all torrents (called when no active streams remain)
    pub async fn pause_all_torrents(&self) {
        self.backend.pause_all_torrents().await;
    }

    /// Enable or disable streaming mode (limits uploads during streaming)
    pub async fn set_streaming_mode(&self, enabled: bool) {
        self.backend.set_streaming_mode(enabled).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{
        BackendFileInfo, EngineStats, FileStreamTrait, Growler, PeerSearch, PieceReadiness,
        StatsFile, StatsOptions, SwarmCap, TorrentFilePriorityPlan,
    };
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    const TEST_HASH: &str = "0123456789abcdef0123456789abcdef01234567";

    #[derive(Default)]
    struct FakeCounters {
        add_torrent: AtomicUsize,
        keep_file_downloading: AtomicUsize,
        clear_file_streaming: AtomicUsize,
        resume_torrent: AtomicUsize,
        pause_torrent: AtomicUsize,
        reconcile_file_priorities: AtomicUsize,
        last_active_file: Mutex<Option<usize>>,
        last_generation: AtomicU64,
        remove_started: tokio::sync::Notify,
        allow_remove: tokio::sync::Notify,
        block_remove: AtomicBool,
    }

    #[derive(Clone)]
    struct FakeHandle {
        info_hash: String,
        counters: Arc<FakeCounters>,
        file_count: usize,
    }

    struct FakeBackend {
        handle: FakeHandle,
    }

    #[async_trait::async_trait]
    impl TorrentBackend for FakeBackend {
        type Handle = FakeHandle;

        async fn add_torrent(
            &self,
            _source: TorrentSource,
            _trackers: Vec<String>,
        ) -> Result<Self::Handle> {
            self.handle.counters.add_torrent.fetch_add(1, Ordering::SeqCst);
            tokio::task::yield_now().await;
            Ok(self.handle.clone())
        }

        async fn get_torrent(&self, info_hash: &str) -> Option<Self::Handle> {
            (info_hash == self.handle.info_hash).then(|| self.handle.clone())
        }

        async fn remove_torrent(&self, _info_hash: &str) -> Result<()> {
            let counters = &self.handle.counters;
            if counters.block_remove.load(Ordering::Relaxed) {
                counters.remove_started.notify_one();
                counters.allow_remove.notified().await;
            }
            Ok(())
        }

        async fn list_torrents(&self) -> Vec<String> {
            vec![self.handle.info_hash.clone()]
        }

        async fn memory_diagnostics(&self) -> BackendMemoryDiagnostics {
            BackendMemoryDiagnostics::default()
        }
    }

    #[async_trait::async_trait]
    impl TorrentHandle for FakeHandle {
        fn info_hash(&self) -> String {
            self.info_hash.clone()
        }

        fn name(&self) -> Option<String> {
            Some("fake".to_string())
        }

        async fn stats(&self) -> EngineStats {
            let files = (0..self.file_count)
                .map(|idx| StatsFile {
                    name: format!("video-{idx}.mkv"),
                    path: format!("video-{idx}.mkv"),
                    length: 100,
                    offset: idx as u64 * 100,
                    downloaded: 50,
                    progress: 0.5,
                })
                .collect();
            EngineStats {
                name: "fake".to_string(),
                info_hash: self.info_hash.clone(),
                files,
                sources: vec![],
                opts: StatsOptions {
                    connections: None,
                    dht: true,
                    growler: Growler::default(),
                    handshake_timeout: None,
                    path: String::new(),
                    peer_search: PeerSearch::default(),
                    swarm_cap: SwarmCap::default(),
                    timeout: None,
                    tracker: true,
                    r#virtual: false,
                },
                download_speed: 0.0,
                upload_speed: 0.0,
                downloaded: 50,
                initialization_checked_bytes: None,
                uploaded: 0,
                unchoked: 0,
                peers: 0,
                queued: 0,
                unique: 0,
                connection_tries: 0,
                peer_search_running: false,
                stream_len: 100,
                stream_name: "video.mkv".to_string(),
                stream_progress: 0.5,
                swarm_connections: 0,
                swarm_paused: false,
                swarm_size: 0,
                is_finished: false,
                has_metadata: self.file_count > 0,
            }
        }

        async fn add_trackers(&self, _trackers: Vec<String>) -> Result<()> {
            Ok(())
        }

        async fn resume_torrent(&self) -> Result<()> {
            self.counters.resume_torrent.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn pause_torrent(&self) -> Result<()> {
            self.counters.pause_torrent.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn keep_file_downloading(&self, _file_idx: usize) -> Result<()> {
            self.counters
                .keep_file_downloading
                .fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn reconcile_file_priorities(&self, plan: TorrentFilePriorityPlan) -> Result<()> {
            self.counters
                .reconcile_file_priorities
                .fetch_add(1, Ordering::SeqCst);
            *self.counters.last_active_file.lock().unwrap() = plan.active_file;
            self.counters
                .last_generation
                .store(plan.generation, Ordering::SeqCst);
            Ok(())
        }

        async fn get_file_reader(
            &self,
            _file_idx: usize,
            _start_offset: u64,
            _priority: u8,
            _bitrate: Option<u64>,
            _intent: crate::backend::priorities::PlaybackIntent,
        ) -> Result<Box<dyn FileStreamTrait>> {
            anyhow::bail!("not implemented")
        }

        async fn get_files(&self) -> Vec<BackendFileInfo> {
            (0..self.file_count)
                .map(|idx| BackendFileInfo {
                    name: format!("video-{idx}.mkv"),
                    length: 100,
                })
                .collect()
        }

        async fn get_file_path(&self, _file_idx: usize) -> Option<String> {
            None
        }

        async fn prepare_file_for_streaming(&self, _file_idx: usize) -> Result<()> {
            Ok(())
        }

        async fn clear_file_streaming(&self, _file_idx: usize) -> Result<()> {
            self.counters
                .clear_file_streaming
                .fetch_add(1, Ordering::SeqCst);
            Ok(())
        }

        async fn wait_for_piece_ready(
            &self,
            _file_idx: usize,
            _offset: u64,
            _timeout: Duration,
            _intent: crate::backend::priorities::PlaybackIntent,
        ) -> Result<PieceReadiness> {
            Ok(PieceReadiness {
                ready: true,
                piece: 0,
                ready_pieces: 1,
                target_pieces: 1,
                elapsed_ms: 0,
                peers: 0,
                download_rate: 0,
                reason: "fake".to_string(),
            })
        }
    }

    fn test_enginefs() -> (BackendEngineFS<FakeBackend>, Arc<FakeCounters>) {
        test_enginefs_with_file_count(1)
    }

    #[tokio::test]
    async fn parallel_requests_open_one_engine_for_the_same_hash() {
        let (enginefs, counters) = test_enginefs();
        enginefs.stop_torrent(TEST_HASH).await.unwrap();
        let uppercase = TEST_HASH.to_ascii_uppercase();
        let (first, second) = tokio::join!(
            enginefs.get_or_add_engine(TEST_HASH),
            enginefs.get_or_add_engine(&uppercase),
        );
        assert!(Arc::ptr_eq(&first.unwrap(), &second.unwrap()));
        assert_eq!(counters.add_torrent.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn retiring_one_hash_does_not_block_another_hash() {
        const OTHER_HASH: &str = "123456789abcdef0123456789abcdef012345678";
        let (enginefs, counters) = test_enginefs();
        let enginefs = Arc::new(enginefs);
        let mut other_handle = enginefs.backend.handle.clone();
        other_handle.info_hash = OTHER_HASH.into();
        enginefs.engines.write().await.insert(
            OTHER_HASH.into(),
            Arc::new(Engine::new_with_handle(other_handle, OTHER_HASH)),
        );

        counters.block_remove.store(true, Ordering::Relaxed);
        let retiring = tokio::spawn({
            let enginefs = enginefs.clone();
            async move { enginefs.retire_unreferenced_engine(TEST_HASH).await }
        });
        tokio::time::timeout(Duration::from_secs(2), counters.remove_started.notified()).await.unwrap();
        let other = tokio::time::timeout(Duration::from_secs(2), enginefs.get_engine(OTHER_HASH)).await.unwrap();
        assert!(other.is_some());
        assert!(enginefs.get_engine(TEST_HASH).await.is_none());
        assert!(enginefs.list_engines().await.iter().any(|hash| hash == TEST_HASH));

        let reopening = enginefs.get_or_add_engine(TEST_HASH);
        tokio::pin!(reopening);
        assert!(matches!(futures::poll!(&mut reopening), std::task::Poll::Pending));
        retiring.abort();
        assert!(retiring.await.unwrap_err().is_cancelled());
        counters.allow_remove.notify_one();
        assert!(reopening.await.is_ok());
        assert_eq!(counters.add_torrent.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn retiring_source_keeps_its_open_lock_through_storage_cleanup() {
        let (enginefs, _) = test_enginefs();
        let reader = enginefs.get_engine(TEST_HASH).await.unwrap();
        assert!(!enginefs.retire_unreferenced_engine_then(TEST_HASH, || {
            panic!("cleanup must wait for the existing reader");
        }).await.unwrap());
        drop(reader);

        let lock = BackendEngineFS::<FakeBackend>::engine_lock(&enginefs.engine_open_locks, TEST_HASH);
        let cleanup_lock = lock.clone();
        assert!(enginefs.retire_unreferenced_engine_then(TEST_HASH, move || {
            assert!(cleanup_lock.try_lock().is_err());
            Ok(true)
        }).await.unwrap());
        assert!(lock.try_lock().is_ok());
    }

    #[tokio::test]
    async fn focusing_another_torrent_preserves_an_open_reader() {
        let (enginefs, _) = test_enginefs();
        let reader = enginefs.get_engine(TEST_HASH).await.unwrap();
        enginefs.focus_playback_torrent("another-torrent").await;
        assert!(enginefs.get_engine(TEST_HASH).await.is_some());

        drop(reader);
        enginefs.focus_playback_torrent("another-torrent").await;
        assert!(enginefs.get_engine(TEST_HASH).await.is_none());
    }

    fn test_enginefs_with_file_count(
        file_count: usize,
    ) -> (BackendEngineFS<FakeBackend>, Arc<FakeCounters>) {
        let counters = Arc::new(FakeCounters::default());
        let handle = FakeHandle {
            info_hash: TEST_HASH.to_string(),
            counters: counters.clone(),
            file_count,
        };
        let mut restored = HashMap::new();
        restored.insert(TEST_HASH.to_string(), handle.clone());
        let root = std::env::temp_dir().join("enginefs-hls-lease-tests");
        let enginefs = BackendEngineFS::new_with_backend(
            FakeBackend { handle },
            restored,
            root.join("cache"),
            root.join("downloads"),
        );
        (enginefs, counters)
    }

    #[tokio::test]
    async fn refresh_existing_hls_playback_does_not_create_lease() {
        let (enginefs, counters) = test_enginefs();

        let refreshed = enginefs
            .refresh_existing_hls_playback(TEST_HASH, 0, "stats-json")
            .await;

        assert!(!refreshed);
        assert_eq!(counters.keep_file_downloading.load(Ordering::SeqCst), 0);
        assert!(
            enginefs
                .stream_activity_snapshot()
                .await
                .active_playback_leases
                .is_empty()
        );
    }

    #[tokio::test]
    async fn closed_cache_retirement_never_stops_an_owned_engine_or_reader() {
        let (enginefs, _) = test_enginefs();
        let owner = enginefs.get_engine(TEST_HASH).await.unwrap();
        assert!(!enginefs.retire_unreferenced_engine(TEST_HASH).await.unwrap());
        drop(owner);
        {
            let engines = enginefs.engines.read().await;
            engines[TEST_HASH].active_streams.store(1, Ordering::SeqCst);
        }
        assert!(!enginefs.retire_unreferenced_engine(TEST_HASH).await.unwrap());
        {
            let engines = enginefs.engines.read().await;
            engines[TEST_HASH].active_streams.store(0, Ordering::SeqCst);
        }
        enginefs.active_playback_leases.write().await.insert(
            (TEST_HASH.into(), 0),
            PlaybackLease { last_seen_secs: now_secs(), expires_at_secs: now_secs() + 60 },
        );
        assert!(!enginefs.retire_unreferenced_engine(TEST_HASH).await.unwrap(), "HLS remains active between segment requests");
        enginefs.active_playback_leases.write().await.clear();
        assert!(enginefs.retire_unreferenced_engine(TEST_HASH).await.unwrap());
        assert!(enginefs.list_engines().await.is_empty());
    }

    #[tokio::test]
    async fn refresh_hls_playback_creates_lease_and_keeps_file_wanted() {
        let (enginefs, counters) = test_enginefs();

        enginefs.refresh_hls_playback(TEST_HASH, 0, "test").await;

        let snapshot = enginefs.stream_activity_snapshot().await;
        assert_eq!(snapshot.active_playback_leases.len(), 1);
        assert_eq!(counters.keep_file_downloading.load(Ordering::SeqCst), 1);
        assert_eq!(counters.resume_torrent.load(Ordering::SeqCst), 1);
        assert_eq!(snapshot.active_file.map(|active| active.file_idx), Some(0));
    }

    #[tokio::test]
    async fn multi_file_selects_only_requested_file() {
        let (enginefs, counters) = test_enginefs_with_file_count(3);

        enginefs.on_stream_start(TEST_HASH, 1).await;

        let snapshot = enginefs.stream_activity_snapshot().await;
        assert_eq!(snapshot.active_multifile_selections.len(), 1);
        assert_eq!(snapshot.active_multifile_selections[0].file_idx, 1);
        assert_eq!(*counters.last_active_file.lock().unwrap(), Some(1));
        assert_eq!(counters.keep_file_downloading.load(Ordering::SeqCst), 0);
        assert_eq!(counters.reconcile_file_priorities.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn multi_file_latest_request_wins() {
        let (enginefs, counters) = test_enginefs_with_file_count(3);

        enginefs.on_stream_start(TEST_HASH, 1).await;
        enginefs.on_stream_start(TEST_HASH, 2).await;

        let snapshot = enginefs.stream_activity_snapshot().await;
        assert_eq!(snapshot.active_multifile_selections.len(), 1);
        assert_eq!(snapshot.active_multifile_selections[0].file_idx, 2);
        assert_eq!(*counters.last_active_file.lock().unwrap(), Some(2));
        assert!(
            snapshot
                .active_file_streams
                .iter()
                .all(|stream| stream.file_idx == 2)
        );
        assert_eq!(counters.reconcile_file_priorities.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn hls_lease_switch_removes_sibling_lease() {
        let (enginefs, _counters) = test_enginefs_with_file_count(3);

        enginefs.refresh_hls_playback(TEST_HASH, 1, "test").await;
        enginefs.refresh_hls_playback(TEST_HASH, 2, "test").await;

        let snapshot = enginefs.stream_activity_snapshot().await;
        assert_eq!(snapshot.active_playback_leases.len(), 1);
        assert_eq!(snapshot.active_playback_leases[0].file_idx, 2);
        assert_eq!(snapshot.active_multifile_selections.len(), 1);
        assert_eq!(snapshot.active_multifile_selections[0].file_idx, 2);
    }

    #[tokio::test]
    async fn stats_cannot_switch_active_multifile_file() {
        let (enginefs, _counters) = test_enginefs_with_file_count(3);

        enginefs.refresh_hls_playback(TEST_HASH, 1, "test").await;
        let refreshed = enginefs
            .refresh_existing_hls_playback(TEST_HASH, 2, "stats-json")
            .await;

        let snapshot = enginefs.stream_activity_snapshot().await;
        assert!(!refreshed);
        assert_eq!(snapshot.active_multifile_selections.len(), 1);
        assert_eq!(snapshot.active_multifile_selections[0].file_idx, 1);
        assert_eq!(snapshot.active_playback_leases.len(), 1);
        assert_eq!(snapshot.active_playback_leases[0].file_idx, 1);
    }

    #[tokio::test]
    async fn stats_refreshes_current_multifile_file() {
        let (enginefs, _counters) = test_enginefs_with_file_count(3);

        enginefs.refresh_hls_playback(TEST_HASH, 1, "test").await;
        let refreshed = enginefs
            .refresh_existing_hls_playback(TEST_HASH, 1, "stats-json")
            .await;

        let snapshot = enginefs.stream_activity_snapshot().await;
        assert!(refreshed);
        assert_eq!(snapshot.active_multifile_selections.len(), 1);
        assert_eq!(snapshot.active_multifile_selections[0].file_idx, 1);
        assert_eq!(snapshot.active_playback_leases.len(), 1);
        assert_eq!(snapshot.active_playback_leases[0].file_idx, 1);
    }

    #[tokio::test]
    async fn old_cleanup_cannot_clear_newer_multifile_active_file() {
        let (enginefs, counters) = test_enginefs_with_file_count(3);

        enginefs.refresh_hls_playback(TEST_HASH, 1, "test").await;
        enginefs
            .schedule_file_cleanup(TEST_HASH.to_string(), 1)
            .await;
        enginefs.refresh_hls_playback(TEST_HASH, 2, "test").await;
        tokio::time::sleep(Duration::from_secs(6)).await;

        let snapshot = enginefs.stream_activity_snapshot().await;
        assert_eq!(snapshot.active_multifile_selections.len(), 1);
        assert_eq!(snapshot.active_multifile_selections[0].file_idx, 2);
        assert_eq!(*counters.last_active_file.lock().unwrap(), Some(2));
        assert_eq!(counters.clear_file_streaming.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn paused_torrent_resumes_for_requested_multifile_file() {
        let (enginefs, counters) = test_enginefs_with_file_count(3);
        {
            let engine = enginefs.get_engine(TEST_HASH).await.unwrap();
            engine.idle_paused.store(true, Ordering::Relaxed);
        }

        enginefs.on_stream_start(TEST_HASH, 2).await;

        let snapshot = enginefs.stream_activity_snapshot().await;
        assert_eq!(snapshot.active_multifile_selections.len(), 1);
        assert_eq!(snapshot.active_multifile_selections[0].file_idx, 2);
        assert_eq!(*counters.last_active_file.lock().unwrap(), Some(2));
        assert!(
            counters.resume_torrent.load(Ordering::SeqCst) > 0,
            "request should resume an idle-paused torrent"
        );
    }

    #[tokio::test]
    async fn idle_pause_skips_active_multifile_selection() {
        let (enginefs, counters) = test_enginefs_with_file_count(3);
        enginefs.seeding_enabled.store(false, Ordering::Relaxed);

        enginefs.on_stream_start(TEST_HASH, 1).await;
        {
            enginefs.active_streams.write().await.clear();
            enginefs.active_file_streams.write().await.clear();
        }
        enginefs
            .schedule_torrent_pause_after(TEST_HASH.to_string(), Duration::from_millis(10))
            .await
            .unwrap();

        assert_eq!(counters.pause_torrent.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn idle_pause_runs_when_no_activity_remains() {
        let (enginefs, counters) = test_enginefs_with_file_count(3);
        enginefs.seeding_enabled.store(false, Ordering::Relaxed);
        {
            let engines = enginefs.engines.read().await;
            engines
                .get(TEST_HASH)
                .expect("test engine")
                .last_accessed
                .store(0, Ordering::SeqCst);
        }
        // Test keepalive is 1s; wait so last_accessed ages out.
        tokio::time::sleep(Duration::from_secs(2)).await;

        enginefs
            .schedule_torrent_pause_after(TEST_HASH.to_string(), Duration::from_millis(10))
            .await
            .unwrap();

        assert_eq!(counters.pause_torrent.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn idle_pause_skips_recent_stats_keepalive() {
        let (enginefs, counters) = test_enginefs_with_file_count(3);
        enginefs.seeding_enabled.store(false, Ordering::Relaxed);
        enginefs
            .schedule_torrent_pause_after(TEST_HASH.to_string(), Duration::from_millis(10))
            .await
            .unwrap();
        assert_eq!(counters.pause_torrent.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn stats_keepalive_covers_recent_access_only() {
        assert!(recently_touched_within(100, 100, 90));
        assert!(recently_touched_within(100, 189, 90));
        assert!(!recently_touched_within(100, 190, 90));
        assert!(!recently_touched_within(100, 300, 90));
    }

    #[tokio::test]
    async fn idle_pause_skips_torrent_awaiting_metadata() {
        let (enginefs, counters) = test_enginefs_with_file_count(0);
        enginefs.seeding_enabled.store(false, Ordering::Relaxed);

        enginefs
            .schedule_torrent_pause_after(TEST_HASH.to_string(), Duration::from_millis(10))
            .await
            .unwrap();

        assert_eq!(counters.pause_torrent.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn single_file_bypasses_multifile_selector() {
        let (enginefs, counters) = test_enginefs();

        enginefs.on_stream_start(TEST_HASH, 0).await;

        let snapshot = enginefs.stream_activity_snapshot().await;
        assert!(snapshot.active_multifile_selections.is_empty());
        assert_eq!(counters.reconcile_file_priorities.load(Ordering::SeqCst), 0);
        assert_eq!(counters.keep_file_downloading.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn active_hls_lease_prevents_delayed_cleanup() {
        let (enginefs, counters) = test_enginefs();

        enginefs.refresh_hls_playback(TEST_HASH, 0, "test").await;
        let cleanup = enginefs
            .schedule_file_cleanup_after(TEST_HASH.to_string(), 0, Duration::from_millis(10))
            .await
            .expect("cleanup task");
        cleanup.await.expect("cleanup task completed");

        assert_eq!(counters.clear_file_streaming.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn expired_hls_lease_allows_delayed_cleanup() {
        let (enginefs, counters) = test_enginefs();

        enginefs.refresh_hls_playback(TEST_HASH, 0, "test").await;
        {
            let mut leases = enginefs.active_playback_leases.write().await;
            leases
                .get_mut(&(TEST_HASH.to_string(), 0))
                .unwrap()
                .expires_at_secs = now_secs();
        }
        let cleanup = enginefs
            .schedule_file_cleanup_after(TEST_HASH.to_string(), 0, Duration::from_millis(10))
            .await
            .expect("cleanup task");
        cleanup.await.expect("cleanup task completed");

        assert_eq!(counters.clear_file_streaming.load(Ordering::SeqCst), 1);
    }
}
