use crate::backend::{
    BackendFileInfo, BackendMemoryDiagnostics, EngineStats, FileStreamTrait, Growler, PeerSearch,
    PieceReadiness, SelectPlaybackFile, StatsFile, StatsOptions, SwarmCap, TorrentBackend, TorrentHandle,
    TorrentSource,
};
use anyhow::{Context, Result};
use librqbit::{ManagedTorrent, Session};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Weak, atomic::Ordering};
use std::time::Duration;
use tracing::{debug, warn};

mod disk_storage;
mod preview_storage;

#[derive(Default)]
pub struct SourcePreview {
    pub metadata_ready: bool,
    pub payload_ready: bool,
    pub episode_rejected: bool,
    pub metadata_ms: Option<u64>,
    pub video_sample: Option<VideoSample>,
}

#[derive(Clone, Copy, Debug, serde::Serialize)]
pub struct VideoSample {
    pub bytes: u64,
    pub elapsed_ms: u64,
}

impl VideoSample {
    pub fn bytes_per_second(self) -> u64 {
        self.bytes * 1000 / self.elapsed_ms.max(1)
    }
}

#[derive(Clone, Debug)]
pub enum SourceProbeEvent {
    MetadataReady { file_index: Option<usize>, filename: Option<String> },
    RangesRequested { size: u64 },
    RangeRead { tail: bool, bytes: usize },
    VideoData { bytes: usize },
}

type ProbeObserver = Arc<dyn Fn(SourceProbeEvent) + Send + Sync>;

const PREVIEW_READ_SIZE: usize = 16 * 1024;
const METADATA_CACHE_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CACHED_TORRENT_BYTES: usize = 1024 * 1024;
const MAX_CACHED_PEERS: usize = 32;
static PREVIEW_DOWNLOADS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(3);

#[derive(Clone)]
struct CachedTorrentMetadata {
    torrent: bytes::Bytes,
    peers: Vec<SocketAddr>,
}

struct PreviewTrace<'a> {
    hash: &'a str,
    file_idx: Option<usize>,
    phase: &'static str,
    peers_seen: Option<usize>,
    cached_metadata: bool,
    started: std::time::Instant,
    enabled: bool,
}

impl Drop for PreviewTrace<'_> {
    fn drop(&mut self) {
        if self.enabled {
            tracing::info!(event = "playback_source_probe", info_hash = self.hash,
                file_idx = ?self.file_idx, phase = self.phase, peers_seen = ?self.peers_seen,
                cached_metadata = self.cached_metadata,
                elapsed_ms = self.started.elapsed().as_millis() as u64);
        }
    }
}

pub struct LibrqbitBackend {
    pub session: Arc<Session>,
    completion_monitor: tokio::task::JoinHandle<()>,
    download_dir: PathBuf,
    scanner: Arc<crate::file_scan::FileScanner>,
    lifecycle_locks: std::sync::Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    metadata_cache: moka::sync::Cache<String, CachedTorrentMetadata>,
}

/// Applied before Session starts any workers. The Cargo feature alone is insufficient.
pub fn download_only_session_options() -> librqbit::SessionOptions {
    librqbit::SessionOptions {
        disable_upload: true,
        enable_upnp_port_forwarding: false,
        listen_port_range: None,
        // No automatic restore may start downloading before metadata policy runs.
        persistence: None,
        fastresume: false,
        disable_dht: true,
        disable_dht_persistence: true,
        peer_opts: Some(librqbit::PeerConnectionOptions {
            connect_timeout: Some(Duration::from_secs(10)),
            read_write_timeout: Some(Duration::from_secs(30)),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// The application's long-lived playback session may also find peers through
/// the DHT, because trackers of older releases are often dead. Upload stays
/// disabled and there is still no incoming peer listener; the routing table is
/// not saved to disk. Short-lived preview sessions and all tests keep the DHT
/// off: each would bootstrap its own routing table, flooding the network (or
/// leaving the test sandbox) for no benefit within a few seconds.
pub fn playback_session_options(dht: bool) -> librqbit::SessionOptions {
    librqbit::SessionOptions {
        disable_dht: !dht,
        ..download_only_session_options()
    }
}

impl LibrqbitBackend {
    /// Download-only session without the DHT (tests, tools, previews).
    pub async fn new(download_dir: PathBuf) -> Result<(Self, HashMap<String, LibrqbitHandle>)> {
        Self::with_options(download_dir, download_only_session_options()).await
    }

    /// The application's playback session; `dht` comes from `bt_enable_dht`.
    pub async fn new_for_playback(download_dir: PathBuf, dht: bool) -> Result<(Self, HashMap<String, LibrqbitHandle>)> {
        let created = Self::with_options(download_dir, playback_session_options(dht)).await?;
        crate::backend::set_dht_enabled(dht);
        Ok(created)
    }

    async fn with_options(download_dir: PathBuf, options: librqbit::SessionOptions) -> Result<(Self, HashMap<String, LibrqbitHandle>)> {
        tokio::fs::create_dir_all(&download_dir).await?;
        debug!(path = ?download_dir, "Storing downloads");

        let disable_dht = options.disable_dht;
        let session = Session::new_with_opts(download_dir.clone(), options).await?;
        tracing::info!(
            disable_upload = true,
            enable_upnp = false,
            listen_incoming = false,
            disable_dht,
            "librqbit download-only session started; uploading disabled"
        );
        let weak = Arc::downgrade(&session);
        let scanner = Arc::new(crate::file_scan::FileScanner::default());
        #[cfg(not(target_os = "android"))]
        let monitor_scanner = scanner.clone();
        #[cfg(not(target_os = "android"))]
        let monitor_root = download_dir.clone();
        let completion_monitor = tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_millis(250));
            loop {
                interval.tick().await;
                let Some(session) = weak.upgrade() else { break };
                if session.cancellation_token().is_cancelled() { break; }
                let completed = session.with_torrents(|iter| iter
                    .filter(|(_, handle)| { let s = handle.stats(); s.finished && s.live.is_some() })
                    .map(|(_, handle)| handle.clone()).collect::<Vec<_>>());
                for handle in completed {
                    if let Err(error) = session.pause(&handle).await {
                        warn!(%error, "Could not pause completed download-only torrent");
                    }
                }
                #[cfg(not(target_os = "android"))]
                let finished = session.with_torrents(|iter| iter.filter(|(_, h)| h.stats().finished).map(|(_, h)| h.clone()).collect::<Vec<_>>());
                #[cfg(not(target_os = "android"))]
                for handle in finished {
                    if let Some(metadata) = handle.metadata.load_full() {
                        if let Ok(files) = metadata.info.iter_file_details() {
                            let root = monitor_root.join(handle.info_hash().as_string());
                            for file in files {
                                if let Ok(name) = file.filename.to_string() {
                                    if crate::media_policy::validate_source_path(&root, &handle.info_hash().as_string(), &name).is_ok() {
                                        let _ = monitor_scanner.ensure_clean(&root.join(name)).await;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let metadata_cache = moka::sync::Cache::builder()
            .max_capacity(METADATA_CACHE_BYTES)
            .time_to_live(Duration::from_secs(90))
            .weigher(|_: &String, data: &CachedTorrentMetadata| {
                (256 + data.torrent.len() + data.peers.len() * std::mem::size_of::<SocketAddr>()) as u32
            })
            .build();
        Ok((Self {
            session, completion_monitor, download_dir, scanner,
            lifecycle_locks: Default::default(), metadata_cache,
        }, HashMap::new()))
    }

    async fn open_torrent(
        &self,
        source: TorrentSource,
        trackers: Vec<String>,
        select: Option<&SelectPlaybackFile<'_>>,
    ) -> Result<LibrqbitHandle> {
        crate::torrent_admission::check(&source).await?;
        let source_hash = crate::torrent_admission::source_hash(&source);
        // Resolve metadata without creating payload files or starting the download.
        let metadata_started = std::time::Instant::now();
        tracing::info!(info_hash = source_hash.as_deref(), tracker_count = trackers.len(), "torrent metadata lookup started");
        let preview = self.inspect_torrent_metadata(source, source_hash.as_deref(), &trackers).await;
        tracing::info!(info_hash = source_hash.as_deref(), elapsed_ms = metadata_started.elapsed().as_millis() as u64,
            success = preview.is_ok(), cached_metadata = preview.as_ref().is_ok_and(|(_, cached)| *cached),
            "torrent metadata lookup finished");
        let (preview, _) = preview.map_err(|error| anyhow::anyhow!("could not inspect torrent metadata: {error:#}"))?;
        let preview = match preview {
            librqbit::AddTorrentResponse::ListOnly(preview) => preview,
            librqbit::AddTorrentResponse::AlreadyManaged(_, handle) => {
                let handle = self.wrap(handle);
                let names = handle.get_files().await.into_iter().map(|f| f.name).collect::<Vec<_>>();
                crate::media_policy::select_source_files(&handle.download_dir, &handle.info_hash, &names)?;
                if let Some(select) = select {
                    let index = select(&handle.get_files().await)?;
                    handle.select_playback_file(index).await?;
                }
                tracing::info!(
                    info_hash = %handle.info_hash,
                    upload_disabled = true,
                    seeding_enabled = false,
                    "torrent reused with seeding/upload disabled"
                );
                return Ok(handle);
            }
            _ => anyhow::bail!("metadata inspection unexpectedly started a download"),
        };
        let folder = preview.info_hash.as_string();
        tracing::info!(info_hash = %folder, peers_seen = preview.seen_peers.len(), "torrent metadata resolved");
        let root = self.download_dir.join(&folder);
        let files = preview.info.iter_file_details()?.map(|file| {
            Ok(BackendFileInfo {
                name: file.filename.to_string().context("torrent filename is not valid UTF-8")?,
                length: file.len,
            })
        }).collect::<Result<Vec<_>>>()?;
        let names = files.iter().map(|file| file.name.clone()).collect::<Vec<_>>();
        let mut selected = crate::media_policy::select_source_files(&root, &folder, &names)?;
        if let Some(select) = select {
            let index = select(&files)?;
            anyhow::ensure!(selected.contains(&index), "requested torrent file is not supported");
            selected = vec![index];
        }
        check_selected_space(&self.download_dir, &root, &files, selected.iter().copied())?;
        let storage_factory = disk_storage::factory(self.download_dir.clone(), folder.clone());
        let response = self
            .session
            .add_torrent(
                librqbit::AddTorrent::from_bytes(preview.torrent_bytes),
                Some(librqbit::AddTorrentOptions {
                    // Reuse only the private, metadata-validated cache; rqbit verifies pieces.
                    overwrite: true,
                    sub_folder: Some(folder),
                    only_files: Some(selected),
                    storage_factory: Some(storage_factory),
                    initial_peers: Some(preview.seen_peers),
                    trackers: Some(trackers),
                    ..Default::default()
                }),
            )
            .await
            .context("Failed to add torrent to librqbit")?;

        let (_id, handle) = match response {
            librqbit::AddTorrentResponse::Added(id, handle)
            | librqbit::AddTorrentResponse::AlreadyManaged(id, handle) => (id, handle),
            _ => return Err(anyhow::anyhow!("Unexpected response from librqbit")),
        };

        let wrapped = self.wrap(handle);
        tracing::info!(
            info_hash = %wrapped.info_hash,
            upload_disabled = true,
            seeding_enabled = false,
            "torrent started with seeding/upload disabled"
        );
        Ok(wrapped)
    }

    async fn inspect_torrent_metadata(
        &self, source: TorrentSource, expected_hash: Option<&str>, trackers: &[String],
    ) -> Result<(librqbit::AddTorrentResponse, bool)> {
        let options = || librqbit::AddTorrentOptions {
            list_only: true, trackers: Some(trackers.to_vec()), ..Default::default()
        };
        if let Some(hash) = expected_hash
            && let Some(cached) = self.metadata_cache.get(hash)
        {
            if let Ok(mut response) = self.session
                .add_torrent(librqbit::AddTorrent::from_bytes(cached.torrent), Some(options())).await
            {
                match &mut response {
                    librqbit::AddTorrentResponse::ListOnly(preview) if preview.info_hash.as_string() == hash => {
                        preview.seen_peers = cached.peers;
                        return Ok((response, true));
                    }
                    librqbit::AddTorrentResponse::AlreadyManaged(_, handle) if handle.info_hash().as_string() == hash => {
                        return Ok((response, true));
                    }
                    _ => {}
                }
            }
            self.metadata_cache.invalidate(hash);
        }

        // librqbit expects trackers on the magnet itself when resolving an info hash.
        let add_torrent = match source {
            TorrentSource::Url(url) => librqbit::AddTorrent::Url(magnet_with_trackers(url, trackers).into()),
            TorrentSource::Bytes(data) => librqbit::AddTorrent::from_bytes(data),
        };
        let response = self.session.add_torrent(add_torrent, Some(options())).await?;
        if let (Some(hash), librqbit::AddTorrentResponse::ListOnly(preview)) = (expected_hash, &response)
            && preview.info_hash.as_string() == hash
            && preview.torrent_bytes.len() <= MAX_CACHED_TORRENT_BYTES
        {
            self.metadata_cache.insert(hash.to_owned(), CachedTorrentMetadata {
                torrent: preview.torrent_bytes.clone(),
                peers: preview.seen_peers.iter().copied().take(MAX_CACHED_PEERS).collect(),
            });
        }
        Ok((response, false))
    }

    fn wrap(&self, handle: Arc<ManagedTorrent>) -> LibrqbitHandle {
        let info_hash = handle.info_hash().as_string();
        let lifecycle = {
            let mut locks = self.lifecycle_locks.lock().unwrap_or_else(|e| e.into_inner());
            locks.retain(|_, lock| lock.strong_count() > 0);
            let lock = locks.get(&info_hash).and_then(Weak::upgrade).unwrap_or_else(|| Arc::new(tokio::sync::Mutex::new(())));
            locks.insert(info_hash.clone(), Arc::downgrade(&lock));
            lock
        };
        LibrqbitHandle { download_dir: self.download_dir.join(&info_hash), info_hash, handle, session: Arc::downgrade(&self.session), scanner: self.scanner.clone(), lifecycle }
    }

    pub async fn stop(&self) {
        self.completion_monitor.abort();
        self.session.stop().await;
    }

    /// Check metadata first, then sample the exact file in a disposable download-only session.
    pub async fn preview_source(
        &self, candidate: &crate::source_preview::Candidate,
    ) -> Result<SourcePreview> {
        self.inspect_source(candidate, None, None, false, None, None).await
    }

    pub(crate) async fn preview_source_with_queued_read(
        &self, candidate: &crate::source_preview::Candidate, reserve: Option<crate::source_preview::ReserveRead>,
        metadata: Option<&crate::source_preview::MetadataProbe>,
    ) -> Result<SourcePreview> {
        self.inspect_source(candidate, None, None, true, reserve, metadata).await
    }

    pub(crate) async fn preview_backup_ranges(
        &self, candidate: &crate::source_preview::Candidate, budget: Duration,
    ) -> Result<SourcePreview> {
        self.inspect_source(candidate, None, Some(budget), true, None, None).await
    }

    /// Diagnose the startup ranges using the same read path as background previews.
    /// The caller can drop the future when its startup watchdog switches sources.
    pub async fn measure_source(
        &self, candidate: &crate::source_preview::Candidate, observer: ProbeObserver,
        observation_limit: Option<Duration>,
    ) -> Result<SourcePreview> {
        self.inspect_source(candidate, Some(observer), observation_limit, false, None, None).await
    }

    async fn inspect_source(
        &self, candidate: &crate::source_preview::Candidate, observer: Option<ProbeObserver>,
        observation_limit: Option<Duration>, wait_for_preview_read: bool,
        reserve: Option<crate::source_preview::ReserveRead>,
        metadata_probe: Option<&crate::source_preview::MetadataProbe>,
    ) -> Result<SourcePreview> {
        let hash = candidate.hash.as_str();
        let file_index = candidate.file_index;
        let mut trace = PreviewTrace {
            hash, file_idx: file_index, phase: "admission", peers_seen: None,
            cached_metadata: false,
            started: std::time::Instant::now(), enabled: wait_for_preview_read || observer.is_some(),
        };
        anyhow::ensure!(
            hash.len() == 40 && hash.bytes().all(|byte| byte.is_ascii_hexdigit()),
            "Invalid torrent hash"
        );
        let magnet = format!("magnet:?xt=urn:btih:{hash}");
        crate::torrent_admission::check_preview(&TorrentSource::Url(magnet.clone())).await?;
        let trackers = crate::trackers::normalize_tracker_sources(candidate.trackers.clone());
        let trackers: Vec<_> = if trackers.is_empty() {
            crate::DEFAULT_TRACKERS.iter().map(|tracker| (*tracker).to_owned()).collect()
        } else {
            trackers.into_iter().take(32).collect()
        };
        let metadata_timeout = observation_limit.unwrap_or_else(|| {
            if observer.is_some() { Duration::from_secs(45) } else { Duration::from_secs(6) }
        });
        let source = TorrentSource::Url(magnet);
        let hash_key = hash.to_ascii_lowercase();
        trace.phase = "waiting_metadata";
        let metadata_started = std::time::Instant::now();
        let lookup = self.inspect_torrent_metadata(source, Some(&hash_key), &trackers);
        let response = if let Some(probe) = metadata_probe {
            probe.in_flight.store(true, Ordering::Relaxed);
            let result = tokio::time::timeout_at(probe.deadline, lookup).await;
            probe.in_flight.store(false, Ordering::Relaxed);
            result
        } else {
            tokio::time::timeout(metadata_timeout, lookup).await
        };
        trace.phase = match &response {
            Err(_) => "metadata_timeout",
            Ok(Err(_)) => "metadata_error",
            Ok(Ok(_)) => "selecting_file",
        };
        let (response, cached_metadata) = response??;
        let metadata_ms = Some(metadata_started.elapsed().as_millis() as u64);
        trace.cached_metadata = cached_metadata;
        let (names, metadata) = match response {
            librqbit::AddTorrentResponse::ListOnly(preview) => {
                trace.peers_seen = Some(preview.seen_peers.len());
                let names = preview.info.iter_file_details()?
                    .map(|file| file.filename.to_string().context("torrent filename is not valid UTF-8"))
                    .collect::<Result<Vec<_>>>()?;
                (names, Some((preview.torrent_bytes, preview.seen_peers)))
            }
            librqbit::AddTorrentResponse::AlreadyManaged(_, handle) => (
                self.wrap(handle).get_files().await.into_iter().map(|file| file.name).collect(),
                None,
            ),
            _ => anyhow::bail!("Unexpected torrent metadata response"),
        };
        let selected = crate::media_policy::select_source_files(&self.download_dir.join(hash), hash, &names)?;
        let mut video_files = selected.into_iter().filter(|&index| !crate::content_sniff::is_subtitle_name(&names[index]));
        let index = if let Some(episode) = candidate.expected_episode.as_deref() {
            let candidates = video_files.map(|index| (index, names[index].as_str()));
            let resolved = stream_ranking::torrent_selection::EpisodeTarget::from_video_id(episode)
                .and_then(|mut target| {
                    target.air_date = candidate.episode_air_date;
                    target.absolute = candidate.absolute_episode;
                    target.select_file_for_series(file_index, candidates, &candidate.expected_series_names).ok()
                });
            if resolved.is_none() {
                if let Some(report) = observer.as_ref() {
                    report(SourceProbeEvent::MetadataReady {
                        file_index: None,
                        filename: file_index.and_then(|index| names.get(index).cloned()),
                    });
                }
                trace.phase = "episode_rejected";
                return Ok(SourcePreview { metadata_ready: true, episode_rejected: true, metadata_ms, ..Default::default() });
            }
            resolved
        } else if let Some(index) = file_index {
            if !video_files.any(|allowed| allowed == index) {
                return Ok(SourcePreview::default());
            }
            Some(index)
        } else {
            let Some(first) = video_files.next() else { return Ok(SourcePreview::default()); };
            video_files.next().is_none().then_some(first)
        };
        if let Some(report) = observer.as_ref() {
            report(SourceProbeEvent::MetadataReady {
                file_index: index,
                filename: index.and_then(|index| names.get(index).cloned()),
            });
        }
        let video_sample = if let (Some(index), Some((torrent_bytes, peers))) = (index, metadata) {
            trace.file_idx = Some(index);
            if metadata_probe.is_some_and(|probe| probe.extended.load(Ordering::Relaxed)) {
                tracing::info!(event = "preview_metadata_resolved_after_extension", info_hash = hash,
                    file_idx = index, elapsed_ms = trace.started.elapsed().as_millis() as u64);
            }
            let reserve = reserve.filter(|_| candidate.expected_episode.is_some()
                && stream_ranking::torrent_selection::episode_title_agrees(
                    &names[index], &candidate.expected_series_names,
                ) == Some(true));
            probe_file_ranges(self.download_dir.clone(), torrent_bytes, peers, trackers, index,
                observer, observation_limit, wait_for_preview_read, reserve, &mut trace).await
        } else {
            trace.phase = "metadata_only";
            None
        };
        Ok(SourcePreview { metadata_ready: true, payload_ready: video_sample.is_some(),
            episode_rejected: false, metadata_ms, video_sample })
    }
}

async fn probe_file_ranges(
    root: PathBuf,
    torrent: bytes::Bytes,
    peers: Vec<std::net::SocketAddr>,
    trackers: Vec<String>,
    index: usize,
    observer: Option<ProbeObserver>,
    observation_limit: Option<Duration>,
    wait_for_preview_read: bool,
    reserve: Option<crate::source_preview::ReserveRead>,
    trace: &mut PreviewTrace<'_>,
) -> Option<VideoSample> {
    use tokio::io::AsyncSeekExt;
    trace.phase = "waiting_read_slot";
    let queued_at = tokio::time::Instant::now();
    let slot = if observer.is_some() {
        None
    } else if wait_for_preview_read {
        let slot = PREVIEW_DOWNLOADS.acquire().await.ok()?;
        Some(slot)
    } else {
        let slot = PREVIEW_DOWNLOADS.try_acquire().ok()?;
        Some(slot)
    };
    trace.phase = "reading_ranges";
    let read_started = tokio::time::Instant::now();
    let extra_budget = reserve.and_then(|reservation| reservation.claim(read_started));
    let read_timeout = extra_budget.or(observation_limit).unwrap_or_else(|| {
        if observer.is_some() {
            Duration::from_secs(45)
        } else if wait_for_preview_read {
            Duration::from_millis(stream_ranking::startup::ADAPTIVE_PREVIEW_READ_MS)
        } else {
            Duration::from_secs(4)
        }
    });
    let trace_hash = trace.enabled.then(|| trace.hash.to_owned());
    if let Some(hash) = &trace_hash {
        tracing::info!(event = "preview_read_started", info_hash = hash, file_idx = index,
            queue_ms = read_started.duration_since(queued_at).as_millis() as u64,
            read_budget_ms = read_timeout.as_millis() as u64, extended = extra_budget.is_some());
    }
    let cancellation = tokio_util::sync::CancellationToken::new();
    let _cancel_on_drop = cancellation.clone().drop_guard();
    let (report, result) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let _slot = slot;
        let options = download_only_session_options();
        let Ok(session) = Session::new_with_opts(root, options).await else { return };
        let received = |tail, bytes| {
            if let Some(hash) = &trace_hash {
                tracing::info!(event = "preview_range_received", info_hash = hash, file_idx = index,
                    tail, bytes, read_ms = read_started.elapsed().as_millis() as u64);
            }
        };
        let outcome = tokio::select! {
            _ = cancellation.cancelled() => (None, "cancelled"),
            result = tokio::time::timeout_at(read_started + read_timeout, async {
                let handle = session.add_torrent(librqbit::AddTorrent::from_bytes(torrent), Some(librqbit::AddTorrentOptions {
                    only_files: Some(vec![index]),
                    initial_peers: Some(peers),
                    trackers: Some(trackers),
                    storage_factory: Some(preview_storage::factory()),
                    ratelimits: librqbit::limits::LimitsConfig {
                        download_bps: std::num::NonZeroU32::new(1024 * 1024),
                        ..Default::default()
                    },
                    ..Default::default()
                })).await?.into_handle().context("missing preview handle")?;
                handle.wait_until_initialized().await?;
                let mut head = handle.clone().stream(index)?;
                let size = head.len();
                let mut tail = handle.stream(index)?;
                let count = size.min(PREVIEW_READ_SIZE as u64) as usize;
                anyhow::ensure!(count > 0, "empty preview file");
                tail.seek(std::io::SeekFrom::Start(size - count as u64)).await?;
                if let Some(report) = observer.as_ref() {
                    report(SourceProbeEvent::RangesRequested { size });
                }
                let mut start_bytes = vec![0; count];
                let mut end_bytes = vec![0; count];
                tokio::try_join!(async {
                    read_probe_range(&mut head, &mut start_bytes, observer.as_ref(), false).await?;
                    received(false, start_bytes.len());
                    Ok::<_, std::io::Error>(())
                }, async {
                    read_probe_range(&mut tail, &mut end_bytes, observer.as_ref(), true).await?;
                    received(true, end_bytes.len());
                    Ok::<_, std::io::Error>(())
                })?;
                Ok::<_, anyhow::Error>(crate::content_sniff::dangerous_prefix_reason(&start_bytes)
                    .is_none().then(|| VideoSample {
                        bytes: size.min(2 * count as u64),
                        elapsed_ms: read_started.elapsed().as_millis() as u64,
                    }))
            }) => match result {
                Ok(Ok(Some(sample))) => (Some(sample), "payload_ready"),
                Ok(Ok(None)) => (None, "unsafe_prefix"),
                Ok(Err(_)) => (None, "range_read_error"),
                Err(_) => (None, "range_timeout"),
            },
        };
        let _ = report.send(outcome);
        session.stop().await;
    });
    let (sample, phase) = result.await.unwrap_or((None, "read_session_error"));
    trace.phase = phase;
    sample
}

async fn read_probe_range(
    reader: &mut (impl tokio::io::AsyncRead + Unpin),
    buffer: &mut [u8],
    report: Option<&ProbeObserver>,
    tail: bool,
) -> std::io::Result<()> {
    use tokio::io::AsyncReadExt;
    let Some(report) = report else {
        reader.read_exact(buffer).await?;
        return Ok(());
    };
    let mut offset = 0;
    while offset < buffer.len() {
        let bytes = reader.read(&mut buffer[offset..]).await?;
        if bytes == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        offset += bytes;
        report(SourceProbeEvent::VideoData { bytes });
    }
    report(SourceProbeEvent::RangeRead { tail, bytes: offset });
    Ok(())
}

impl Drop for LibrqbitBackend {
    fn drop(&mut self) {
        self.completion_monitor.abort();
        self.session.cancellation_token().cancel();
    }
}

fn check_selected_space(
    download_dir: &std::path::Path,
    root: &std::path::Path,
    files: &[BackendFileInfo],
    selected: impl Iterator<Item = usize>,
) -> Result<()> {
    let mut growth = 0u64;
    for index in selected {
        let file = &files[index];
        let existing = root.join(&file.name).metadata().map(|meta| meta.len()).unwrap_or(0);
        growth = growth.saturating_add(file.length.saturating_sub(existing));
    }
    crate::cache_space::require(download_dir, growth)
}

pub struct LibrqbitHandle {
    pub handle: Arc<ManagedTorrent>,
    pub info_hash: String,
    session: Weak<Session>,
    download_dir: PathBuf,
    scanner: Arc<crate::file_scan::FileScanner>,
    lifecycle: Arc<tokio::sync::Mutex<()>>,
}

#[async_trait::async_trait]
impl TorrentBackend for LibrqbitBackend {
    type Handle = LibrqbitHandle;

    async fn stop_session(&self) {
        LibrqbitBackend::stop(self).await;
    }

    async fn add_torrent(
        &self,
        source: TorrentSource,
        trackers: Vec<String>,
    ) -> Result<Self::Handle> {
        self.open_torrent(source, trackers, None).await
    }

    async fn add_torrent_for_playback(
        &self,
        source: TorrentSource,
        trackers: Vec<String>,
        select: &SelectPlaybackFile<'_>,
    ) -> Result<Self::Handle> {
        self.open_torrent(source, trackers, Some(select)).await
    }

    async fn get_torrent(&self, info_hash: &str) -> Option<Self::Handle> {
        self.session.with_torrents(|iter| {
            for (_, handle) in iter {
                if handle.info_hash().as_string().eq_ignore_ascii_case(info_hash) {
                    return Some(self.wrap(handle.clone()));
                }
            }
            None
        })
    }

    async fn remove_torrent(&self, info_hash: &str) -> Result<()> {
        let id = self.session.with_torrents(|iter| {
            for (id, handle) in iter {
                if handle.info_hash().as_string().eq_ignore_ascii_case(info_hash) { return Some(id); }
            }
            None
        });
        if let Some(id) = id { self.session.delete(librqbit::api::TorrentIdOrHash::Id(id), false).await?; }
        Ok(())
    }

    async fn list_torrents(&self) -> Vec<String> {
        self.session.with_torrents(|iter| iter.map(|(_, handle)| handle.info_hash().as_string()).collect())
    }

    async fn memory_diagnostics(&self) -> BackendMemoryDiagnostics {
        BackendMemoryDiagnostics::default()
    }
}

#[async_trait::async_trait]
impl TorrentHandle for LibrqbitHandle {
    async fn is_finished(&self) -> bool { self.handle.stats().finished }

    async fn pause_torrent(&self) -> Result<()> {
        let _guard = self.lifecycle.lock().await;
        if let Some(session) = self.session.upgrade() { session.pause(&self.handle).await?; }
        Ok(())
    }

    async fn resume_torrent(&self) -> Result<()> {
        let lock_started = std::time::Instant::now();
        let _guard = self.lifecycle.lock().await;
        let lock_ms = lock_started.elapsed().as_millis() as u64;
        // Calling unpause during initialization starts another checksum task in rqbit.
        // Wait for the original task, then resume only an actually paused torrent.
        let init_started = std::time::Instant::now();
        tokio::time::timeout(Duration::from_secs(120), self.handle.wait_until_initialized())
            .await.context("torrent initialization timed out")??;
        let init_ms = init_started.elapsed().as_millis() as u64;
        if lock_ms + init_ms >= 1_000 {
            tracing::info!(info_hash = %self.info_hash, lock_ms, init_ms, "torrent_resume_waited");
        }
        let paused = self.handle.with_state(|state| matches!(state, librqbit::ManagedTorrentState::Paused(_)));
        if paused && !self.handle.stats().finished {
            let session = self.session.upgrade().context("torrent session has stopped")?;
            session.unpause(&self.handle).await?;
        }
        Ok(())
    }
    fn info_hash(&self) -> String {
        self.handle.info_hash().as_string()
    }

    fn name(&self) -> Option<String> {
        self.handle
            .metadata
            .load_full()
            .and_then(|m| m.info.name.as_ref().map(|n| n.to_string()))
    }

    async fn stats(&self) -> EngineStats {
        let stats = self.handle.stats();
        let (download_speed, upload_speed) = if let Some(ref live) = stats.live {
            (
                live.download_speed.mbps * 1_048_576.0 / 8.0,
                live.upload_speed.mbps * 1_048_576.0 / 8.0,
            )
        } else {
            (0.0, 0.0)
        };

        let initialization_checked_bytes = matches!(stats.state, librqbit::TorrentStatsState::Initializing)
            .then_some(stats.progress_bytes);
        let downloaded = if initialization_checked_bytes.is_some() { 0 } else { stats.progress_bytes };

        let peers = stats
            .live
            .as_ref()
            .map(|l| l.snapshot.peer_stats.live as u64)
            .unwrap_or(0);

        let mut files = Vec::new();
        let mut total_size = 0u64;
        let mut offset = 0u64;
        if let Some(m) = self.handle.metadata.load_full() {
            if let Ok(iter) = m.info.iter_file_details() {
                for (index, f) in iter.enumerate() {
                    let filename = f.filename.to_string().unwrap_or_default();
                    let progress = stats.file_progress.get(index).copied().unwrap_or(0);
                    files.push(StatsFile {
                        name: filename.clone(),
                        path: filename,
                        length: f.len,
                        offset,
                        downloaded: progress,
                        progress: if f.len > 0 { progress as f64 / f.len as f64 } else { 1.0 },
                    });
                    total_size += f.len;
                    offset += f.len;
                }
            }
        }

        EngineStats {
            name: self.name().unwrap_or_else(|| "Unknown".to_string()),
            info_hash: self.info_hash(),
            files,
            sources: vec![],
            opts: StatsOptions {
                dht: crate::backend::dht_enabled(),
                tracker: true,
                path: "".to_string(),
                growler: Growler {
                    flood: 0,
                    pulse: None,
                },
                peer_search: PeerSearch {
                    max: 100,
                    min: 10,
                    sources: vec![],
                },
                swarm_cap: SwarmCap {
                    max_speed: None,
                    min_peers: None,
                },
                connections: None,
                handshake_timeout: None,
                timeout: None,
                r#virtual: false,
            },
            download_speed,
            upload_speed,
            downloaded,
            initialization_checked_bytes,
            uploaded: stats.uploaded_bytes,
            peers,
            unchoked: 0, // librqbit does not expose this count; keep the wire field numeric.
            queued: 0,
            unique: peers,
            connection_tries: 0,
            peer_search_running: true,
            stream_len: total_size,
            stream_name: "".to_string(),
            stream_progress: if total_size > 0 {
                downloaded as f64 / total_size as f64
            } else {
                0.0
            },
            swarm_connections: peers,
            swarm_paused: matches!(stats.state, librqbit::TorrentStatsState::Paused),
            swarm_size: peers,
            is_finished: stats.finished,
            has_metadata: total_size > 0,
        }
    }

    async fn add_trackers(&self, _trackers: Vec<String>) -> Result<()> {
        Ok(())
    }

    async fn get_file_reader(
        &self,
        file_idx: usize,
        start_offset: u64,
        _priority: u8,
        _bitrate: Option<u64>,
        intent: crate::backend::priorities::PlaybackIntent,
    ) -> Result<Box<dyn FileStreamTrait>> {
        use tokio::io::AsyncSeekExt;
        self.resume_torrent().await?;
        let files = self.get_files().await;
        let file = files.get(file_idx).context("torrent file index is out of range")?;
        crate::media_policy::validate_source_path(&self.download_dir, &self.info_hash, &file.name)?;
        if !crate::backend::playback_assist_enabled() {
            let playback = if self.is_file_complete(file_idx).await {
                crate::content_sniff::ensure_safe_video_prefix(
                    &self.info_hash, file_idx, &file.name,
                    self.read_video_prefix(file_idx, &file.name, file.length),
                ).await?;
                None
            } else {
                let mut stream = self.handle.clone().stream(file_idx)
                    .context("Failed to stream from librqbit")?;
                validate_playback_reader(&mut stream, &self.info_hash, file_idx, &file.name,
                    file.length, start_offset).await?;
                Some(stream)
            };
            if self.is_file_complete(file_idx).await {
                return self.open_completed_reader(&file.name, file.length, start_offset).await;
            }
            let stream = match playback {
                Some(stream) => stream,
                None => {
                    let mut stream = self.handle.clone().stream(file_idx)
                        .context("Failed to stream from librqbit")?;
                    stream.seek(std::io::SeekFrom::Start(start_offset)).await?;
                    stream
                }
            };
            return Ok(Box::new(stream));
        }

        if self.is_file_complete(file_idx).await {
            crate::content_sniff::ensure_safe_video_prefix(
                &self.info_hash,
                file_idx,
                &file.name,
                self.read_video_prefix(file_idx, &file.name, file.length),
            )
            .await?;
            return self.open_completed_reader(&file.name, file.length, start_offset).await;
        }

        let mut playback = self
            .handle
            .clone()
            .stream(file_idx)
            .context("Failed to stream from librqbit")?;
        // Register the tail stream before waiting for head pieces. The video
        // response still waits for the required content check below.
        let metadata_pin = match metadata_pin_offset(true, intent, start_offset, file.length) {
            Some(offset) => match self.handle.clone().stream(file_idx) {
                Ok(mut pin) => match pin.seek(std::io::SeekFrom::Start(offset)).await {
                    Ok(_) => {
                        debug!(
                            info_hash = %self.info_hash,
                            file_idx,
                            offset,
                            "playback assist pinned container metadata"
                        );
                        Some(pin)
                    }
                    Err(error) => {
                        debug!(%error, "playback assist metadata pin seek failed");
                        None
                    }
                },
                Err(error) => {
                    debug!(%error, "playback assist metadata pin stream failed");
                    None
                }
            },
            None => None,
        };

        validate_playback_reader(&mut playback, &self.info_hash, file_idx, &file.name, file.length, start_offset).await?;

        Ok(Box::new(AssistedPlaybackStream {
            playback,
            _metadata_pin: metadata_pin,
        }))
    }

    async fn get_files(&self) -> Vec<BackendFileInfo> {
        let mut files = Vec::new();
        if let Some(m) = self.handle.metadata.load_full() {
            if let Ok(iter) = m.info.iter_file_details() {
                for f in iter {
                    files.push(BackendFileInfo {
                        name: f.filename.to_string().unwrap_or_default(),
                        length: f.len,
                    });
                }
            }
        }
        files
    }

    async fn get_file_path(&self, file_idx: usize) -> Option<String> {
        if !self.is_file_complete(file_idx).await { return None; }
        let files = self.get_files().await;
        let file = files.get(file_idx)?;
        let path = self.checked_completed_path(&file.name, file.length).await.ok()?;
        Some(path.to_string_lossy().into_owned())
    }

    async fn is_file_complete(&self, file_idx: usize) -> bool {
        let stats = self.handle.stats();
        let files = self.get_files().await;
        files.get(file_idx).is_some_and(|f| stats.file_progress.get(file_idx).copied().unwrap_or(0) >= f.length)
    }

    async fn select_playback_file(&self, index: usize) -> Result<()> {
        let _lifecycle = self.lifecycle.lock().await;
        let Some(selected) = self.handle.only_files() else { return Ok(()); };
        if selected.contains(&index) {
            return Ok(());
        }

        let files = self.get_files().await;
        let names = files.iter().map(|file| file.name.clone()).collect::<Vec<_>>();
        let allowed = crate::media_policy::select_source_files(&self.download_dir, &self.info_hash, &names)?;
        anyhow::ensure!(allowed.contains(&index), "requested torrent file is not supported");
        let root = self.download_dir.parent().context("missing torrent cache root")?;
        check_selected_space(root, &self.download_dir, &files, std::iter::once(index))?;
        let session = self.session.upgrade().context("session stopped")?;
        let started = std::time::Instant::now();
        self.handle.wait_until_initialized().await?;
        let selected = selected.into_iter().chain(std::iter::once(index)).collect();
        let result = session.update_only_files(&self.handle, &selected).await;
        let elapsed_ms = started.elapsed().as_millis() as u64;
        if elapsed_ms >= 1_000 {
            tracing::info!(info_hash = %self.info_hash, file_idx = index, elapsed_ms, "torrent_file_selection_waited");
        }
        result
    }

    async fn prepare_file_for_streaming(&self, file_idx: usize) -> Result<()> {
        self.select_playback_file(file_idx).await?;
        self.resume_torrent().await
    }

    async fn keep_file_downloading(&self, _file_idx: usize) -> Result<()> {
        Ok(())
    }

    async fn clear_file_streaming(&self, _file_idx: usize) -> Result<()> {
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
            piece: -1,
            ready_pieces: 1,
            target_pieces: 1,
            elapsed_ms: 0,
            peers: 0,
            download_rate: 0,
            reason: "librqbit-reader".to_string(),
        })
    }
}

/// Extra FileStream held so librqbit interleaves Cues/moov with the playback head.
struct AssistedPlaybackStream<S> {
    playback: S,
    _metadata_pin: Option<S>,
}

impl<S: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for AssistedPlaybackStream<S> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        std::pin::Pin::new(&mut this.playback).poll_read(cx, buf)
    }
}

impl<S: tokio::io::AsyncSeek + Unpin> tokio::io::AsyncSeek for AssistedPlaybackStream<S> {
    fn start_seek(
        self: std::pin::Pin<&mut Self>,
        position: std::io::SeekFrom,
    ) -> std::io::Result<()> {
        std::pin::Pin::new(&mut self.get_mut().playback).start_seek(position)
    }

    fn poll_complete(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<u64>> {
        std::pin::Pin::new(&mut self.get_mut().playback).poll_complete(cx)
    }
}

/// Keep a second reader close to EOF. The broader classification of metadata
/// requests can begin well outside librqbit's 32 MiB lookahead.
pub(crate) fn metadata_pin_offset(
    assist_enabled: bool,
    intent: crate::backend::priorities::PlaybackIntent,
    start_offset: u64,
    file_len: u64,
) -> Option<u64> {
    use crate::backend::priorities::PlaybackIntent::*;
    if !assist_enabled {
        return None;
    }
    match intent {
        InternalProbe | Background | DownloadFull | ContainerMetadata => return None,
        DirectInitial | DirectSeek | DirectSequential | HlsInitial | HlsSeek | HlsSequential
        | DownloadRange => {}
    }
    const TAIL_PREFETCH_BYTES: u64 = 256 * 1024;
    let pin_at = file_len.saturating_sub(TAIL_PREFETCH_BYTES.min(file_len / 20));
    if pin_at == file_len || start_offset >= pin_at {
        None
    } else {
        Some(pin_at)
    }
}

async fn validate_playback_reader(
    reader: &mut (impl tokio::io::AsyncRead + tokio::io::AsyncSeek + Unpin),
    hash: &str,
    file_idx: usize,
    name: &str,
    length: u64,
    offset: u64,
) -> Result<()> {
    use tokio::io::AsyncSeekExt;
    crate::content_sniff::ensure_safe_video_prefix(hash, file_idx, name, async {
        reader.seek(std::io::SeekFrom::Start(0)).await?;
        read_prefix_from_reader(reader, length).await
    }).await?;
    reader.seek(std::io::SeekFrom::Start(offset)).await?;
    Ok(())
}

async fn read_prefix_from_reader<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    length: u64,
) -> Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let want = usize::try_from(length.min(256)).unwrap_or(256);
    if want == 0 {
        return Ok(Vec::new());
    }
    let mut buf = vec![0u8; want];
    let mut filled = 0;
    while filled < want {
        let n = reader.read(&mut buf[filled..]).await?;
        if n == 0 {
            break;
        }
        filled += n;
        if filled >= 64 {
            break;
        }
    }
    buf.truncate(filled);
    Ok(buf)
}

/// Puts tracker URLs into a magnet link. Other sources are returned unchanged.
fn magnet_with_trackers(url: String, trackers: &[String]) -> String {
    if trackers.is_empty() || !url.starts_with("magnet:") {
        return url;
    }
    let mut magnet = url;
    for tracker in trackers {
        let tracker = tracker.trim();
        if tracker.is_empty() {
            continue;
        }
        magnet.push_str("&tr=");
        magnet.push_str(&urlencoding::encode(tracker));
    }
    magnet
}

impl LibrqbitHandle {
    async fn checked_completed_path(&self, name: &str, length: u64) -> Result<PathBuf> {
        crate::media_policy::validate_source_path(&self.download_dir, &self.info_hash, name)?;
        let path = self.download_dir.join(name);
        #[cfg(target_os = "android")]
        crate::file_scan::validate_completed_media(&path, length)?;
        #[cfg(not(target_os = "android"))]
        {
            let _ = length;
            self.scanner.ensure_clean(&path).await?;
        }
        Ok(path)
    }

    async fn open_completed_reader(&self, name: &str, length: u64, offset: u64) -> Result<Box<dyn FileStreamTrait>> {
        use tokio::io::AsyncSeekExt;
        let path = self.checked_completed_path(name, length).await?;
        let mut file = tokio::fs::File::open(path).await?;
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        Ok(Box::new(file))
    }

    async fn read_video_prefix(&self, file_idx: usize, name: &str, length: u64) -> Result<Vec<u8>> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        let want = usize::try_from(length.min(256)).unwrap_or(256);
        if want == 0 {
            return Ok(Vec::new());
        }
        if self.is_file_complete(file_idx).await
            && let Ok(mut file) = tokio::fs::File::open(self.download_dir.join(name)).await
        {
            let mut buf = vec![0u8; want];
            if let Ok(n) = file.read(&mut buf).await {
                buf.truncate(n);
                if n >= 64 || u64::try_from(n).unwrap_or(0) >= length {
                    return Ok(buf);
                }
            }
        }
        let mut stream = self
            .handle
            .clone()
            .stream(file_idx)
            .context("Failed to stream from librqbit")?;
        stream.seek(std::io::SeekFrom::Start(0)).await?;
        let mut buf = vec![0u8; want];
        let mut filled = 0;
        while filled < want {
            let n = stream.read(&mut buf[filled..]).await?;
            if n == 0 {
                break;
            }
            filled += n;
            if filled >= 64 {
                break;
            }
        }
        buf.truncate(filled);
        Ok(buf)
    }
}

impl Clone for LibrqbitHandle {
    fn clone(&self) -> Self {
        Self {
            handle: self.handle.clone(),
            info_hash: self.info_hash.clone(),
            session: self.session.clone(),
            download_dir: self.download_dir.clone(),
            scanner: self.scanner.clone(),
            lifecycle: self.lifecycle.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{BackendFileInfo, LibrqbitBackend, Result, TorrentBackend, TorrentHandle,
        TorrentSource, check_selected_space};
    use super::{magnet_with_trackers, metadata_pin_offset};
    use crate::backend::priorities::PlaybackIntent;

    #[tokio::test]
    async fn inspected_metadata_can_open_the_same_magnet_without_another_peer_lookup() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let (backend, _) = LibrqbitBackend::new(directory.path().to_owned()).await?;
        let mut bytes = b"d4:infod6:lengthi16384e4:name15:Show.S01E05.mkv12:piece lengthi16384e6:pieces20:".to_vec();
        bytes.extend([0; 20]);
        bytes.extend(b"ee");
        let torrent = || TorrentSource::Bytes(bytes.clone());
        let (original, reused) = backend.inspect_torrent_metadata(torrent(), None, &[]).await?;
        let librqbit::AddTorrentResponse::ListOnly(original) = original else {
            anyhow::bail!("expected a metadata-only response");
        };
        assert!(!reused);
        let hash = original.info_hash.as_string();
        let magnet = || TorrentSource::Url(format!("magnet:?xt=urn:btih:{hash}"));
        assert!(backend.inspect_torrent_metadata(magnet(), Some(&hash), &[]).await.is_err());

        let (_, reused) = backend.inspect_torrent_metadata(torrent(), Some(&hash), &[]).await?;
        assert!(!reused);
        let mut cached = backend.metadata_cache.get(&hash)
            .ok_or_else(|| anyhow::anyhow!("metadata was not cached"))?;
        cached.peers = vec!["127.0.0.1:49152".parse()?];
        backend.metadata_cache.insert(hash.clone(), cached.clone());
        let (replacement, reused) = backend.inspect_torrent_metadata(magnet(), Some(&hash), &[]).await?;
        let librqbit::AddTorrentResponse::ListOnly(replacement) = replacement else {
            anyhow::bail!("expected a metadata-only response for the cached magnet");
        };
        assert!(reused);
        assert_eq!(replacement.info_hash, original.info_hash);
        assert_eq!(replacement.seen_peers, cached.peers);
        assert_eq!(std::fs::read_dir(directory.path())?.count(), 0);
        let playback = backend.add_torrent_for_playback(magnet(), vec![], &|files| {
            assert_eq!(files[0].name, "Show.S01E05.mkv");
            Ok(0)
        }).await?;
        assert_eq!(playback.info_hash, hash);
        backend.stop().await;
        Ok(())
    }

    #[tokio::test]
    async fn validation_reuses_the_reader_at_the_requested_offset_and_rejects_unsafe_media() {
        use super::validate_playback_reader;
        use tokio::io::AsyncReadExt;
        let mut bytes = vec![0; 512];
        bytes[..4].copy_from_slice(b"\x1a\x45\xdf\xa3");
        bytes[384] = 42;
        let mut reader = std::io::Cursor::new(bytes);
        validate_playback_reader(&mut reader, "startup-reader-safe", 0, "test.mkv", 512, 384).await.unwrap();
        assert_eq!(reader.position(), 384);
        assert_eq!(reader.read_u8().await.unwrap(), 42);

        let mut dangerous = std::io::Cursor::new(b"MZ\x90\x00".to_vec());
        assert!(validate_playback_reader(&mut dangerous, "startup-reader-unsafe", 0, "test.mkv", 4, 3).await.is_err());
    }

    #[tokio::test]
    async fn incomplete_probe_reports_data_already_read() {
        use super::{ProbeObserver, SourceProbeEvent, read_probe_range};
        use std::sync::{Arc, Mutex};

        let events = Arc::new(Mutex::new(Vec::new()));
        let capture = events.clone();
        let observer: ProbeObserver = Arc::new(move |event| capture.lock().unwrap().push(event));
        let result = read_probe_range(&mut &b"abc"[..], &mut [0; 8], Some(&observer), false).await;
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::UnexpectedEof);
        assert!(matches!(events.lock().unwrap().as_slice(), [SourceProbeEvent::VideoData { bytes: 3 }]));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn season_pack_allocates_only_the_verified_file() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let (backend, _) = LibrqbitBackend::new(directory.path().to_owned()).await?;
        let mut metadata = b"d4:infod5:filesld6:lengthi16384e4:pathl15:Show.S01E05.mkveed6:lengthi16384e4:pathl15:Show.S01E06.mkveee4:name4:Show12:piece lengthi16384e6:pieces40:".to_vec();
        metadata.extend([0; 40]);
        metadata.extend(b"ee");
        let source = TorrentSource::Bytes(metadata);

        assert!(backend.add_torrent_for_playback(source.clone(), vec![], &|_| {
            anyhow::bail!("episode rejected")
        }).await.is_err());
        assert_eq!(std::fs::read_dir(directory.path())?.count(), 0);

        let handle = backend.add_torrent_for_playback(source, vec![], &|files| {
            assert_eq!(files[0].name, "Show.S01E05.mkv");
            assert_eq!(files[1].name, "Show.S01E06.mkv");
            Ok(1)
        }).await?;
        handle.handle.wait_until_initialized().await?;
        assert_eq!(handle.handle.only_files(), Some(vec![1]));
        assert_eq!(handle.download_dir.join("Show.S01E05.mkv").metadata()?.len(), 0);
        assert_eq!(handle.download_dir.join("Show.S01E06.mkv").metadata()?.len(), 16384);

        handle.select_playback_file(0).await?;
        let mut selected = handle.handle.only_files().unwrap();
        selected.sort_unstable();
        assert_eq!(selected, vec![0, 1]);
        backend.stop().await;
        Ok(())
    }

    #[test]
    fn cache_admission_reports_the_chosen_file_shortage_before_allocation() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let files = [BackendFileInfo { name: "Show.S01E06.mkv".into(), length: u64::MAX }];
        let failure = check_selected_space(directory.path(), directory.path(), &files, 0..1)
            .expect_err("a file larger than the disk was accepted");
        let shortage = failure.downcast_ref::<crate::cache_space::Shortage>().unwrap();
        assert_eq!(shortage.required_bytes, u64::MAX);
        assert!(shortage.available_bytes < shortage.required_bytes);
        assert_eq!(std::fs::read_dir(directory.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn magnet_keeps_supplied_trackers() {
        let magnet = magnet_with_trackers(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_owned(),
            &[
                "udp://tracker.example:1337/announce".to_owned(),
                "  ".to_owned(),
            ],
        );
        assert!(magnet.contains("&tr=udp%3A%2F%2Ftracker.example%3A1337%2Fannounce"));
        assert_eq!(magnet.matches("&tr=").count(), 1);
    }

    #[test]
    fn http_source_is_left_unchanged() {
        let url = "https://example.test/file.torrent".to_owned();
        assert_eq!(
            magnet_with_trackers(url.clone(), &["udp://tracker.example:1".to_owned()]),
            url
        );
    }

    #[test]
    fn metadata_pin_stays_off_when_assist_disabled() {
        let file_len = 2 * 1024 * 1024 * 1024;
        assert_eq!(
            metadata_pin_offset(false, PlaybackIntent::DirectInitial, 0, file_len),
            None
        );
        assert!(!crate::backend::playback_assist_enabled());
    }

    #[test]
    fn metadata_pin_targets_eof_within_librqbit_lookahead() {
        let file_len = 2 * 1024 * 1024 * 1024;
        let expected = file_len - 256 * 1024;
        assert_eq!(
            metadata_pin_offset(true, PlaybackIntent::DirectInitial, 0, file_len),
            Some(expected)
        );
        assert_eq!(
            metadata_pin_offset(true, PlaybackIntent::InternalProbe, 0, file_len),
            None
        );
        assert_eq!(
            metadata_pin_offset(true, PlaybackIntent::DownloadFull, 0, file_len),
            None
        );
        assert_eq!(
            metadata_pin_offset(true, PlaybackIntent::DirectSeek, expected, file_len),
            None
        );
        assert_eq!(
            metadata_pin_offset(true, PlaybackIntent::ContainerMetadata, file_len - 12_324, file_len),
            None
        );
        assert_eq!(
            metadata_pin_offset(true, PlaybackIntent::DirectInitial, 0, 1024),
            Some(973)
        );
    }
}
