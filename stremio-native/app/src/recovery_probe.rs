use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use playback_mpv::{
    ThumbnailConfig, ThumbnailEvent, ThumbnailQuality, ThumbnailRequest, ThumbnailRuntime,
    ThumbnailSource,
};
use stream_ranking::playback_policy::recovery_frame_matches;

pub(crate) fn confirm(url: String, position: f64) -> bool {
    let (sender, receiver) = mpsc::channel();
    let deadline = Instant::now() + Duration::from_secs(9);
    let config = ThumbnailConfig {
        internal_stream_probe: true,
        load_timeout: Duration::from_secs(5),
        seek_timeout: Duration::from_secs(3),
        max_source_attempts: 1,
        max_request_attempts: 1,
        ..ThumbnailConfig::default()
    };
    let Ok(runtime) = ThumbnailRuntime::start(config, move |event| {
        let _ = sender.send(event);
    }) else {
        return false;
    };
    let controller = runtime.controller();
    if controller
        .load_source(ThumbnailSource {
            generation: 1,
            url,
            initial_position: position,
        })
        .is_err()
    {
        return false;
    }
    while let Ok(event) = receiver.recv_timeout(deadline.saturating_duration_since(Instant::now()))
    {
        match event {
            ThumbnailEvent::SourceReady { .. } => {
                if controller
                    .request(ThumbnailRequest {
                        generation: 1,
                        request_id: 1,
                        seconds: position,
                    })
                    .is_err()
                {
                    return false;
                }
            }
            ThumbnailEvent::Frame(frame) if frame.quality == ThumbnailQuality::Exact => {
                return recovery_frame_matches(position, frame.decoded_seconds);
            }
            ThumbnailEvent::SourceUnavailable { .. }
            | ThumbnailEvent::RequestFailed { .. }
            | ThumbnailEvent::Shutdown => return false,
            _ => {}
        }
    }
    false
}
