use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use core_env::DesktopEnv;
use futures::future::join_all;
use stream_server::source_preview::{self, Candidate};
use stremio_core::{
    models::{
        common::{Loadable, ResourceLoadable},
        meta_details::{MetaDetails, Selected as DetailsSelection},
        player::{Player, Selected},
    },
    runtime::Env,
    types::{
        addon::{AggrRequest, Descriptor, ResourcePath, ResourceResponse},
        resource::{Stream, StreamSource, Video},
    },
};
use tokio::{sync::watch, task::JoinHandle};

use crate::playback::PlaybackSelections;

const ADDON_TIMEOUT: Duration = Duration::from_secs(15);
const MIN_CURRENT_BUFFER_SECONDS: f64 = 12.0;
const PROBE_LIMIT: usize = 3;

#[derive(Clone)]
pub(crate) struct Request {
    previous: Selected,
    details: MetaDetails,
    addons: Vec<Descriptor>,
    stream_path: ResourcePath,
    version: String,
    quality: String,
    provider: String,
    replacing: bool,
    retrying: bool,
    skipped_releases: Vec<Stream>,
}

impl Request {
    pub(crate) fn new(player: &Player, addons: Vec<Descriptor>) -> Option<Self> {
        Self::for_video(player, addons, player.next_video.as_ref()?)
    }

    fn for_video(player: &Player, addons: Vec<Descriptor>, next: &Video) -> Option<Self> {
        let previous = player.selected.clone()?;
        let meta = player.meta_item.clone()?;
        next.series_info.as_ref()?;
        if next
            .released
            .is_some_and(|released| released > chrono::Utc::now())
        {
            return None;
        }
        let stream_path = ResourcePath::without_extra("stream", "series", &next.id);
        let details = MetaDetails {
            selected: Some(DetailsSelection {
                meta_path: meta.request.path.clone(),
                stream_path: Some(stream_path.clone()),
                guess_stream: false,
            }),
            meta_items: vec![meta],
            ..Default::default()
        };
        let (_, quality, version) = PlaybackSelections::global()
            .filter(|choices| choices.source_identity_for(&previous).is_some())
            .and_then(|choices| choices.history_context(&previous))
            .unwrap_or_else(|| {
                (
                    String::new(),
                    stream_ranking::polish_versions::AUTO.to_owned(),
                    String::new(),
                )
            });
        Some(Self {
            previous,
            details,
            addons,
            stream_path,
            version,
            quality,
            provider: "All".to_owned(),
            replacing: false,
            retrying: false,
            skipped_releases: Vec::new(),
        })
    }

    pub(crate) fn replacement(
        player: &Player,
        addons: Vec<Descriptor>,
        policy: Option<(String, String, String)>,
        skipped_releases: Vec<Stream>,
    ) -> Option<Self> {
        let previous = player.selected.clone()?;
        let meta_path = previous.meta_request.as_ref()?.path.clone();
        let stream_path = previous.stream_request.as_ref()?.path.clone();
        let details = MetaDetails {
            selected: Some(DetailsSelection {
                meta_path,
                stream_path: Some(stream_path.clone()),
                guess_stream: false,
            }),
            meta_items: player.meta_item.clone().into_iter().collect(),
            ..Default::default()
        };
        let (version, quality, provider) = policy.unwrap_or_else(|| (
            String::new(), stream_ranking::polish_versions::AUTO.to_owned(), "All".to_owned(),
        ));
        Some(Self { previous, details, addons, stream_path, version, quality, provider, replacing: true, retrying: false, skipped_releases })
    }

    pub(crate) fn for_startup_retry(mut self) -> Self {
        self.retrying = true;
        self
    }

    pub(crate) fn video_id(&self) -> &str {
        &self.stream_path.id
    }

    pub(crate) async fn prepare(self) -> Option<Prepared> {
        self.prepare_inner(None, false, |_| {}).await
    }

    pub(crate) async fn prepare_with_prefetch(
        mut self,
        cached: Option<Prepared>,
        healthy_playback: Option<&(dyn Fn() -> bool + Sync)>,
        publish_selection: impl FnOnce(&Prepared),
    ) -> Option<Prepared> {
        if let Some(prepared) = cached
            && prepared.selected.stream_request.as_ref().is_some_and(|request| request.path == self.stream_path)
            && self.addons == prepared.addons
        {
            self.details.streams = prepared.details.streams;
        }
        self.prepare_inner(healthy_playback, false, publish_selection).await
    }

    async fn prepare_inner(
        mut self,
        healthy_playback: Option<&(dyn Fn() -> bool + Sync)>,
        season_probe: bool,
        publish_selection: impl FnOnce(&Prepared),
    ) -> Option<Prepared> {
        if self.details.streams.is_empty() {
            let requests = AggrRequest::AllOfResource(self.stream_path.clone())
            .plan(&self.addons)
            .into_iter()
            .map(|(_, request)| async move {
                let response = DesktopEnv::addon_transport(&request.base).resource(&request.path);
                let Ok(Ok(ResourceResponse::Streams { streams })) =
                    tokio::time::timeout(ADDON_TIMEOUT, response).await
                else {
                    return None;
                };
                Some(ResourceLoadable {
                    request,
                    content: Some(Loadable::Ready(streams)),
                })
            });
            self.details.streams = join_all(requests).await.into_iter().flatten().collect();
        }
        for resource in &mut self.details.streams {
            if let Some(Loadable::Ready(streams)) = &mut resource.content {
                streams.retain(|stream| {
                    if self.replacing {
                        (self.retrying || !matches_rejected_source(&self.previous.stream, stream))
                            && !self.skipped_releases.iter().any(|skipped| matches_rejected_source(skipped, stream))
                    } else {
                        is_new_episode_source(&self.previous.stream, stream)
                    }
                });
            }
        }

        let choices = PlaybackSelections::default();
        if let Some(current) = PlaybackSelections::global() {
            choices.set_ranking_mode(current.ranking_mode());
        }
        choices.rebuild(&self.details, &self.addons);
        choices.set_picker_request(&self.version, &self.quality);
        let picker = choices.picker(&self.provider);
        if !self.version.is_empty() && picker.version != self.version {
            return None;
        }
        let first = choices.best_stream_for(&self.quality, &self.provider, Some(&self.previous.stream))?;
        choices.remember_play(&first, Instant::now());
        let (selected, _) = choices.resolve(&first)?;
        let mut prepared = Prepared {
            selected,
            details: self.details,
            addons: self.addons,
            id: first.clone(),
            quality: self.quality,
            version: picker.version,
            provider: self.provider,
            retrying: self.retrying,
            verified: false,
        };
        publish_selection(&prepared);
        if let Some(healthy_playback) = healthy_playback
            && matches!(prepared.selected.stream.source, StreamSource::Torrent { .. })
        {
            let mut hashes = HashSet::new();
            let candidates = std::iter::once(first.clone())
                .chain(choices.next_episode_alternatives())
                .filter_map(|id| probe_candidate(&choices, id))
                .filter(|candidate| hashes.insert(candidate.hash.clone()))
                .take(PROBE_LIMIT)
                .collect::<Vec<_>>();
            let server = stream_server::GLOBAL_STATE
                .read()
                .ok()
                .and_then(|state| state.clone());
            if let Some(server) = server
                && !candidates.is_empty()
            {
                let ready = if season_probe {
                    let key = crate::preferred_source::season_probe_key(&prepared.selected);
                    loop {
                        while !healthy_playback() {
                            tokio::time::sleep(Duration::from_secs(1)).await;
                        }
                        tokio::select! {
                            biased;
                            () = wait_until_buffer_drops(healthy_playback) => continue,
                            outcomes = source_preview::batch(&server, candidates.clone()) => {
                                let mut verified = Vec::new();
                                for outcome in outcomes {
                                    let sample = outcome.video_sample;
                                    tracing::info!(
                                        episode = %self.stream_path.id, info_hash = %outcome.hash,
                                        metadata_ms = ?outcome.metadata_ms,
                                        video_bytes = ?sample.map(|sample| sample.bytes),
                                        video_ms = ?sample.map(|sample| sample.elapsed_ms),
                                        episode_rejected = outcome.episode_rejected,
                                        "season source probe"
                                    );
                                    if let Some(sample) = sample
                                        && outcome.payload_ready && !outcome.episode_rejected
                                    {
                                        verified.push((outcome.id, sample.bytes_per_second()));
                                    }
                                }
                                verified.sort_by_key(|(_, rate)| std::cmp::Reverse(*rate));
                                if let Some(key) = key {
                                    let identities = verified.iter().filter_map(|(id, _)| {
                                        let (selected, _) = choices.resolve(id)?;
                                        crate::preferred_source::season_probe_identity(&selected)
                                    }).collect();
                                    crate::preferred_source::remember_season_probes(key, identities);
                                }
                                break verified.into_iter().next().map(|(id, _)| id);
                            },
                        }
                    }
                } else {
                    prefetch_until_ready(&server, &candidates, healthy_playback).await
                };
                if let Some(id) = ready
                    && let Some((selected, _)) = choices.resolve(&id)
                {
                    prepared.selected = selected;
                    prepared.id = id;
                    prepared.verified = true;
                }
            }
        }
        tracing::info!(video_id = %self.stream_path.id, verified = prepared.verified, "next_episode_prepared");
        Some(prepared)
    }
}

pub(crate) struct SeasonPreparation {
    key: (String, u32, String, String),
    from_episode: String,
    results: Arc<Mutex<HashMap<String, (Instant, Prepared)>>>,
    task: JoinHandle<()>,
}

impl SeasonPreparation {
    pub(crate) fn start_if_needed(
        slot: &mut Option<Self>,
        player: &Player,
        video_id: &str,
        addons: &[Descriptor],
        runtime: &tokio::runtime::Handle,
        healthy_playback: impl Fn() -> bool + Send + Sync + 'static,
    ) {
        let Some(meta) = player.meta_item.as_ref().and_then(|item| item.content.as_ref()?.ready()) else { return; };
        let Some(current) = meta.videos.iter().find(|video| video.id == video_id)
            .and_then(|video| video.series_info.as_ref()) else { return; };
        let now = chrono::Utc::now();
        let episodes = crate::season_queue::upcoming((current.season, current.episode),
            meta.videos.iter().filter_map(|video| {
                let info = video.series_info.as_ref()?;
                Some((info.season, info.episode, video.released.is_none_or(|date| date <= now), video.id.as_str()))
            }));
        let Some(first) = episodes.first().and_then(|id| meta.videos.iter().find(|video| video.id == *id))
            .and_then(|video| Request::for_video(player, addons.to_vec(), video)) else {
            *slot = None;
            return;
        };
        let key = (meta.preview.id.clone(), current.season, first.quality.clone(), first.version.clone());
        if slot.as_ref().is_some_and(|season| season.key == key && season.from_episode == video_id) { return; }
        let results = slot.as_ref().filter(|season| season.key == key)
            .map(|season| season.results.clone()).unwrap_or_default();
        *slot = None;
        let episodes: Vec<_> = episodes.into_iter().map(str::to_owned).collect();
        let cache = results.clone();
        let task = runtime.spawn(async move {
            for episode in episodes {
                if cache.lock().unwrap_or_else(|error| error.into_inner()).get(&episode)
                    .is_some_and(|(at, result)| result.verified && at.elapsed() < Duration::from_secs(3600)) {
                    continue;
                }
                while !healthy_playback() {
                    tokio::time::sleep(Duration::from_secs(1)).await;
                }
                let mut request = first.clone();
                request.stream_path = ResourcePath::without_extra("stream", "series", &episode);
                if let Some(details) = &mut request.details.selected {
                    details.stream_path = Some(request.stream_path.clone());
                }
                if let Some(prepared) = request.prepare_inner(Some(&healthy_playback), true, |_| {}).await {
                    tracing::info!(%episode, payload_verified = prepared.verified, "season episode source cached");
                    cache.lock().unwrap_or_else(|error| error.into_inner())
                        .insert(episode, (Instant::now(), prepared));
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
        *slot = Some(Self { key, from_episode: video_id.to_owned(), results, task });
    }

    pub(crate) fn get(&self, video_id: &str) -> Option<Prepared> {
        let results = self.results.lock().ok()?;
        let (prepared_at, prepared) = results.get(video_id)?;
        (prepared_at.elapsed() < Duration::from_secs(60 * 60)
            && !crate::preferred_source::release_rejected(&prepared.selected))
            .then(|| prepared.clone())
    }
}

impl Drop for SeasonPreparation {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Clone)]
pub(crate) struct Prepared {
    selected: Selected,
    details: MetaDetails,
    addons: Vec<Descriptor>,
    id: String,
    quality: String,
    version: String,
    provider: String,
    retrying: bool,
    pub(crate) verified: bool,
}

impl Prepared {
    pub(crate) fn selection_id(&self) -> &str { &self.id }

    pub(crate) fn allowed_quality(&self, check: impl FnOnce(&Stream) -> bool) -> bool {
        check(&self.selected.stream)
    }

    pub(crate) fn activate(self) -> Selected {
        if let Some(choices) = PlaybackSelections::global() {
            choices.rebuild(&self.details, &self.addons);
            if self.retrying { choices.reset_startup_attempts(); }
            choices.remember_prepared_episode(&self.id, &self.version, &self.quality, &self.provider);
        }
        self.selected
    }
}

pub(crate) struct Pending {
    from_video_id: String,
    video_id: String,
    result: watch::Receiver<Option<Prepared>>,
    task: JoinHandle<()>,
}

impl Pending {
    pub(crate) fn is_running(&self) -> bool { !self.task.is_finished() }

    pub(crate) fn new(
        from_video_id: String,
        video_id: String,
        result: watch::Receiver<Option<Prepared>>,
        task: JoinHandle<()>,
    ) -> Self {
        Self {
            from_video_id,
            video_id,
            result,
            task,
        }
    }

    pub(crate) fn belongs_to(&self, video_id: &str) -> bool {
        self.from_video_id == video_id
    }

    pub(crate) fn take_ready(self, video_id: &str) -> Option<Prepared> {
        if self.video_id != video_id {
            return None;
        }
        self.result.borrow().clone()
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) fn buffer_allows_probe(time: f64, duration: f64, buffered_until: f64) -> bool {
    duration > time && buffered_until >= (time + MIN_CURRENT_BUFFER_SECONDS).min(duration)
}

async fn wait_until_buffer_drops(healthy_playback: impl Fn() -> bool) {
    while healthy_playback() {
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

async fn prefetch_until_ready(
    server: &stream_server::AppState,
    candidates: &[Candidate],
    healthy_playback: &(dyn Fn() -> bool + Sync),
) -> Option<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(8 * 60);
    tokio::time::timeout_at(deadline, async {
        let mut candidates = candidates.iter().cycle();
        let mut candidate = candidates.next()?;
        loop {
            if !healthy_playback() {
                tracing::info!(episode = ?candidate.expected_episode, "next episode prefetch waiting for current buffer");
                while !healthy_playback() {
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
            tracing::info!(info_hash = %candidate.hash, episode = ?candidate.expected_episode, "next episode prefetch started");
            let outcome = tokio::select! {
                biased;
                () = wait_until_buffer_drops(healthy_playback) => {
                    tracing::info!(info_hash = %candidate.hash, "next episode prefetch suspended as current buffer dropped");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                    continue;
                }
                result = tokio::time::timeout(Duration::from_secs(45),
                    stream_server::prefetch_episode_start(server, candidate)) => result,
            };
            match outcome {
                Ok(Ok(_)) => return Some(candidate.id.clone()),
                Ok(Err(error)) => tracing::info!(info_hash = %candidate.hash, %error, "next episode prefetch failed"),
                Err(_) => tracing::info!(info_hash = %candidate.hash, "next episode prefetch timed out"),
            }
            candidate = candidates.next()?;
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }).await.unwrap_or_else(|_| {
        tracing::info!("next episode prefetch budget exhausted");
        None
    })
}

fn probe_candidate(choices: &PlaybackSelections, id: String) -> Option<Candidate> {
    let (selection, _) = choices.resolve(&id)?;
    let StreamSource::Torrent {
        info_hash,
        file_idx,
        ref announce,
        ..
    } = selection.stream.source
    else {
        return None;
    };
    crate::vpn::register_selection(&selection);
    let hash = hex::encode(info_hash);
    let episode_air_date = choices.episode_date_for(&id);
    let expected_episode = selection.stream_request.as_ref().map(|request| request.path.id.clone());
    let expected_series_names = expected_episode.as_deref()
        .map(|episode| choices.names_for_episode(episode)).unwrap_or_default();
    (core_env::vpn_policy::gate(Some(&hash)) == core_env::vpn_policy::VpnGate::None).then(|| {
        Candidate {
            id,
            hash,
            file_index: file_idx.map(usize::from),
            trackers: announce.clone(),
            expected_episode,
            expected_series_names,
            episode_air_date,
            absolute_episode: None,
        }
    })
}

pub(crate) fn is_new_episode_source(previous: &Stream, next: &Stream) -> bool {
    match (&previous.source, &next.source) {
        (
            StreamSource::Torrent {
                info_hash: old_hash,
                file_idx: old_index,
                ..
            },
            StreamSource::Torrent {
                info_hash: new_hash,
                file_idx: new_index,
                ..
            },
        ) if old_hash == new_hash => {
            matches!((old_index, new_index), (Some(old), Some(new)) if old != new)
        }
        _ => !previous.is_source_match(next),
    }
}

pub(crate) fn matches_rejected_source(rejected: &Stream, candidate: &Stream) -> bool {
    match (&rejected.source, &candidate.source) {
        (StreamSource::Torrent { info_hash: left, .. }, StreamSource::Torrent { info_hash: right, .. }) => left == right,
        _ => rejected.is_source_match(candidate),
    }
}

pub(crate) fn release_affinity(previous: &Stream, next: &Stream) -> u8 {
    if !is_new_episode_source(previous, next) {
        return 0;
    }
    match (&previous.source, &next.source) {
        (
            StreamSource::Torrent {
                info_hash: old_hash,
                ..
            },
            StreamSource::Torrent {
                info_hash: new_hash,
                ..
            },
        ) if old_hash == new_hash => 2,
        _ if previous.is_binge_match(next)
            && previous
                .behavior_hints
                .binge_group
                .as_deref()
                .is_some_and(|group| !group.trim().is_empty()) =>
        {
            1
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::{Pending, Stream, StreamSource, is_new_episode_source, matches_rejected_source, release_affinity};

    #[tokio::test]
    async fn dropping_a_skipped_preparation_stops_background_work() {
        let (send, result) = tokio::sync::watch::channel(None);
        let (work_alive, work_closed) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            std::future::pending::<()>().await;
            drop((send, work_alive));
        });
        let preparation = Pending::new("episode-1".into(), "episode-2".into(), result, task);
        drop(preparation);
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), work_closed)
                .await
                .expect("skipping should stop the task")
                .is_err()
        );
    }

    fn torrent(hash_byte: u8, index: Option<u16>, group: &str) -> Stream {
        Stream {
            source: StreamSource::Torrent {
                info_hash: [hash_byte; 20],
                file_idx: index,
                announce: Vec::new(),
                file_must_include: Vec::new(),
            },
            behavior_hints: stremio_core::types::resource::StreamBehaviorHints {
                binge_group: Some(group.to_owned()),
                ..Default::default()
            },
            name: None,
            description: None,
            thumbnail: None,
            subtitles: Vec::new(),
        }
    }

    #[test]
    fn season_pack_requires_a_different_explicit_file() {
        let current = torrent(1, Some(4), "release");

        assert_eq!(
            release_affinity(&current, &torrent(1, Some(5), "release")),
            2
        );
        assert!(!is_new_episode_source(
            &current,
            &torrent(1, Some(4), "release")
        ));
        assert!(!is_new_episode_source(
            &current,
            &torrent(1, None, "release")
        ));
        assert_eq!(
            release_affinity(&current, &torrent(1, Some(4), "release")),
            0
        );
    }

    #[test]
    fn replacing_a_rejected_episode_source_skips_aliases_of_the_same_pack() {
        let rejected = torrent(1, Some(4), "release");
        assert!(matches_rejected_source(&rejected, &torrent(1, None, "another addon")));
        assert!(matches_rejected_source(&rejected, &torrent(1, Some(5), "release")));
        assert!(!matches_rejected_source(&rejected, &torrent(2, Some(4), "release")));
    }

    #[test]
    fn matching_release_group_is_a_weaker_signal_than_the_pack() {
        let current = torrent(1, Some(4), "release");

        assert_eq!(
            release_affinity(&current, &torrent(2, Some(0), "release")),
            1
        );
        assert_eq!(release_affinity(&current, &torrent(2, Some(0), "other")), 0);
        assert_eq!(
            release_affinity(&torrent(1, Some(4), ""), &torrent(2, Some(0), "")),
            0
        );
    }
}
