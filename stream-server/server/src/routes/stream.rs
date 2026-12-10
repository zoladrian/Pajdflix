use crate::routes::compat;
use crate::state::AppState;
use axum::{
    body::Body,
    extract::{Extension, Path, RawQuery, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};

use axum::http::HeaderMap;
use enginefs::backend::{HotFilePriorityPlan, TorrentHandle, priorities::PlaybackIntent};
use futures_util::Stream;
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};
use stream_ranking::torrent_selection::{
    EpisodeMatch, EpisodeTarget, PLAYBACK_EPISODE_DATE_QUERY, PLAYBACK_EPISODE_QUERY,
    PLAYBACK_SERIES_NAME_QUERY,
};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

static NEXT_STREAM_ID: AtomicU64 = AtomicU64::new(1);
static RESOLVED_EPISODES: Mutex<VecDeque<ResolvedEpisode>> = Mutex::new(VecDeque::new());
static PLAYBACK_FILES: Mutex<VecDeque<PlaybackFile>> = Mutex::new(VecDeque::new());

struct PlaybackFile {
    hash: String,
    requested: Option<usize>,
    episode: Option<String>,
    name: String,
}

pub fn resolved_playback_filename(hash: &str, requested: Option<usize>, episode: Option<&str>) -> Option<String> {
    PLAYBACK_FILES.lock().ok()?.iter().find(|entry| {
        entry.hash == hash && entry.requested == requested && entry.episode.as_deref() == episode
    }).map(|entry| entry.name.clone())
}

fn record_playback_filename(hash: &str, requested: &str, episode: Option<&str>, name: &str) {
    let Ok(mut files) = PLAYBACK_FILES.lock() else { return; };
    let requested = requested.parse().ok();
    if let Some(index) = files.iter().position(|entry| {
        entry.hash == hash && entry.requested == requested && entry.episode.as_deref() == episode
    }) {
        if files[index].name == name { return; }
        files.remove(index);
    }
    if files.len() >= 64 { files.pop_back(); }
    files.push_front(PlaybackFile { hash: hash.to_owned(), requested, episode: episode.map(str::to_owned), name: name.to_owned() });
}

struct ResolvedEpisode {
    hash: String,
    episode: String,
    requested: Option<usize>,
    actual: Option<usize>,
    rejection: Option<EpisodeMatch>,
}

/// Use the index accepted by the stream route when reporting playback progress.
pub fn resolved_episode_file(hash: &str, episode: &str, requested: Option<usize>) -> Option<usize> {
    RESOLVED_EPISODES.lock().ok()?.iter()
        .find(|entry| entry.hash == hash && entry.episode == episode && entry.requested == requested)
        .and_then(|entry| entry.actual)
}

pub fn episode_file_rejected(hash: &str, episode: &str, requested: Option<usize>) -> bool {
    RESOLVED_EPISODES.lock().ok().is_some_and(|entries| entries.iter().any(|entry| {
        entry.hash == hash && entry.episode == episode && entry.requested == requested && entry.actual.is_none()
    }))
}

pub fn episode_file_mismatch(hash: &str, episode: &str, requested: Option<usize>) -> bool {
    RESOLVED_EPISODES.lock().ok().is_some_and(|entries| entries.iter().any(|entry| {
        entry.hash == hash && entry.episode == episode && entry.requested == requested
            && entry.rejection == Some(EpisodeMatch::Mismatch)
    }))
}

fn record_episode_file(
    hash: &str,
    episode: &str,
    requested: Option<usize>,
    result: Result<usize, EpisodeMatch>,
) {
    let (actual, rejection) = (result.ok(), result.err());
    let Ok(mut resolved) = RESOLVED_EPISODES.lock() else { return; };
    if let Some(index) = resolved.iter().position(|entry| {
        entry.hash == hash && entry.episode == episode && entry.requested == requested
    }) {
        if resolved[index].actual == actual && resolved[index].rejection == rejection {
            return;
        }
        resolved.remove(index);
    }
    if resolved.len() >= 64 {
        resolved.pop_back();
    }
    resolved.push_front(ResolvedEpisode { hash: hash.to_owned(), episode: episode.to_owned(), requested, actual, rejection });
}

/// Guard that calls on_stream_end when dropped.
struct StreamLifecycleGuard {
    engine: Arc<enginefs::EngineFS>,
    info_hash: String,
    file_idx: usize,
    stream_id: u64,
    notified: bool,
}

impl StreamLifecycleGuard {
    fn new(
        engine: Arc<enginefs::EngineFS>,
        info_hash: String,
        file_idx: usize,
        stream_id: u64,
        foreground: bool,
    ) -> Self {
        if foreground {
            crate::diagnostics::logging::direct_stream_started();
        }
        Self {
            engine,
            info_hash,
            file_idx,
            stream_id,
            notified: !foreground,
        }
    }

    fn notify_end(&mut self) {
        if self.notified {
            return;
        }
        self.notified = true;
        crate::diagnostics::logging::direct_stream_ended();

        let engine = self.engine.clone();
        let info_hash = self.info_hash.clone();
        let file_idx = self.file_idx;
        let stream_id = self.stream_id;

        tokio::spawn(async move {
            engine.on_stream_end(&info_hash, file_idx).await;
            tracing::debug!(
                stream_id,
                info_hash = %info_hash,
                file_idx,
                "Stream lifecycle guard notified stream end"
            );
        });
    }
}

impl Drop for StreamLifecycleGuard {
    fn drop(&mut self) {
        self.notify_end();
    }
}

/// Guard that keeps the stream lifecycle alive for the response body.
struct StreamGuard<S> {
    inner: S,
    lifecycle: StreamLifecycleGuard,
    measurement: Option<BodyMeasurement>,
    startup_range: Option<crate::startup_ranges::ActiveRange>,
}

struct BodyMeasurement {
    request_id: Option<u64>,
    requested_at: Instant,
    range_start: u64,
    range_end: u64,
    bytes: u64,
    last_data: Option<Instant>,
    last_report: Instant,
    ended: Option<&'static str>,
    capture: Option<Arc<crate::startup_ranges::HttpCaptureState>>,
}

impl BodyMeasurement {
    fn record(&self, lifecycle: &StreamLifecycleGuard, phase: &str) {
        tracing::info!(
            event = "playback_http_body",
            phase,
            request_id = ?self.request_id,
            stream_id = lifecycle.stream_id,
            info_hash = %lifecycle.info_hash,
            file_idx = lifecycle.file_idx,
            range_start = self.range_start,
            range_end = self.range_end,
            bytes = self.bytes,
            elapsed_ms = self.requested_at.elapsed().as_millis() as u64,
            since_data_ms = self.last_data.unwrap_or(self.requested_at).elapsed().as_millis() as u64,
            "torrent HTTP response body"
        );
    }
}

impl<S> Drop for StreamGuard<S> {
    fn drop(&mut self) {
        if let Some(measurement) = &self.measurement {
            let phase = measurement.ended.unwrap_or_else(|| {
                if measurement.bytes >= measurement.range_end.saturating_sub(measurement.range_start).saturating_add(1) {
                    "complete"
                } else {
                    "dropped"
                }
            });
            measurement.record(&self.lifecycle, phase);
        }
    }
}

impl<S: Stream<Item = Result<bytes::Bytes, std::io::Error>> + Unpin> Stream for StreamGuard<S> {
    type Item = S::Item;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let result = Pin::new(&mut self.inner).poll_next(cx);
        let this = &mut *self;
        if let Some(range) = &this.startup_range {
            match &result {
                Poll::Pending => range.waiting(),
                Poll::Ready(Some(Ok(chunk))) if !chunk.is_empty() => range.data(chunk.len()),
                _ => {}
            }
        }
        if let Some(measurement) = &mut this.measurement {
            match &result {
                Poll::Ready(Some(Ok(chunk))) if !chunk.is_empty() => {
                    if let Some(capture) = &measurement.capture {
                        capture.record(chunk.len());
                    }
                    let first = measurement.last_data.is_none();
                    measurement.bytes = measurement.bytes.saturating_add(chunk.len() as u64);
                    measurement.last_data = Some(Instant::now());
                    if first || measurement.last_report.elapsed() >= Duration::from_secs(5) {
                        measurement.record(&this.lifecycle, if first { "first_byte" } else { "progress" });
                        measurement.last_report = Instant::now();
                    }
                }
                Poll::Ready(Some(Err(_))) => measurement.ended = Some("read_error"),
                Poll::Ready(None) => measurement.ended = Some("eof"),
                _ => {}
            }
        }
        result
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.inner.size_hint()
    }
}

/// Counts a request as active while its magnet metadata and automatic file
/// selection are being resolved. A normal `FileHandle` takes over this count
/// once streaming begins.
struct MetadataResolutionGuard {
    active_readers: Arc<AtomicUsize>,
}

impl MetadataResolutionGuard {
    async fn acquire<H: TorrentHandle>(engine: &Arc<enginefs::engine::Engine<H>>) -> Self {
        let active_readers = engine.active_streams.clone();
        active_readers.fetch_add(1, Ordering::SeqCst);
        let guard = Self { active_readers };

        engine.touch();
        if !engine.handle.manages_playback_lifecycle() && engine.idle_paused.load(Ordering::SeqCst)
        {
            if let Err(error) = engine.handle.resume_torrent().await {
                tracing::warn!(
                    info_hash = %engine.info_hash,
                    %error,
                    "Failed to resume torrent while resolving stream metadata"
                );
            } else {
                engine.idle_paused.store(false, Ordering::SeqCst);
                tracing::info!(
                    info_hash = %engine.info_hash,
                    "torrent_resumed_for_metadata_resolution"
                );
            }
        }

        guard
    }
}

impl Drop for MetadataResolutionGuard {
    fn drop(&mut self) {
        let previous = self.active_readers.fetch_sub(1, Ordering::SeqCst);
        debug_assert!(previous > 0, "metadata activity counter underflowed");
    }
}

pub(crate) fn parse_trackers(query_str: Option<&str>) -> Vec<String> {
    compat::normalize_tracker_sources(compat::query_values(query_str, "tr"))
}

#[derive(Debug)]
struct FileSelectionError(StatusCode, String);

impl std::fmt::Display for FileSelectionError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.1)
    }
}

impl std::error::Error for FileSelectionError {}

async fn open_stream_engine<B: enginefs::backend::TorrentBackend + 'static>(
    engine_fs: &enginefs::BackendEngineFS<B>,
    info_hash: &str,
    requested: &str,
    trackers: Vec<String>,
    query: &PlaybackQuery,
) -> Result<(Arc<enginefs::engine::Engine<B::Handle>>, usize), Response> {
    let select = |files: &[enginefs::backend::BackendFileInfo]| {
        let candidates = files.iter().enumerate().map(|(index, file)| compat::FileCandidate {
            index,
            name: file.name.clone(),
            length: file.length,
        }).collect::<Vec<_>>();
        query.resolve_file(info_hash, requested, &candidates)
            .map_err(|(status, message)| FileSelectionError(status, message).into())
    };
    let opening = Instant::now();
    let opened = engine_fs.open_playback_file(info_hash, trackers, &select).await;
    let open_ms = opening.elapsed().as_millis() as u64;
    if open_ms >= 100 {
        tracing::info!(event = "playback_engine_open", info_hash = %info_hash, open_ms, opened = opened.is_ok());
    }
    opened
        .map_err(|error| {
            if let Some(shortage) = error.downcast_ref::<enginefs::cache_space::Shortage>() {
                return crate::disk_pressure::stream_shortage(*shortage);
            }
            if let Some(FileSelectionError(status, message)) = error.downcast_ref::<FileSelectionError>() {
                return (*status, message.clone()).into_response();
            }
            tracing::warn!(%info_hash, %error, "stream could not open torrent engine");
            (StatusCode::INTERNAL_SERVER_ERROR, format!("Failed to create engine: {error}"))
                .into_response()
        })
}

/// Reads the same disk-backed torrent file that the player will open later.
pub async fn prefetch_episode_start(
    state: &AppState,
    candidate: &crate::source_preview::Candidate,
) -> anyhow::Result<u64> {
    let hash = &candidate.hash;
    anyhow::ensure!(crate::playback_cache::valid_hash(hash), "invalid torrent hash");
    anyhow::ensure!(candidate.expected_episode.is_some(), "missing episode identity");
    anyhow::ensure!(state.download_engine_disk_backed, "disk-backed cache unavailable");
    let engine_fs = state.stream_engine();
    let _access = crate::playback_cache::access_gate().read_owned().await;
    anyhow::ensure!(!crate::playback_cache::is_playing(hash), "torrent already in playback");
    anyhow::ensure!(
        enginefs::cache_space::available(&engine_fs.download_dir)? >= enginefs::cache_space::SYSTEM_RESERVE,
        "insufficient cache space"
    );
    // Dropping the reader stops the range request. Retire the idle torrent too,
    // so the backend does not keep downloading, while retaining verified pieces.
    struct RetireAfterRead(Arc<enginefs::EngineFS>, String);
    impl Drop for RetireAfterRead {
        fn drop(&mut self) {
            let Self(engine, hash) = self;
            let (engine, hash) = (engine.clone(), hash.clone());
            tokio::spawn(async move {
                if !crate::playback_cache::is_playing(&hash) {
                    if let Err(error) = engine.retire_unreferenced_engine(&hash).await {
                        tracing::warn!(info_hash = %hash, %error, "next episode prefetch retirement failed");
                    }
                }
            });
        }
    }

    let _retire = RetireAfterRead(engine_fs.clone(), hash.clone());
    let query = PlaybackQuery {
        expected_episode: candidate.expected_episode.clone(),
        expected_series_names: candidate.expected_series_names.clone(),
        episode_air_date: candidate.episode_air_date,
        ..Default::default()
    };
    let index = candidate.file_index.map_or_else(|| "-1".to_owned(), |index| index.to_string());
    let trackers = compat::normalize_tracker_sources(candidate.trackers.clone());
    let (engine, index) = open_stream_engine(&engine_fs, hash, &index, trackers, &query)
        .await.map_err(|response| anyhow::anyhow!("could not open episode file (HTTP {})", response.status()))?;
    let mut file = engine.get_file_with_intent(index, 0, 0, PlaybackIntent::Background)
        .await.ok_or_else(|| anyhow::anyhow!("could not open episode reader"))?;
    let head = file.size.min(2 * 1024 * 1024);
    anyhow::ensure!(head > 0, "empty episode file");
    let bytes = tokio::io::copy(&mut (&mut file).take(head), &mut tokio::io::sink()).await?;
    anyhow::ensure!(bytes == head, "incomplete starting range");
    let size = file.size;
    let tail = size.saturating_sub(head).min(256 * 1024);
    if tail > 0 {
        file.seek(std::io::SeekFrom::Start(size - tail)).await?;
        let bytes = tokio::io::copy(&mut file.take(tail), &mut tokio::io::sink()).await?;
        anyhow::ensure!(bytes == tail, "incomplete ending range");
    }
    tracing::info!(info_hash = %hash, file_index = index, head, tail, "next episode ranges cached");
    Ok(head + tail)
}

#[derive(Default)]
struct PlaybackQuery {
    download: bool,
    hls: bool,
    filters: Vec<String>,
    expected_episode: Option<String>,
    expected_series_names: Vec<String>,
    episode_air_date: Option<u32>,
    http_capture_id: Option<u64>,
}

impl PlaybackQuery {
    fn parse(query: Option<&str>) -> Self {
        let mut parsed = Self::default();
        let Some(query) = query else {
            return parsed;
        };

        for field in query.split('&') {
            let (key, raw_value) = field.split_once('=').unwrap_or((field, ""));
            match key {
                "download" => parsed.download = query_value_is_true(raw_value),
                "hls" => parsed.hls = query_value_is_true(raw_value),
                "enginefs-intent" if raw_value.eq_ignore_ascii_case("hls") => {
                    parsed.hls = true;
                }
                "f" => {
                    if let Some((_, value)) = url::form_urlencoded::parse(field.as_bytes()).next() {
                        parsed.filters.push(value.into_owned());
                    }
                }
                PLAYBACK_EPISODE_QUERY => {
                    parsed.expected_episode = url::form_urlencoded::parse(field.as_bytes())
                        .next()
                        .map(|(_, value)| value.into_owned());
                }
                PLAYBACK_EPISODE_DATE_QUERY => parsed.episode_air_date = raw_value.parse().ok(),
                PLAYBACK_SERIES_NAME_QUERY if parsed.expected_series_names.len() < 12 => {
                    if let Some((_, name)) = url::form_urlencoded::parse(field.as_bytes()).next()
                        && !name.trim().is_empty() && name.len() <= 300
                    {
                        parsed.expected_series_names.push(name.into_owned());
                    }
                }
                crate::startup_ranges::HTTP_CAPTURE_QUERY => parsed.http_capture_id = raw_value.parse().ok(),
                // Tracker values can be numerous and heavily escaped. They are
                // decoded lazily only if this request must create an engine.
                _ => {}
            }
        }
        parsed
    }

    fn resolve_file(
        &self, hash: &str, requested: &str, files: &[compat::FileCandidate],
    ) -> Result<usize, (StatusCode, String)> {
        let Some(episode) = self.expected_episode.as_deref() else {
            return compat::resolve_file_idx(requested, files, &self.filters)
                .map_err(|error| (StatusCode::NOT_FOUND, error));
        };
        let requested_index = requested.parse::<usize>().ok();
        let outcome = EpisodeTarget::from_video_id(episode).ok_or(EpisodeMatch::Unknown)
            .and_then(|mut target| {
                target.air_date = self.episode_air_date;
                target.select_file_for_series(requested_index, files.iter()
                    .filter(|file| compat::is_video_name(&file.name))
                    .map(|file| (file.index, file.name.as_str())), &self.expected_series_names)
            });
        let actual = outcome.map_err(|verdict| {
            record_episode_file(hash, episode, requested_index, Err(verdict));
            let filename = requested_index.and_then(|index| files.iter().find(|file| file.index == index))
                .map(|file| file.name.as_str());
            tracing::warn!(episode, requested, filename, ?verdict, "torrent file does not match the selected episode");
            (StatusCode::UNPROCESSABLE_ENTITY, "No verified file for the selected episode".to_owned())
        })?;
        if Some(actual) != requested_index && resolved_episode_file(hash, episode, requested_index) != Some(actual) {
            tracing::info!(episode, requested, actual, "resolved alternate torrent file for selected episode");
        }
        record_episode_file(hash, episode, requested_index, Ok(actual));
        Ok(actual)
    }
}

fn query_value_is_true(value: &str) -> bool {
    value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
}

fn playback_intent_for_request(
    is_hls: bool,
    priority: u8,
    start: u64,
    requested_len: u64,
    file_size: u64,
    is_download: bool,
    is_partial: bool,
) -> PlaybackIntent {
    if priority == 255 {
        return PlaybackIntent::InternalProbe;
    }
    if priority == 0 {
        return PlaybackIntent::Background;
    }
    if is_download && (!is_partial || requested_len >= file_size.saturating_sub(start)) {
        return PlaybackIntent::DownloadFull;
    }
    if is_download && is_partial {
        return PlaybackIntent::DownloadRange;
    }
    if enginefs::backend::priorities::is_container_metadata_request(start, requested_len, file_size)
    {
        return PlaybackIntent::ContainerMetadata;
    }

    match (is_hls, start == 0) {
        (true, true) => PlaybackIntent::HlsInitial,
        (true, false) => PlaybackIntent::HlsSeek,
        (false, true) => PlaybackIntent::DirectInitial,
        (false, false) => PlaybackIntent::DirectSeek,
    }
}

fn content_type_for_name(name: &str) -> &'static str {
    if name.ends_with(".mp4") {
        "video/mp4"
    } else if name.ends_with(".mkv") {
        "video/x-matroska"
    } else if name.ends_with(".ts") {
        "video/mp2t"
    } else if name.ends_with(".avi") {
        "video/x-msvideo"
    } else if name.ends_with(".mov") {
        "video/quicktime"
    } else if name.ends_with(".wmv") {
        "video/x-ms-wmv"
    } else if name.ends_with(".webm") {
        "video/webm"
    } else if name.ends_with(".mp3") {
        "audio/mpeg"
    } else if name.ends_with(".m4a") {
        "audio/mp4"
    } else if name.ends_with(".aac") {
        "audio/aac"
    } else if name.ends_with(".flac") {
        "audio/flac"
    } else if name.ends_with(".wav") {
        "audio/wav"
    } else if name.ends_with(".ogg") {
        "audio/ogg"
    } else if name.ends_with(".opus") {
        "audio/opus"
    } else if name.ends_with(".ac3") {
        "audio/ac3"
    } else if name.ends_with(".eac3") || name.ends_with(".ec3") {
        "audio/eac3"
    } else {
        "application/octet-stream"
    }
}

pub(crate) async fn head_stream_video(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((info_hash, requested_idx)): Path<(String, String)>,
    RawQuery(query_str): RawQuery,
    http_trace: Option<Extension<Arc<crate::startup_ranges::HttpRequestTrace>>>,
) -> Response {
    let http_trace = http_trace.map(|Extension(trace)| trace);
    let request_start = Instant::now();
    let info_hash = info_hash.to_lowercase();
    let query = PlaybackQuery::parse(query_str.as_deref());
    let is_download = query.download;
    let prefer_disk_stream = state.download_engine_disk_backed;
    let engine_fs = if prefer_disk_stream {
        state.download_engine.clone()
    } else {
        state.engine.clone()
    };

    if let Some(trace) = &http_trace { trace.stage("opening_torrent"); }
    let (engine, idx) = match open_stream_engine(
        &engine_fs, &info_hash, &requested_idx, parse_trackers(query_str.as_deref()), &query,
    ).await {
        Ok(opened) => opened,
        Err(response) => return response,
    };

    if let Some(trace) = &http_trace { trace.stage("reading_file_metadata"); }
    let _metadata_resolution = MetadataResolutionGuard::acquire(&engine).await;
    let files = engine.handle.get_files().await;
    let Some(file_info) = files.get(idx) else {
        return (StatusCode::NOT_FOUND, "File not found").into_response();
    };
    let size = file_info.length;
    let name = &file_info.name;

    let range_header = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let (start, end, is_partial) = if let Some(range) = &range_header {
        if let Some((start, end)) = parse_range(range, size) {
            (start, end, true)
        } else {
            return (StatusCode::RANGE_NOT_SATISFIABLE, "Range Not Satisfiable").into_response();
        }
    } else {
        (0, size.saturating_sub(1), false)
    };

    let content_length = end.saturating_sub(start) + 1;
    let mut res_headers = header::HeaderMap::new();
    res_headers.insert(
        header::CONTENT_TYPE,
        content_type_for_name(name).parse().unwrap(),
    );
    res_headers.insert(header::CONTENT_LENGTH, content_length.into());
    res_headers.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
    if is_partial {
        res_headers.insert(
            header::CONTENT_RANGE,
            format!("bytes {}-{}/{}", start, end, size).parse().unwrap(),
        );
    }
    if is_download {
        res_headers.insert(
            header::CONTENT_DISPOSITION,
            compat::content_disposition_attachment(name),
        );
    }
    compat::add_dlna_headers(&mut res_headers);

    tracing::debug!(
        "head_stream_video: Responded in {:?} for {} idx={} range {}-{}",
        request_start.elapsed(),
        info_hash,
        idx,
        start,
        end
    );

    if is_partial {
        (StatusCode::PARTIAL_CONTENT, res_headers, Body::empty()).into_response()
    } else {
        (StatusCode::OK, res_headers, Body::empty()).into_response()
    }
}

pub(crate) async fn stream_video(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((info_hash, requested_idx)): Path<(String, String)>,
    RawQuery(query_str): RawQuery,
    http_trace: Option<Extension<Arc<crate::startup_ranges::HttpRequestTrace>>>,
) -> Response {
    let http_trace = http_trace.map(|Extension(trace)| trace);
    let request_start = Instant::now();
    let info_hash = info_hash.to_lowercase();
    let stream_id = NEXT_STREAM_ID.fetch_add(1, Ordering::Relaxed);
    let query = PlaybackQuery::parse(query_str.as_deref());
    let is_download = query.download;
    let prefer_disk_stream = state.download_engine_disk_backed;
    let engine_fs = if prefer_disk_stream {
        state.download_engine.clone()
    } else {
        state.engine.clone()
    };
    let download_storage_mode = if prefer_disk_stream {
        "diskBacked"
    } else {
        "memoryOnly"
    };

    tracing::debug!(
        stream_id,
        info_hash = %info_hash,
        file_idx = %requested_idx,
        "stream_video request"
    );

    if let Some(trace) = &http_trace { trace.stage("opening_torrent"); }
    let (engine, idx) = match open_stream_engine(
        &engine_fs, &info_hash, &requested_idx, parse_trackers(query_str.as_deref()), &query,
    ).await {
        Ok(opened) => opened,
        Err(response) => return response,
    };
    let engine_open_ms = request_start.elapsed().as_millis() as u64;

    if let Some(trace) = &http_trace { trace.stage("reading_file_metadata"); }
    let mut _metadata_resolution = MetadataResolutionGuard::acquire(&engine).await;
    let files = engine.handle.get_files().await;
    let Some(file_info) = files.get(idx) else {
        tracing::warn!(
            stream_id,
            info_hash = %info_hash,
            file_idx = idx,
            "stream_video file index not found before stream start"
        );
        return (StatusCode::NOT_FOUND, "File not found").into_response();
    };
    let size = file_info.length;
    let name = file_info.name.clone();

    let range_header = headers
        .get(header::RANGE)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let (start, end, is_partial) = if let Some(range) = &range_header {
        if let Some((start, end)) = parse_range(range, size) {
            (start, end, true)
        } else {
            tracing::warn!(
                stream_id,
                info_hash = %info_hash,
                file_idx = idx,
                range = %range,
                "stream_video invalid range header"
            );
            return (StatusCode::RANGE_NOT_SATISFIABLE, "Range Not Satisfiable").into_response();
        }
    } else {
        (0, size.saturating_sub(1), false)
    };
    let requested_content_length = if size == 0 {
        0
    } else {
        end.saturating_sub(start) + 1
    };
    if let Some(episode) = query.expected_episode.as_deref()
        && start == 0
    {
        tracing::info!(%info_hash, episode, idx, filename = %name, "serving verified episode file");
    }
    if let Some(cache_root) = engine_fs.download_dir.parent() {
        crate::playback_cache::remember_files(
            cache_root, &info_hash,
            &files.iter().map(|file| file.name.clone()).collect::<Vec<_>>(),
            &requested_idx, idx,
        ).await;
    }
    let start_offset_hint = start;
    // Parse priority from enginefs-prio header
    let priority: u8 = if let Some(prio_val) = headers.get("enginefs-prio") {
        prio_val.to_str().unwrap_or("1").parse().unwrap_or(1)
    } else {
        1
    };
    let playback_intent = playback_intent_for_request(
        query.hls,
        priority,
        start,
        requested_content_length,
        size,
        is_download,
        is_partial,
    );
    let internal_probe = playback_intent == PlaybackIntent::InternalProbe;
    let native_lifecycle = engine.handle.manages_playback_lifecycle();
    if !is_download && !is_partial && start == 0 {
        tracing::info!(
            stream_id,
            info_hash = %info_hash,
            file_idx = idx,
            intent = ?playback_intent,
            "playback request without Range; treating as direct initial, not full download"
        );
    }

    // --- Stream Lifecycle: Notify start only after validation has succeeded. ---
    if !internal_probe {
        engine_fs.on_stream_start(&info_hash, idx).await;
    }
    if query.hls && !internal_probe {
        engine_fs
            .refresh_hls_playback(&info_hash, idx, "hls-loopback")
            .await;
    }
    if !native_lifecycle && !internal_probe {
        engine_fs
            .activate_multifile_file_for_playback(
                &info_hash,
                idx,
                Some(HotFilePriorityPlan {
                    file_idx: idx,
                    start_offset: start_offset_hint,
                    priority,
                    intent: playback_intent,
                    bitrate_bytes_per_sec: None,
                }),
                "stream-read",
            )
            .await;
    }
    let lifecycle = StreamLifecycleGuard::new(engine_fs.clone(), info_hash.clone(), idx, stream_id, !internal_probe);
    if !is_download && !internal_probe {
        let engine = state.engine.clone();
        let download_engine = state.download_engine.clone();
        let playing_hash = info_hash.clone();
        tokio::spawn(async move {
            engine.focus_playback_torrent(&playing_hash).await;
            if !Arc::ptr_eq(&engine, &download_engine) {
                download_engine.focus_playback_torrent(&playing_hash).await;
            }
        });
    }
    if !native_lifecycle && !internal_probe {
        engine_fs.focus_torrent(&info_hash).await;
    }

    let startup_range = (!is_download && !query.hls && !internal_probe && !enginefs::content_sniff::is_subtitle_name(&name))
        .then(|| {
            tracing::info!(event = "playback_http_stage", phase = "opening_reader", stream_id,
                info_hash = %info_hash, file_idx = idx, range_start = start, range_end = end, engine_open_ms,
                elapsed_ms = request_start.elapsed().as_millis() as u64);
            crate::startup_ranges::ActiveRange::new(stream_id, &info_hash, idx, start, end)
        });
    // Await the async get_file
    tracing::debug!(
        stream_id,
        info_hash = %info_hash,
        file_idx = idx,
        start_offset = start_offset_hint,
        priority,
        intent = ?playback_intent,
        "stream_video calling get_file"
    );
    if let Some(trace) = &http_trace { trace.stage("opening_reader"); }
    if let Some(mut file) = engine
        .get_file_with_intent(idx, start_offset_hint, priority, playback_intent)
        .await
    {
        if let Some(trace) = &http_trace { trace.stage("reader_ready"); }
        if startup_range.is_some() {
            tracing::info!(event = "playback_http_stage", phase = "reader_ready", stream_id,
                info_hash = %info_hash, file_idx = idx, range_start = start, range_end = end,
                elapsed_ms = request_start.elapsed().as_millis() as u64);
        }
        tracing::debug!(
            stream_id,
            info_hash = %info_hash,
            file_idx = idx,
            size = file.size,
            "stream_video get_file returned success"
        );
        let size = file.size;
        let name = if file.name.is_empty() {
            name
        } else {
            file.name.clone()
        };
        record_playback_filename(&info_hash, &requested_idx, query.expected_episode.as_deref(), &name);

        tracing::debug!(
            stream_id,
            info_hash = %info_hash,
            file_idx = idx,
            "stream_video range request: {}-{} (total {})",
            start,
            end,
            size
        );

        if start >= size {
            tracing::warn!(
                stream_id,
                info_hash = %info_hash,
                file_idx = idx,
                start,
                size,
                "stream_video range not satisfiable"
            );
            return (StatusCode::RANGE_NOT_SATISFIABLE, "Range Not Satisfiable").into_response();
        }

        // Seek to the start position
        if start > 0 {
            tracing::debug!(
                stream_id,
                info_hash = %info_hash,
                file_idx = idx,
                start,
                "stream_video seeking"
            );
            if let Some(trace) = &http_trace { trace.stage("seeking_range"); }
            if let Err(e) = file.seek(std::io::SeekFrom::Start(start)).await {
                tracing::warn!(
                    stream_id,
                    info_hash = %info_hash,
                    file_idx = idx,
                    error = %e,
                    "stream_video seek error"
                );
                return (StatusCode::INTERNAL_SERVER_ERROR, "Seek failed").into_response();
            }
            tracing::debug!(stream_id, "stream_video seek complete");
        }

        let content_length = requested_content_length;
        let mut res_headers = header::HeaderMap::new();

        let mime = content_type_for_name(&name);

        // Log detected file type
        tracing::debug!(
            stream_id,
            info_hash = %info_hash,
            file_idx = idx,
            content_type = mime,
            file_name = %name,
            "media file detected"
        );

        res_headers.insert(header::CONTENT_TYPE, mime.parse().unwrap());

        res_headers.insert(header::CONTENT_LENGTH, content_length.into());
        res_headers.insert(header::ACCEPT_RANGES, "bytes".parse().unwrap());
        if is_partial {
            res_headers.insert(
                header::CONTENT_RANGE,
                format!("bytes {}-{}/{}", start, end, size).parse().unwrap(),
            );
        }
        if is_download {
            res_headers.insert(
                header::CONTENT_DISPOSITION,
                compat::content_disposition_attachment(&name),
            );
        }
        compat::add_dlna_headers(&mut res_headers);

        if let Some(range) = &startup_range {
            range.begin_reading();
        }
        // Limit the body to the requested range while the reader waits asynchronously
        // for torrent pieces that have not arrived yet.
        let reader = file.take(content_length);

        // Use ReaderStream to convert AsyncRead to Stream for Axum Body
        // OPTIMIZATION: Use 256KB buffer for improved throughput with large pieces
        // Larger buffer = fewer poll_read calls = less priority calculation overhead
        let base_stream = tokio_util::io::ReaderStream::with_capacity(reader, 262144);

        // Wrap with StreamGuard to notify when stream ends
        let guarded_stream = StreamGuard {
            inner: base_stream,
            lifecycle,
            startup_range,
            measurement: (!is_download && !query.hls && !internal_probe).then(|| BodyMeasurement {
                request_id: http_trace.as_ref().map(|trace| trace.id()),
                requested_at: request_start,
                range_start: start,
                range_end: end,
                bytes: 0,
                last_data: None,
                last_report: Instant::now(),
                ended: None,
                capture: query.http_capture_id.and_then(|id| crate::startup_ranges::http_capture(id, &info_hash)),
            }),
        };
        let body = Body::from_stream(guarded_stream);

        let response_elapsed_ms = request_start.elapsed().as_millis() as u64;
        if response_elapsed_ms >= 100 {
            tracing::info!(
                stream_id,
                info_hash = %info_hash,
                file_idx = idx,
                elapsed_ms = response_elapsed_ms,
                range_start = start,
                range_end = end,
                partial = is_partial,
                download_storage_mode,
                stage = "http_response_ready",
                "startup: direct stream response ready"
            );
        } else {
            tracing::debug!(
                stream_id,
                info_hash = %info_hash,
                file_idx = idx,
                elapsed_ms = response_elapsed_ms,
                range_start = start,
                range_end = end,
                partial = is_partial,
                download_storage_mode,
                stage = "http_response_ready",
                "startup: direct stream response ready"
            );
        }

        if is_partial {
            (StatusCode::PARTIAL_CONTENT, res_headers, body).into_response()
        } else {
            (StatusCode::OK, res_headers, body).into_response()
        }
    } else {
        tracing::warn!(
            stream_id,
            info_hash = %info_hash,
            file_idx = idx,
            "stream_video get_file returned none after stream start"
        );
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to open stream reader",
        )
            .into_response()
    }
}

fn parse_range(header: &str, size: u64) -> Option<(u64, u64)> {
    let prefix = "bytes=";
    if !header.starts_with(prefix) || size == 0 {
        return None;
    }

    let range_str = &header[prefix.len()..];
    let parts: Vec<&str> = range_str.split('-').collect();
    if parts.len() != 2 {
        return None;
    }

    let start_str = parts[0];
    let end_str = parts[1];

    if start_str.is_empty() {
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = size.saturating_sub(suffix);
        return Some((start, size - 1));
    }

    let start: u64 = start_str.parse().ok()?;
    let end = if end_str.is_empty() {
        size - 1
    } else {
        end_str.parse().ok()?
    };

    if start > end || start >= size {
        return None;
    }

    Some((start, end.min(size - 1)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn episode_regression_tracks_a_verified_file_at_the_requested_index() {
        let query = PlaybackQuery::parse(Some("pajdflix-episode=tt14688458%3A1%3A4"));
        let hash = "episode-verified-at-requested-index";
        let episode = "tt14688458:1:4";
        let file = |name: &str| compat::FileCandidate { index: 0, name: name.into(), length: 100 };
        assert_eq!(resolved_episode_file(hash, episode, Some(0)), None);
        assert_eq!(query.resolve_file(hash, "0", &[file("Silo.1x04.mkv")]), Ok(0));
        assert_eq!(resolved_episode_file(hash, episode, Some(0)), Some(0));
        assert!(query.resolve_file(hash, "0", &[file("Silo.1x03.mkv")]).is_err());
        assert_eq!(resolved_episode_file(hash, episode, Some(0)), None);
        assert!(episode_file_rejected(hash, episode, Some(0)));
        assert!(episode_file_mismatch(hash, episode, Some(0)));
        assert!(!episode_file_mismatch(hash, episode, Some(1)));
        assert!(query.resolve_file(hash, "0", &[file("Read Me.txt")]).is_err());
        assert!(episode_file_rejected(hash, episode, Some(0)));
        assert!(!episode_file_mismatch(hash, episode, Some(0)));
        assert_eq!(query.resolve_file(hash, "0", &[file("Silo.1x04.mkv")]), Ok(0));
        assert_eq!(resolved_episode_file(hash, episode, Some(0)), Some(0));
        assert!(!episode_file_rejected(hash, episode, Some(0)));
    }

    #[test]
    fn episode_regression_rejects_a_different_series_with_the_same_number() {
        let query = PlaybackQuery::parse(Some(concat!(
            "pajdflix-episode=tt0944947%3A2%3A1",
            "&pajdflix-series-name=Game+of+Thrones&pajdflix-series-name=Gra+o+tron",
        )));
        let files = [
            compat::FileCandidate { index: 0, name: "The.Game.2021.S02E01.FRENCH.mp4".into(), length: 10 },
            compat::FileCandidate { index: 1, name: "Gra.o.tron.S02E01.mkv".into(), length: 100 },
        ];
        let hash = "episode-series-regression";
        assert_eq!(query.resolve_file(hash, "0", &files[..1]).unwrap_err().0, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(query.resolve_file(hash, "0", &files), Ok(1));
        assert_eq!(resolved_episode_file(hash, "tt0944947:2:1", Some(0)), Some(1));
    }

    #[test]
    fn episode_regression_rejects_the_actual_file_from_another_season() {
        let query = PlaybackQuery::parse(Some("pajdflix-episode=tt14688458%3A1%3A4"));
        let hash = "episode-regression";
        let mut files = vec![compat::FileCandidate {
            index: 0, name: "Silo (2023) S01/Silo (2023) - S03.E10.mkv".into(), length: 100,
        }];
        assert_eq!(
            query.resolve_file(hash, "0", &files).unwrap_err().0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        assert!(episode_file_rejected(hash, "tt14688458:1:4", Some(0)));
        assert_eq!(PlaybackQuery::default().resolve_file(hash, "0", &files), Ok(0));
        files.push(compat::FileCandidate { index: 1, name: "Silo.1x04.mkv".into(), length: 80 });
        assert_eq!(query.resolve_file(hash, "0", &files), Ok(1));
        assert_eq!(resolved_episode_file(hash, "tt14688458:1:4", Some(0)), Some(1));
        assert!(!episode_file_rejected(hash, "tt14688458:1:4", Some(0)));
        files[1].name = "Silo.S01E03-E04.mkv".into();
        assert_eq!(query.resolve_file(hash, "0", &files).unwrap_err().0, StatusCode::UNPROCESSABLE_ENTITY);
    }

    #[test]
    fn metadata_resolution_guard_balances_the_active_reader_count() {
        let active_readers = Arc::new(AtomicUsize::new(0));
        {
            let _guard = MetadataResolutionGuard {
                active_readers: active_readers.clone(),
            };
            active_readers.fetch_add(1, Ordering::SeqCst);
            assert_eq!(active_readers.load(Ordering::SeqCst), 1);
        }
        assert_eq!(active_readers.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn parses_standard_ranges() {
        assert_eq!(parse_range("bytes=0-0", 10), Some((0, 0)));
        assert_eq!(parse_range("bytes=5-", 10), Some((5, 9)));
        assert_eq!(parse_range("bytes=-4", 10), Some((6, 9)));
    }

    #[test]
    fn rejects_invalid_ranges() {
        assert_eq!(parse_range("items=0-1", 10), None);
        assert_eq!(parse_range("bytes=9-1", 10), None);
        assert_eq!(parse_range("bytes=10-11", 10), None);
        assert_eq!(parse_range("bytes=0-0", 0), None);
    }



    #[test]
    fn full_download_uses_download_full_intent() {
        assert_eq!(
            playback_intent_for_request(false, 1, 0, 10_000, 10_000, true, false),
            PlaybackIntent::DownloadFull
        );
    }

    #[test]
    fn ranged_download_uses_download_range_intent() {
        assert_eq!(
            playback_intent_for_request(false, 1, 500, 1, 10_000, true, true),
            PlaybackIntent::DownloadRange
        );
    }

    #[test]
    fn full_file_range_download_uses_download_full_intent() {
        assert_eq!(
            playback_intent_for_request(false, 1, 0, 10_000, 10_000, true, true),
            PlaybackIntent::DownloadFull
        );
    }

    #[test]
    fn resumed_full_remaining_download_uses_download_full_intent() {
        assert_eq!(
            playback_intent_for_request(false, 1, 5_000, 5_000, 10_000, true, true),
            PlaybackIntent::DownloadFull
        );
    }

    #[test]
    fn playback_without_range_is_direct_initial_not_download() {
        assert_eq!(
            playback_intent_for_request(false, 1, 0, 10_000, 10_000, false, false),
            PlaybackIntent::DirectInitial
        );
    }

    #[test]
    fn tail_playback_range_is_container_metadata() {
        let file_size = 100 * 1024 * 1024;
        let tail = enginefs::backend::priorities::container_metadata_start(file_size);
        assert_eq!(
            playback_intent_for_request(false, 1, tail, 1024, file_size, false, true),
            PlaybackIntent::ContainerMetadata
        );
    }

    #[test]
    fn large_tail_playback_range_stays_direct_seek() {
        let file_size = 100 * 1024 * 1024;
        let tail = enginefs::backend::priorities::container_metadata_start(file_size);
        assert_eq!(
            playback_intent_for_request(
                false,
                1,
                tail,
                enginefs::backend::priorities::MAX_CONTAINER_METADATA_WINDOW_BYTES + 1,
                file_size,
                false,
                true
            ),
            PlaybackIntent::DirectSeek
        );
    }

    #[test]
    fn small_file_non_tail_range_stays_direct_seek() {
        let file_size = 8 * 1024 * 1024;
        assert_eq!(
            playback_intent_for_request(false, 1, 1024 * 1024, 1024, file_size, false, true),
            PlaybackIntent::DirectSeek
        );
    }

    #[test]
    fn playback_query_extracts_controls_without_decoding_trackers() {
        let query = PlaybackQuery::parse(Some(
            "tr=udp%3A%2F%2Fone&tr=https%3A%2F%2Ftwo&f=Episode+02&download=1&hls=true",
        ));

        assert!(query.download);
        assert!(query.hls);
        assert_eq!(query.filters, ["Episode 02"]);
    }

    #[test]
    fn tracker_list_can_bootstrap_hash_only_playback_requests() {
        let trackers = parse_trackers(Some(
            "tr=tracker%3Ahttps%253A%252F%252Ftracker.example%252Fannounce&tr=https%3A%2F%2Fbackup.example%2Fannounce",
        ));
        assert_eq!(
            trackers,
            vec![
                "https://tracker.example/announce",
                "https://backup.example/announce"
            ]
        );
    }
}
