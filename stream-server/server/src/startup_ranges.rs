use stream_ranking::startup::{FAST_STALL_MS, PREVIEW_PROGRESS_WINDOW_MS, PayloadProgress};
use axum::{extract::Request, http::{Method, StatusCode}, middleware::Next, response::Response};

use std::{
    collections::HashMap,
    sync::{Arc, LazyLock, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}},
    time::Instant,
};

struct RangeState {
    hash: String,
    file: usize,
    start: u64,
    end: u64,
    sent_bytes: u64,
    reading: bool,
    waiting_since: Option<Instant>,
    payload: PayloadProgress,
    first_data: Option<Instant>,
    last_data: Option<Instant>,
}

static RANGES: LazyLock<Mutex<HashMap<u64, RangeState>>> = LazyLock::new(Default::default);

static NEXT_CAPTURE: AtomicU64 = AtomicU64::new(1);
static NEXT_HTTP_REQUEST: AtomicU64 = AtomicU64::new(1);
static HTTP_CAPTURES: LazyLock<Mutex<HashMap<u64, Arc<HttpCaptureState>>>> = LazyLock::new(Default::default);
pub const HTTP_CAPTURE_QUERY: &str = "_playback_trace";

#[derive(Clone, Copy, Default, serde::Serialize)]
pub struct HttpCaptureSnapshot {
    pub body_bytes: u64,
    pub first_body_ms: Option<u64>,
    pub head_requests: u64,
    pub get_requests: u64,
    pub first_request_ms: Option<u64>,
    pub last_stage: Option<&'static str>,
    pub last_status: Option<u16>,
    pub cancelled_requests: u64,
}

pub(crate) struct HttpCaptureState {
    hash: String,
    start: Instant,
    active: AtomicBool,
    snapshot: Mutex<HttpCaptureSnapshot>,
}

impl HttpCaptureState {
    pub(crate) fn record(&self, len: usize) {
        if !self.active.load(Ordering::Relaxed) { return; }
        let mut snapshot = self.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        snapshot.body_bytes = snapshot.body_bytes.saturating_add(len as u64);
        snapshot.first_body_ms.get_or_insert_with(|| self.start.elapsed().as_millis() as u64);
    }
}

pub struct PlaybackHttpCapture {
    id: u64,
    state: Arc<HttpCaptureState>,
}

impl PlaybackHttpCapture {
    pub fn new(hash: String) -> Self {
        let id = NEXT_CAPTURE.fetch_add(1, Ordering::Relaxed);
        let state = Arc::new(HttpCaptureState {
            hash, start: Instant::now(), active: AtomicBool::new(true),
            snapshot: Mutex::new(HttpCaptureSnapshot::default()),
        });
        HTTP_CAPTURES.lock().unwrap_or_else(|e| e.into_inner()).insert(id, state.clone());
        Self { id, state }
    }

    pub fn id(&self) -> u64 { self.id }

    pub fn snapshot(&self) -> HttpCaptureSnapshot {
        *self.state.snapshot.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Drop for PlaybackHttpCapture {
    fn drop(&mut self) {
        self.state.active.store(false, Ordering::Relaxed);
        HTTP_CAPTURES.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.id);
    }
}

pub(crate) fn http_capture(id: u64, hash: &str) -> Option<Arc<HttpCaptureState>> {
    HTTP_CAPTURES.lock().unwrap_or_else(|e| e.into_inner()).get(&id)
        .filter(|capture| capture.hash.eq_ignore_ascii_case(hash)).cloned()
}

pub(crate) struct HttpRequestTrace {
    id: u64,
    hash: String,
    file_index: i64,
    method: Method,
    capture_id: Option<u64>,
    capture: Option<Arc<HttpCaptureState>>,
    started: Instant,
    stage: Mutex<&'static str>,
}

impl HttpRequestTrace {
    pub(crate) fn id(&self) -> u64 { self.id }

    pub(crate) fn stage(&self, phase: &'static str) {
        *self.stage.lock().unwrap_or_else(|e| e.into_inner()) = phase;
        if let Some(capture) = &self.capture {
            capture.snapshot.lock().unwrap_or_else(|e| e.into_inner()).last_stage = Some(phase);
        }
        tracing::info!(event = "playback_http_request_stage", request_id = self.id, capture_id = ?self.capture_id,
            info_hash = %self.hash, method = %self.method, phase,
            elapsed_ms = self.started.elapsed().as_millis() as u64);
    }

    fn finish(&self, status: Option<StatusCode>) {
        let last_stage = *self.stage.lock().unwrap_or_else(|e| e.into_inner());
        let code = status.map(|value| value.as_u16());
        if let Some(capture) = &self.capture {
            let mut snapshot = capture.snapshot.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(code) = code {
                snapshot.last_status = Some(code);
            } else {
                snapshot.cancelled_requests += 1;
            }
        }
        tracing::info!(event = "playback_http_request_end", request_id = self.id, capture_id = ?self.capture_id,
            info_hash = %self.hash, method = %self.method, file_index = self.file_index, last_stage,
            status = ?code, cancelled = status.is_none(), elapsed_ms = self.started.elapsed().as_millis() as u64);
    }
}

pub(crate) fn http_request_stage(request: &Request, phase: &'static str) {
    if let Some(trace) = request.extensions().get::<Arc<HttpRequestTrace>>() {
        trace.stage(phase);
    }
}

fn torrent_request_path(path: &str) -> Option<(&str, i64)> {
    let path = path.strip_prefix('/')?;
    let path = path.strip_prefix("stream/").unwrap_or(path);
    let (hash, index) = path.split_once('/')?;
    if !crate::playback_cache::valid_hash(hash) { return None; }
    let index = index.parse::<i64>().ok().filter(|&value| value >= -1)?;
    Some((hash, index))
}

struct PendingHttpRequest(Option<Arc<HttpRequestTrace>>);

impl Drop for PendingHttpRequest {
    fn drop(&mut self) {
        if let Some(trace) = &self.0 { trace.finish(None); }
    }
}

pub(crate) async fn trace_http_request(mut request: Request, next: Next) -> Response {
    if !matches!(*request.method(), Method::GET | Method::HEAD) {
        return next.run(request).await;
    }
    let Some((hash, file_index)) = torrent_request_path(request.uri().path()) else {
        return next.run(request).await;
    };
    let capture_id = request.uri().query().and_then(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == HTTP_CAPTURE_QUERY)
            .and_then(|(_, value)| value.parse::<u64>().ok())
    });
    let capture = capture_id.and_then(|id| http_capture(id, hash));
    let method = request.method().clone();
    if let Some(capture) = &capture {
        let mut snapshot = capture.snapshot.lock().unwrap_or_else(|e| e.into_inner());
        if method == Method::HEAD { snapshot.head_requests += 1; }
        else { snapshot.get_requests += 1; }
        snapshot.first_request_ms.get_or_insert_with(|| capture.start.elapsed().as_millis() as u64);
        snapshot.last_stage = Some("received");
    }
    let trace = Arc::new(HttpRequestTrace {
        id: NEXT_HTTP_REQUEST.fetch_add(1, Ordering::Relaxed),
        hash: hash.to_ascii_lowercase(), file_index, method,
        capture_id: capture_id.filter(|_| capture.is_some()), capture,
        started: Instant::now(), stage: Mutex::new("received"),
    });
    tracing::info!(event = "playback_http_request_received", request_id = trace.id, capture_id = ?trace.capture_id,
        info_hash = %trace.hash, method = %trace.method, file_index, has_range = request.headers().contains_key(axum::http::header::RANGE));
    request.extensions_mut().insert(trace.clone());
    let mut pending = PendingHttpRequest(Some(trace));
    let response = next.run(request).await;
    if let Some(trace) = pending.0.take() { trace.finish(Some(response.status())); }
    response
}

pub struct ActiveRange(u64);

impl ActiveRange {
    pub fn new(id: u64, hash: &str, file: usize, start: u64, end: u64) -> Self {
        RANGES.lock().unwrap_or_else(|e| e.into_inner()).insert(id, RangeState {
            hash: hash.to_owned(), file, start, end, sent_bytes: 0, reading: false,
            waiting_since: Some(Instant::now()), payload: PayloadProgress::default(),
            first_data: None, last_data: None,
        });
        Self(id)
    }

    pub fn begin_reading(&self) {
        if let Some(state) = RANGES.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&self.0) {
            state.reading = true;
        }
    }

    pub fn waiting(&self) {
        if let Some(state) = RANGES.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&self.0) {
            state.waiting_since.get_or_insert_with(Instant::now);
        }
    }

    pub fn data(&self, bytes: usize) {
        if bytes == 0 { return; }
        if let Some(state) = RANGES.lock().unwrap_or_else(|e| e.into_inner()).get_mut(&self.0) {
            state.waiting_since = None;
            let now = Instant::now();
            state.first_data.get_or_insert(now);
            state.last_data = Some(now);
            state.sent_bytes = state.sent_bytes.saturating_add(bytes as u64);
            state.payload.record(now, bytes as u64);
        }
    }
}

impl Drop for ActiveRange {
    fn drop(&mut self) {
        RANGES.lock().unwrap_or_else(|e| e.into_inner()).remove(&self.0);
    }
}

#[derive(Default)]
pub struct RangeProgress {
    pub reading: bool,
    pub last_data_age_ms: Option<u64>,
    pub blocked_ms: Option<u64>,
    pub first_video_data: Option<Instant>,
    pub last_video_data: Option<Instant>,
    pub sustained_payload: bool,
    pub requested_range: Option<RequestedRange>,
}

#[derive(serde::Serialize)]
pub struct RequestedRange {
    stream_id: u64,
    file_idx: usize,
    range_start: u64,
    range_end: u64,
    sent_bytes: u64,
    waiting_ms: Option<u64>,
    phase: &'static str,
}

pub fn sample(hash: &str, file: Option<usize>) -> RangeProgress {
    sample_in_window(hash, file, FAST_STALL_MS)
}

pub fn sample_in_window(hash: &str, file: Option<usize>, window_ms: u64) -> RangeProgress {
    let ranges = RANGES.lock().unwrap_or_else(|e| e.into_inner());
    let matching = ranges.iter().filter(|(_, range)| {
        range.hash.eq_ignore_ascii_case(hash) && file.is_none_or(|file| file == range.file)
    });
    let now = Instant::now();
    let age = |at| now.saturating_duration_since(at).as_millis() as u64;
    let mut progress = RangeProgress::default();
    for (&id, range) in matching {
        let blocked = range.waiting_since.map(age);
        if progress.requested_range.as_ref().is_none_or(|current|
            (blocked.unwrap_or(0), id) > (current.waiting_ms.unwrap_or(0), current.stream_id))
        {
            progress.requested_range = Some(RequestedRange {
                stream_id: id, file_idx: range.file, range_start: range.start, range_end: range.end,
                sent_bytes: range.sent_bytes, waiting_ms: blocked,
                phase: if range.reading { "http_body" } else { "opening_reader" },
            });
        }
        progress.reading |= range.reading;
        progress.last_data_age_ms = progress.last_data_age_ms.into_iter().chain(range.payload.age_of_progress_ms(now, window_ms)).min();
        progress.blocked_ms = progress.blocked_ms.into_iter().chain(blocked).max();
        progress.sustained_payload |= range.payload.has_sustained_progress(now, blocked);
        progress.first_video_data = progress.first_video_data.into_iter().chain(range.first_data).min();
        progress.last_video_data = progress.last_video_data.into_iter().chain(range.last_data).max();
    }
    progress.sustained_payload &= progress.blocked_ms.is_none_or(|blocked| blocked < PREVIEW_PROGRESS_WINDOW_MS);
    progress
}

impl RangeProgress {
    pub fn flags(&self, stall_ms: u64) -> i32 {
        i32::from(self.last_data_age_ms.is_some_and(|age| age < stall_ms))
            | (i32::from(self.blocked_ms.is_some_and(|age| age >= stall_ms)) << 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, middleware::from_fn, routing::get};
    use std::time::Duration;
    use tower::ServiceExt;

    #[tokio::test]
    async fn http_trace_links_head_and_get_to_the_matching_attempt() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let capture = PlaybackHttpCapture::new(hash.to_owned());
        let unrelated = PlaybackHttpCapture::new("a".repeat(40));
        let app = Router::new()
            .route("/stream/{hash}/{index}", get(|request: Request| async move {
                http_request_stage(&request, "opening_torrent");
                StatusCode::BAD_GATEWAY
            }))
            .layer(from_fn(trace_http_request));

        for (method, capture_id) in [
            (Method::HEAD, capture.id()),
            (Method::GET, unrelated.id()),
            (Method::GET, capture.id()),
        ] {
            let request = Request::builder().method(method)
                .uri(format!("/stream/{hash}/0?{HTTP_CAPTURE_QUERY}={capture_id}"))
                .body(Body::empty()).unwrap();
            let response = app.clone().oneshot(request).await.unwrap();
            assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        }

        let snapshot = capture.snapshot();
        assert_eq!((snapshot.head_requests, snapshot.get_requests), (1, 1));
        assert!(snapshot.first_request_ms.is_some());
        assert_eq!(snapshot.last_stage, Some("opening_torrent"));
        assert_eq!(snapshot.last_status, Some(502));
        assert_eq!(snapshot.body_bytes, 0);
        assert_eq!(snapshot.cancelled_requests, 0);
        assert!(unrelated.snapshot().first_request_ms.is_none());
    }

    #[tokio::test]
    async fn http_trace_records_a_request_dropped_before_response() {
        let hash = "0123456789abcdef0123456789abcdef01234567";
        let capture = PlaybackHttpCapture::new(hash.to_owned());
        let app = Router::new()
            .route("/{hash}/{index}", get(|request: Request| async move {
                http_request_stage(&request, "waiting_for_cache_read");
                std::future::pending::<StatusCode>().await
            }))
            .layer(from_fn(trace_http_request));
        let request = Request::builder()
            .uri(format!("/{hash}/-1?{HTTP_CAPTURE_QUERY}={}", capture.id()))
            .body(Body::empty()).unwrap();
        let mut response = Box::pin(app.oneshot(request));
        assert!(std::future::poll_fn(|cx| {
            std::task::Poll::Ready(std::future::Future::poll(response.as_mut(), cx).is_pending())
        }).await);
        drop(response);
        let snapshot = capture.snapshot();
        assert_eq!(snapshot.get_requests, 1);
        assert_eq!(snapshot.cancelled_requests, 1);
        assert_eq!(snapshot.last_stage, Some("waiting_for_cache_read"));
        assert_eq!(snapshot.last_status, None);
    }

    #[test]
    fn http_capture_counts_only_the_tagged_playback_attempt() {
        let first = PlaybackHttpCapture::new("same-hash".to_owned());
        let next = PlaybackHttpCapture::new("same-hash".to_owned());
        assert!(http_capture(first.id(), "other-hash").is_none());
        let first_request = http_capture(first.id(), "same-hash").unwrap();
        let range_request = http_capture(first.id(), "same-hash").unwrap();
        first_request.record(1024);
        range_request.record(4096);
        assert_eq!(first.snapshot().body_bytes, 5120);
        assert!(first.snapshot().first_body_ms.is_some());
        assert_eq!(next.snapshot().body_bytes, 0);
        assert!(next.snapshot().first_body_ms.is_none());
        let id = first.id();
        drop(first);
        assert!(http_capture(id, "same-hash").is_none());
    }

    #[test]
    fn blocked_tail_is_visible_even_if_the_head_has_data() {
        let head = ActiveRange::new(1, "test-hash", 3, 0, 65_535);
        let tail = ActiveRange::new(2, "test-hash", 3, 1_000_000, 1_065_535);
        head.data(64 * 1024);
        RANGES.lock().unwrap().get_mut(&2).unwrap().waiting_since =
            Some(Instant::now() - Duration::from_secs(13));
        let flags = sample("test-hash", Some(3)).flags(12_000);
        assert_eq!(flags, 3);
        assert!(stream_ranking::startup::stalled_range_allows_handoff(flags, 0));
        assert!(!stream_ranking::startup::stalled_range_allows_handoff(flags, 1));
        let blocked = sample("test-hash", Some(3)).requested_range.unwrap();
        assert_eq!((blocked.stream_id, blocked.range_start, blocked.sent_bytes), (2, 1_000_000, 0));
        assert_eq!(sample("test-hash", Some(4)).flags(12_000), 0);
        tail.data(64 * 1024);
        let flags = sample("test-hash", Some(3)).flags(12_000);
        assert_eq!(flags, 1);
        assert!(!stream_ranking::startup::stalled_range_allows_handoff(flags, 0));
        drop((head, tail));
        assert_eq!(sample("test-hash", Some(3)).flags(12_000), 0);
    }

    #[test]
    fn opening_a_range_is_distinct_from_waiting_for_the_first_bytes() {
        let range = ActiveRange::new(3, "opening-test", 2, 42, 100000);
        assert!(!sample("opening-test", Some(2)).reading);
        range.begin_reading();
        let opened = sample("opening-test", Some(2));
        assert!(opened.reading);
        assert!(opened.last_data_age_ms.is_none());
        assert!(opened.first_video_data.is_none());
        assert_eq!(opened.requested_range.unwrap().phase, "http_body");
        assert!(!sample("opening-test", Some(1)).reading);
        range.data(1);
        let partial = sample("opening-test", Some(2));
        assert!(partial.last_data_age_ms.is_none());
        assert!(partial.first_video_data.is_some());
        range.data(64 * 1024);
        let active = sample("opening-test", Some(2));
        assert!(active.last_data_age_ms.is_some());
        assert_eq!(active.first_video_data, partial.first_video_data);
        assert!(active.last_video_data >= active.first_video_data);
        assert_eq!(active.requested_range.unwrap().sent_bytes, 65_537);
        drop(range);
        assert!(!sample("opening-test", Some(2)).reading);
    }
}
