use serde::Serialize;
use stream_ranking::startup::{BUFFER_PROGRESS_MS, FAST_FILE_PROGRESS_BPS, PAYLOAD_PROGRESS_BYTES};

#[derive(Clone, Debug, Serialize)]
pub struct SourceProgressSample {
    pub selected_downloaded_bytes: Option<u64>,
    pub selected_file_index: Option<usize>,
    pub torrent_downloaded_bytes: u64,
    pub initialization_checked_bytes: Option<u64>,
    pub selected_length_bytes: Option<u64>,
    pub metadata_ready: bool,
    pub complete: bool,
    pub connected_peers: u64,
    pub download_bps: f64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ProgressState {
    Unknown,
    Waiting,
    Progressing,
    Buffered,
    Complete,
    Stalled,
}

impl ProgressState {
    pub fn has_useful_data(self) -> bool {
        matches!(self, Self::Progressing | Self::Buffered | Self::Complete)
    }
}

pub struct SourceProgress {
    baseline_bytes: Option<u64>,
    metadata_ready: bool,
    first_sample_ms: Option<u64>,
    last_progress_ms: Option<u64>,
    payload_baseline: Option<(usize, u64)>,
    last_payload_progress_ms: Option<u64>,
    last_buffer_progress_ms: Option<u64>,
    last_fast_transfer_ms: Option<u64>,
    buffered_ms: u64,
    engine_missing_since_ms: Option<u64>,
    engine_missing_ms: u64,
    stalled_ms: u64,
}

#[cfg(test)]
impl Default for SourceProgress {
    fn default() -> Self {
        Self::new(13_000, 12_000)
    }
}

impl SourceProgress {
    pub fn new(engine_missing_ms: u64, stalled_ms: u64) -> Self {
        Self {
            baseline_bytes: None,
            metadata_ready: false,
            first_sample_ms: None,
            last_progress_ms: None,
            payload_baseline: None,
            last_payload_progress_ms: None,
            last_buffer_progress_ms: None,
            last_fast_transfer_ms: None,
            buffered_ms: 0,
            engine_missing_since_ms: None,
            engine_missing_ms,
            stalled_ms,
        }
    }

    pub fn engine_start_timed_out(&mut self, active_ms: u64, engine_missing: bool) -> bool {
        if !engine_missing {
            self.engine_missing_since_ms = None;
            return false;
        }
        let since = *self.engine_missing_since_ms.get_or_insert(active_ms);
        active_ms.saturating_sub(since) >= self.engine_missing_ms
    }

    pub fn observe(
        &mut self,
        active_ms: u64,
        sample: Option<&SourceProgressSample>,
        buffered_ms: u64,
    ) -> ProgressState {
        if let Some((file, bytes)) = sample
            .filter(|sample| sample.initialization_checked_bytes.is_none())
            .and_then(|sample| Some((sample.selected_file_index?, sample.selected_downloaded_bytes?)))
        {
            match self.payload_baseline {
                Some((previous_file, _)) if previous_file != file => {
                    self.payload_baseline = Some((file, bytes));
                    self.last_payload_progress_ms = None;
                }
                Some((_, baseline)) if bytes.saturating_sub(baseline) >= PAYLOAD_PROGRESS_BYTES => {
                    self.payload_baseline = Some((file, bytes));
                    self.last_payload_progress_ms = Some(active_ms);
                }
                Some((_, baseline)) if bytes >= baseline => {}
                _ => self.payload_baseline = Some((file, bytes)),
            }
        }
        let buffer_progress = buffered_ms >= self.buffered_ms.saturating_add(BUFFER_PROGRESS_MS);
        if buffer_progress {
            self.last_payload_progress_ms = Some(active_ms);
            self.last_buffer_progress_ms = Some(active_ms);
        }
        if buffered_ms >= 2_000 {
            self.last_progress_ms = Some(active_ms);
            self.buffered_ms = buffered_ms;
            return ProgressState::Buffered;
        }
        let Some(sample) = sample else {
            self.buffered_ms = buffered_ms;
            return if self
                .last_progress_ms
                .is_some_and(|last| active_ms.saturating_sub(last) < self.stalled_ms)
            {
                ProgressState::Progressing
            } else {
                ProgressState::Unknown
            };
        };
        if sample.initialization_checked_bytes.is_some() {
            self.buffered_ms = buffered_ms;
            return ProgressState::Waiting;
        }
        if sample.complete {
            self.last_progress_ms = Some(active_ms);
            self.buffered_ms = buffered_ms;
            return ProgressState::Complete;
        }
        // Once metadata exists, bytes of unrelated files in a pack do not
        // demonstrate progress of the movie being opened.
        let bytes = sample.selected_downloaded_bytes.or_else(|| {
            (!sample.metadata_ready).then_some(sample.torrent_downloaded_bytes)
        });
        let started = *self.first_sample_ms.get_or_insert(active_ms);
        let byte_progress = bytes.is_some_and(|bytes| {
            let baseline = self.baseline_bytes.get_or_insert(bytes);
            if bytes < *baseline {
                *baseline = bytes;
            }
            bytes.saturating_sub(*baseline) >= PAYLOAD_PROGRESS_BYTES
        });
        let metadata_progress = sample.metadata_ready && !self.metadata_ready;
        if byte_progress || metadata_progress || buffer_progress {
            self.last_progress_ms = Some(active_ms);
            self.baseline_bytes = bytes;
        }
        self.metadata_ready = sample.metadata_ready;
        self.buffered_ms = buffered_ms;
        let last = self.last_progress_ms.unwrap_or(started);
        if active_ms.saturating_sub(last) >= self.stalled_ms {
            return ProgressState::Stalled;
        }
        if self.last_progress_ms.is_some() {
            ProgressState::Progressing
        } else {
            ProgressState::Waiting
        }
    }

    pub fn has_recent_payload_progress(&self, active_ms: u64) -> bool {
        self.last_payload_progress_ms
            .is_some_and(|last| active_ms.saturating_sub(last) < self.stalled_ms)
    }

    /// A torrent that recently moved fast and whose selected file still grows.
    /// Swarm rates swing from sample to sample; one slower second must not
    /// take the with-progress limit away from a source that is ramping up.
    pub fn has_recent_fast_file_progress(&mut self, active_ms: u64, download_bps: Option<f64>) -> bool {
        if download_bps.is_some_and(|bps| bps >= FAST_FILE_PROGRESS_BPS) {
            self.last_fast_transfer_ms = Some(active_ms);
        }
        self.last_fast_transfer_ms
            .is_some_and(|last| active_ms.saturating_sub(last) < self.stalled_ms)
            && self.has_recent_payload_progress(active_ms)
    }

    pub fn has_recent_buffer_progress(&self, active_ms: u64) -> bool {
        self.last_buffer_progress_ms
            .is_some_and(|last| active_ms.saturating_sub(last) < self.stalled_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_engine_requires_continuous_active_wait() {
        let mut progress = SourceProgress::default();
        assert!(!progress.engine_start_timed_out(1_000, true));
        assert!(!progress.engine_start_timed_out(13_999, true));
        assert!(!progress.engine_start_timed_out(14_000, false));
        assert!(!progress.engine_start_timed_out(15_000, true));
        assert!(progress.engine_start_timed_out(28_000, true));
    }

    fn sample() -> SourceProgressSample {
        SourceProgressSample {
            initialization_checked_bytes: None,
            selected_file_index: Some(0),
            selected_downloaded_bytes: Some(0),
            torrent_downloaded_bytes: 0,
            selected_length_bytes: Some(1024 * 1024),
            metadata_ready: false,
            complete: false,
            connected_peers: 500,
            download_bps: 1_000_000.0,
        }
    }

    #[test]
    fn disk_scan_does_not_report_download_progress_or_age_the_stall_clock() {
        let mut progress = SourceProgress::default();
        let scanning = SourceProgressSample {
            initialization_checked_bytes: Some(3_000_000_000),
            selected_downloaded_bytes: Some(0),
            metadata_ready: true,
            ..sample()
        };
        assert_eq!(progress.observe(0, Some(&scanning), 0), ProgressState::Waiting);
        assert_eq!(progress.observe(30_000, Some(&scanning), 0), ProgressState::Waiting);
        let live = SourceProgressSample { initialization_checked_bytes: None, ..scanning };
        assert_eq!(progress.observe(31_000, Some(&live), 0), ProgressState::Progressing);
    }

    #[test]
    fn peers_and_speed_cannot_hide_unchanged_bytes() {
        let mut progress = SourceProgress::default();
        assert_eq!(
            progress.observe(0, Some(&sample()), 0),
            ProgressState::Waiting
        );
        assert_eq!(
            progress.observe(12_000, Some(&sample()), 0),
            ProgressState::Stalled
        );
    }

    #[test]
    fn only_recent_file_bytes_or_growing_buffer_extend_the_wait() {
        let mut progress = SourceProgress::default();
        let mut torrent = SourceProgressSample { metadata_ready: true, ..sample() };
        progress.observe(20_000, Some(&torrent), 0);
        assert!(!progress.has_recent_payload_progress(20_000));

        torrent.selected_downloaded_bytes = Some(70_000);
        progress.observe(24_000, Some(&torrent), 0);
        assert!(progress.has_recent_payload_progress(25_000));
        assert!(!progress.has_recent_payload_progress(36_000));

        progress.observe(37_000, None, 550);
        progress.observe(39_000, None, 550);
        assert!(progress.has_recent_payload_progress(39_000));
        assert!(!progress.has_recent_payload_progress(49_000));
    }

    #[test]
    fn one_slower_sample_keeps_a_ramping_source_on_the_progress_limit() {
        // Fight Club, 2027-01-01: 29.6 MB in 10 s, then one sample at 189 KB/s.
        let mut progress = SourceProgress::new(13_000, 18_000);
        let mut torrent = SourceProgressSample { metadata_ready: true, ..sample() };
        progress.observe(24_000, Some(&torrent), 0);
        torrent.selected_downloaded_bytes = Some(29_601_792);
        progress.observe(35_000, Some(&torrent), 0);
        assert!(progress.has_recent_fast_file_progress(36_000, Some(344.0 * 1024.0)));
        assert!(progress.has_recent_fast_file_progress(37_000, Some(189.0 * 1024.0)));
        // A source that never moved fast does not qualify.
        let mut slow = SourceProgress::new(13_000, 18_000);
        slow.observe(24_000, Some(&SourceProgressSample { metadata_ready: true, ..sample() }), 0);
        slow.observe(35_000, Some(&torrent), 0);
        assert!(!slow.has_recent_fast_file_progress(37_000, Some(189.0 * 1024.0)));
        // Nor does one whose file stopped growing.
        assert!(!progress.has_recent_fast_file_progress(60_000, Some(300.0 * 1024.0)));
    }

    #[test]
    fn unknown_stats_and_complete_cache_are_distinct() {
        let mut progress = SourceProgress::default();
        assert_eq!(progress.observe(60_000, None, 0), ProgressState::Unknown);
        let cached = SourceProgressSample {
            complete: true,
            connected_peers: 0,
            download_bps: 0.0,
            ..sample()
        };
        assert_eq!(
            progress.observe(60_000, Some(&cached), 0),
            ProgressState::Complete
        );
    }

    #[test]
    fn selected_file_bytes_own_progress_even_when_other_pack_files_download() {
        let mut progress = SourceProgress::default();
        progress.observe(0, Some(&sample()), 0);
        let other_files = SourceProgressSample {
            torrent_downloaded_bytes: 1_000_000,
            ..sample()
        };
        assert_eq!(
            progress.observe(12_000, Some(&other_files), 0),
            ProgressState::Stalled
        );
        let selected_file = SourceProgressSample {
            selected_downloaded_bytes: Some(70_000),
            ..other_files
        };
        assert_eq!(
            progress.observe(12_001, Some(&selected_file), 0),
            ProgressState::Progressing
        );
    }

    #[test]
    fn tiny_trickle_does_not_refresh_the_timer() {
        let mut progress = SourceProgress::default();
        progress.observe(0, Some(&sample()), 0);
        let trickle = SourceProgressSample {
            selected_downloaded_bytes: Some(100),
            ..sample()
        };
        assert_eq!(
            progress.observe(12_000, Some(&trickle), 0),
            ProgressState::Stalled
        );
    }

    #[test]
    fn unknown_selected_file_does_not_borrow_progress_from_the_pack() {
        let mut progress = SourceProgress::default();
        let mut pack = SourceProgressSample {
            selected_downloaded_bytes: None,
            metadata_ready: true,
            ..sample()
        };
        progress.observe(0, Some(&pack), 0);
        pack.torrent_downloaded_bytes = 10_000_000;
        assert_eq!(progress.observe(12_000, Some(&pack), 0), ProgressState::Stalled);
    }

    #[test]
    fn metadata_and_playable_buffer_are_useful_progress() {
        let mut progress = SourceProgress::default();
        progress.observe(0, Some(&sample()), 0);
        let metadata = SourceProgressSample {
            metadata_ready: true,
            ..sample()
        };
        assert_eq!(
            progress.observe(11_000, Some(&metadata), 0),
            ProgressState::Progressing
        );
        assert_eq!(
            progress.observe(23_000, Some(&metadata), 0),
            ProgressState::Stalled
        );
        assert_eq!(
            progress.observe(23_000, None, 2_000),
            ProgressState::Buffered
        );
    }
}
