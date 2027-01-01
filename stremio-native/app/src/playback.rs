use std::{
    collections::{HashMap, HashSet},
    sync::{
        OnceLock, RwLock,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
    },
};

use stremio_core::{
    models::{common::{Loadable, ResourceLoadable}, meta_details::MetaDetails, player::Selected},
    types::{
        addon::{Descriptor, ResourcePath, ResourceRequest},
        profile::Settings,
        resource::{MetaItemPreview, Stream},
    },
};

use crate::app_model::AppModel;
use stream_ranking::{DebridAvailability, SourcePreference};
use stream_ranking::torrent_selection::{self, EpisodeMatch, EpisodeTarget, Observation, TorrentHealthChecker, Transfer};

/// Everything the hover trailer popup needs about one catalog item.
#[derive(Clone, Debug)]
pub struct TrailerPreview {
    pub meta_id: String,
    pub title: String,
    pub year: String,
    pub runtime: String,
    pub rating: String,
    pub description: String,
    pub genres: Vec<String>,
    pub poster: Option<url::Url>,
    pub in_library: bool,
    /// `None` when the item exposes no playable trailer.
    pub stream_url: Option<String>,
    /// Retained so "Add to Library" does not need a second metadata lookup.
    pub preview: Option<MetaItemPreview>,
}

/// Genre chips shown in the popup, capped to keep the card one line tall.
const TRAILER_PREVIEW_GENRE_LIMIT: usize = 3;
pub(crate) const QUALITY_RANGE_LABEL: &str = "Zakres jakości";

/// Presentation data for a stream whose full core selection remains in Rust.
#[derive(Clone, Debug)]
pub struct StreamSelectionView {
    pub id: String,
    pub episode_id: Option<String>,
    pub name: String,
    pub description: String,
    pub provider: String,
    pub thumbnail: Option<String>,
    pub progress: f32,
    pub score: i32,
    pub score_reasons: Vec<String>,
    pub filtered: bool,
    pub autoplay_exclusion: Option<&'static str>,
    pub versions: Vec<stream_ranking::polish_versions::Version>,
    pub torrent: bool,
    http: bool,
    size_bytes: Option<u64>,
    debrid: Option<DebridAvailability>,
    torrent_key: Option<String>,
    torrent_swarm_key: Option<String>,
    pub quality_tab: String,
}

impl StreamSelectionView {
    fn preference_priority(&self, preference: SourcePreference) -> u64 {
        preference.priority(self.http, self.torrent, self.debrid == Some(DebridAvailability::Cached), self.size_bytes)
    }
}

#[derive(Clone)]
struct RegisteredSelection {
    selected: Selected,
    stream_name: String,
    episode_air_date: Option<u32>,
}

pub(crate) fn episode_air_date(
    meta: &stremio_core::types::resource::MetaItem,
    id: &str,
) -> Option<u32> {
    use chrono::Datelike;
    let date = meta.videos.iter().find(|video| video.id == id)?.released?.date_naive();
    let unique = !meta.videos.iter().any(|video| {
        video.id != id && video.released.is_some_and(|other| other.date_naive() == date)
    });
    unique.then_some(u32::try_from(date.year()).ok()? * 10_000 + date.month() * 100 + date.day())
}

fn stream_selection_id(request: &str, stream_index: usize, stream: &Stream) -> String {
    let stream = serde_json::to_vec(stream).expect("stream data can be serialized");
    format!("stream:{request}:{stream_index}:{}", blake3::hash(&stream).to_hex())
}

fn torrent_variant_key(stream: &Stream, content: &str, parsed: &stream_ranking::ParsedStream,
    versions: &[stream_ranking::polish_versions::Version]) -> Option<String> {
    let stremio_core::types::resource::StreamSource::Torrent {
        info_hash, file_idx: Some(index), announce, file_must_include,
    } = &stream.source else { return None; };
    let mut trackers = announce.iter().collect::<Vec<_>>();
    trackers.sort_unstable();
    trackers.dedup();
    let mut filters = file_must_include.iter().collect::<Vec<_>>();
    filters.sort_unstable();
    filters.dedup();
    let hints = &stream.behavior_hints;
    let version_labels = versions.iter().map(|version| version.label()).collect::<Vec<_>>();
    let variant = serde_json::json!([
        content, hex::encode(info_hash), index, trackers, filters, hints.filename,
        hints.video_hash, hints.country_whitelist, stream.subtitles,
        version_labels, parsed.languages, parsed.audio
    ]);
    Some(blake3::hash(variant.to_string().as_bytes()).to_hex().to_string())
}

/// Keeps full core stream selections out of the Slint presentation model.
#[derive(Default)]
pub struct PlaybackSelections {
    entries: RwLock<HashMap<String, RegisteredSelection>>,
    trailer_id: RwLock<Option<String>>,
    ranking_mode: AtomicU8,
    show_filtered: AtomicBool,
    source_generation: AtomicU64,
    source_key: RwLock<(String, String, Option<String>)>,
    series_names: RwLock<(String, Vec<String>)>,
    debrid_availability: RwLock<HashMap<String, stream_ranking::DebridAvailability>>,
    last_views: RwLock<Vec<StreamSelectionView>>,
    current_id: RwLock<String>,
    picker_request: RwLock<(Option<stream_ranking::polish_versions::Version>, Option<String>)>,
    cartoon: AtomicBool,
    picker_provider: RwLock<String>,
    attempted: RwLock<HashSet<String>>,
    early_cuts: RwLock<stream_ranking::startup::EarlyCuts>,
    addon_configuration: RwLock<String>,
    clicked_at: RwLock<Option<std::time::Instant>>,
    source_preference: RwLock<SourcePreference>,
    torrent_health: RwLock<TorrentHealthChecker>,
    preview_results: RwLock<HashMap<String, stream_server::source_preview::Outcome>>,
    automatic_reason: RwLock<Option<(String, &'static str)>>,
    test_stream_snapshot: OnceLock<StreamSnapshot>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StreamSnapshot {
    title: String,
    episode: Option<String>,
    series_names: Vec<String>,
    resources: Vec<(ResourceRequest, Vec<Stream>)>,
}

impl StreamSnapshot {
    fn ready_resources(&self) -> impl Iterator<Item = ResourceLoadable<Vec<Stream>>> + '_ {
        self.resources.iter().map(|(request, streams)| ResourceLoadable {
            request: request.clone(),
            content: Some(Loadable::Ready(streams.clone())),
        })
    }
}

static GLOBAL_SELECTIONS: OnceLock<std::sync::Arc<PlaybackSelections>> = OnceLock::new();

impl PlaybackSelections {
    pub fn share_global(self: &std::sync::Arc<Self>) {
        let _ = GLOBAL_SELECTIONS.set(self.clone());
    }

    pub fn global() -> Option<&'static std::sync::Arc<Self>> {
        GLOBAL_SELECTIONS.get()
    }

    pub fn clear(&self) {
        *self.series_names.write().unwrap_or_else(|e| e.into_inner()) = Default::default();
        self.entries
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        *self
            .trailer_id
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.debrid_availability
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        self.source_generation.fetch_add(1, Ordering::AcqRel);
        *self.picker_request.write().unwrap_or_else(|e| e.into_inner()) = (None, None);
        self.clear_attempts();
        *self.clicked_at.write().unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Atomically replaces visible stream selections and returns their UI views.
    pub fn rebuild(
        &self,
        details: &MetaDetails,
        addons: &[Descriptor],
    ) -> Vec<StreamSelectionView> {
        let mut configuration = addons.iter().map(|addon| addon.transport_url.as_str()).collect::<Vec<_>>();
        configuration.sort_unstable();
        *self.addon_configuration.write().unwrap_or_else(|e| e.into_inner()) = blake3::hash(configuration.join("\n").as_bytes()).to_hex().to_string();
        let meta_request = details
            .selected
            .as_ref()
            .and_then(|selected| {
                details
                    .meta_items
                    .iter()
                    .find(|resource| resource.request.path.eq_no_extra(&selected.meta_path))
            })
            .map(|resource| resource.request.clone());
        let movie_title = details.meta_items.iter().find_map(|resource| {
            let request = meta_request.as_ref()?;
            if resource.request.path.eq_no_extra(&request.path)
                && let Some(Loadable::Ready(meta)) = resource.content.as_ref()
            {
                return Some(meta.preview.name.as_str());
            }
            None
        });
        let source_key = details.selected
            .as_ref()
            .map(|selected| (selected.meta_path.r#type.clone(), selected.meta_path.id.clone(),
                selected.stream_path.as_ref().map(|path| path.id.clone())))
            .unwrap_or_default();
        let mut series_names = Vec::new();
        if source_key.0 == "series" {
            for resource in &details.meta_items {
                if resource.request.path.id != source_key.1 {
                    continue;
                }
                let Some(Loadable::Ready(meta)) = resource.content.as_ref() else { continue; };
                let names = std::iter::once(meta.preview.name.as_str()).chain(
                    ["originalTitle", "originalName"].into_iter()
                        .filter_map(|key| meta.preview.behavior_hints.other.get(key))
                        .filter_map(serde_json::Value::as_str)
                );
                for name in names.map(str::trim).filter(|name| !name.is_empty()) {
                    if !series_names.iter().any(|old: &String| old.eq_ignore_ascii_case(name)) {
                        series_names.push(name.to_owned());
                    }
                }
            }
        }
        let snapshot = self.test_stream_snapshot(details, &source_key, &series_names);
        let frozen_resources;
        let stream_resources = match snapshot {
            None => details.streams.as_slice(),
            Some(None) => &[],
            Some(Some(snapshot)) => {
                series_names.clone_from(&snapshot.series_names);
                frozen_resources = snapshot.ready_resources().collect::<Vec<_>>();
                frozen_resources.as_slice()
            }
        };
        *self.series_names.write().unwrap_or_else(|e| e.into_inner()) =
            (source_key.1.clone(), series_names.clone());
        let (source_changed, same_title) = {
            let mut current = self
                .source_key
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if *current == source_key {
                (false, true)
            } else {
                let same_title = current.0 == source_key.0 && current.1 == source_key.1;
                *current = source_key;
                (true, same_title)
            }
        };
        if source_changed {
            self.clear_attempts();
            *self.clicked_at.write().unwrap_or_else(|e| e.into_inner()) = None;
            {
                let mut request = self.picker_request.write().unwrap_or_else(|e| e.into_inner());
                request.0 = None;
                if !same_title || request.1.as_deref().and_then(stream_ranking::QualityRange::parse).is_none() {
                    request.1 = None;
                }
            }
            self.source_generation.fetch_add(1, Ordering::AcqRel);
            self.debrid_availability
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .clear();
        }

        let mut next_entries = HashMap::new();
        let cartoon = details.meta_items.iter().any(|resource| {
            matches!(&resource.content, Some(Loadable::Ready(meta)) if meta.preview.links.iter().any(|link|
                (link.category.eq_ignore_ascii_case("genre") || link.category.eq_ignore_ascii_case("genres"))
                && matches!(link.name.to_ascii_lowercase().as_str(), "animation" | "animacja" | "kids" | "children")))
        });
        self.cartoon.store(cartoon, Ordering::Release);
        let mut views = Vec::new();
        let mut rank_inputs = Vec::new();
        let provider_names: HashMap<&str, &str> = addons
            .iter()
            .map(|addon| (addon.transport_url.as_str(), addon.manifest.name.as_str()))
            .collect();

        let trailer_id = details
            .meta_items
            .iter()
            .find_map(|resource| {
                let Loadable::Ready(meta) = resource.content.as_ref()? else {
                    return None;
                };
                meta.preview.trailer_streams.first().cloned()
            })
            .map(|stream| {
                let id = format!("trailer:{}", blake3::hash(
                    &serde_json::to_vec(&(&meta_request, &stream)).expect("trailer data can be serialized")
                ).to_hex());
                next_entries.insert(
                    id.clone(),
                    RegisteredSelection {
                        selected: Selected {
                            stream,
                            stream_request: None,
                            meta_request: meta_request.clone(),
                            subtitles_path: None,
                        },
                        stream_name: "Trailer".to_owned(),
                        episode_air_date: None,
                    },
                );
                id
            });

        for resource in stream_resources {
            if resource.request.path.r#type == "series"
                && !details.selected.as_ref()
                    .and_then(|selected| selected.stream_path.as_ref())
                    .is_some_and(|path| path.eq_no_extra(&resource.request.path))
            {
                continue;
            }
            let Some(Loadable::Ready(streams)) = &resource.content else {
                continue;
            };
            let episode_date = (resource.request.path.r#type == "series").then(|| {
                details.meta_items.iter().find_map(|resource_meta| {
                    let Some(Loadable::Ready(meta)) = resource_meta.content.as_ref() else {
                        return None;
                    };
                    episode_air_date(meta, &resource.request.path.id)
                })
            }).flatten();

            let request = blake3::hash(&serde_json::to_vec(&resource.request).expect("stream request can be serialized")).to_hex();
            for (stream_index, stream) in streams.iter().enumerate() {
                // Stable IDs let the event loop skip replacing an unchanged
                // Slint stream model when an unrelated core field updates.
                let id = stream_selection_id(request.as_str(), stream_index, stream);
                let name = stream.name.clone().unwrap_or_else(|| "Stream".to_owned());
                let description = stream.description.clone().unwrap_or_default();
                let size_bytes_early = stream
                    .behavior_hints
                    .video_size
                    .or_else(|| stream_ranking::parse_size_bytes_from_text(&description))
                    .or_else(|| stream_ranking::parse_size_bytes_from_text(&name));
                // Addons also list links to web pages (e.g. a search prompt when nothing
                // was found). The player cannot open them, so only a click may choose one.
                let opens_outside = matches!(
                    stream.source,
                    stremio_core::types::resource::StreamSource::External { .. }
                        | stremio_core::types::resource::StreamSource::PlayerFrame { .. }
                );
                let autoplay_exclusion = stream_ranking::movie_autoplay_exclusion(
                    match &stream.source {
                        stremio_core::types::resource::StreamSource::YouTube { .. } => true,
                        stremio_core::types::resource::StreamSource::Url { url } =>
                            url.host_str().is_some_and(stream_ranking::youtube_host),
                        _ => false,
                    },
                    &name,
                    &description,
                )
                .or_else(|| {
                    if resource.request.path.r#type != "movie" {
                        return None;
                    }
                    let stremio_core::types::resource::StreamSource::Torrent { file_idx, .. } = &stream.source else {
                        return None;
                    };
                    let filename = file_idx.and(stream.behavior_hints.filename.as_deref());
                    stream_ranking::unresolved_movie_collection(&name, &description, movie_title, filename)
                        .then_some("unresolved_movie_collection")
                })
                .or_else(|| {
                    if resource.request.path.r#type != "series" {
                        return None;
                    }
                    let Some(mut target) = EpisodeTarget::from_video_id(&resource.request.path.id) else {
                        return Some("unresolved_episode_file");
                    };
                    target.air_date = episode_date;
                    match &stream.source {
                        stremio_core::types::resource::StreamSource::Torrent { .. } => {
                            let verdict = stream.behavior_hints.filename.as_deref()
                                .map(|filename| target.matches(filename));
                            (matches!(verdict, Some(EpisodeMatch::Mismatch | EpisodeMatch::Extra))
                                || stream.behavior_hints.filename.as_deref().is_some_and(|filename|
                                    torrent_selection::episode_title_conflicts(filename, &series_names)))
                                .then_some("episode_filename_mismatch")
                        }
                        stremio_core::types::resource::StreamSource::Url { url } => {
                            let matches = url.path_segments().and_then(|mut path| path.next_back())
                                .is_some_and(|file| target.matches(
                                    &percent_encoding::percent_decode_str(file).decode_utf8_lossy()
                                ) == EpisodeMatch::Match);
                            (!matches).then_some("unresolved_episode_file")
                        }
                        _ => Some("unresolved_episode_file"),
                    }
                });
                let autoplay_exclusion = if opens_outside { Some("Link do strony zewnętrznej; tylko wybór ręczny") } else { autoplay_exclusion };
                if source_changed && let Some(reason) = autoplay_exclusion {
                    tracing::info!(selection_id = %id, addon_host = resource.request.base.host_str().unwrap_or_default(),
                        reason, "movie_autoplay_source_excluded");
                }
                let subtitles_path = ResourcePath {
                    resource: "subtitles".to_owned(),
                    r#type: resource.request.path.r#type.clone(),
                    id: resource.request.path.id.clone(),
                    extra: Vec::new(),
                };
                let selected = Selected {
                    stream: stream.clone(),
                    stream_request: Some(resource.request.clone()),
                    meta_request: meta_request.clone(),
                    subtitles_path: Some(subtitles_path),
                };

                let seeders = stream
                    .behavior_hints
                    .other
                    .get("seeders")
                    .and_then(serde_json::Value::as_u64)
                    .and_then(|seeders| u32::try_from(seeders).ok())
                    .or_else(|| stream_ranking::parse_seeders_from_text(&description))
                    .or_else(|| stream_ranking::parse_seeders_from_text(&name));
                let size_bytes = size_bytes_early;
                let debrid = self.debrid_availability.read()
                    .unwrap_or_else(|e| e.into_inner()).get(&id).copied();
                let formatted_description = stream_ranking::format_stream_description(
                    &name,
                    &description,
                    size_bytes,
                    seeders,
                );

                if crate::preferred_source::release_rejected(&selected) {
                    continue;
                }
                next_entries.insert(
                    id.clone(),
                    RegisteredSelection {
                        selected,
                        episode_air_date: episode_date,
                        stream_name: if formatted_description.is_empty() {
                            name.clone()
                        } else {
                            formatted_description.clone()
                        },
                    },
                );
                views.push(StreamSelectionView {
                    id: id.clone(),
                    episode_id: (resource.request.path.r#type == "series")
                        .then(|| resource.request.path.id.clone()),
                    name: name.clone(),
                    description: formatted_description.clone(),
                    thumbnail: stream.thumbnail.clone(),
                    progress: stream
                        .behavior_hints
                        .other
                        .get("progress")
                        .and_then(serde_json::Value::as_f64)
                        .map(|progress| (progress / 100.0).clamp(0.0, 1.0) as f32)
                        .unwrap_or_default(),
                    provider: provider_names
                        .get(resource.request.base.as_str())
                        .map(|name| (*name).to_owned())
                        .unwrap_or_else(|| {
                            resource
                                .request
                                .base
                                .host_str()
                                .unwrap_or("Addon")
                                .to_owned()
                        }),
                    score: 0,
                    score_reasons: Vec::new(),
                    filtered: false,
                    autoplay_exclusion,
                    versions: stream_ranking::polish_versions::classify(&name, &description),
                    torrent: matches!(
                        stream.source,
                        stremio_core::types::resource::StreamSource::Torrent { .. }
                    ),
                    http: matches!(&stream.source, stremio_core::types::resource::StreamSource::Url { url }
                        if matches!(url.scheme(), "http" | "https")),
                    size_bytes,
                    debrid,
                    torrent_key: None,
                    torrent_swarm_key: match &stream.source {
                        stremio_core::types::resource::StreamSource::Torrent { info_hash, .. }
                            if debrid != Some(DebridAvailability::Cached) =>
                            Some(format!("swarm:{}", hex::encode(info_hash))),
                        _ => None,
                    },
                    quality_tab: String::new(),
                });
                rank_inputs.push(stream_ranking::RankInput {
                    id,
                    name: name.clone(),
                    description: formatted_description,
                    addon: resource.request.base.to_string(),
                    original_index: rank_inputs.len(),
                    size_bytes,
                    seeders,
                    debrid,
                    http: !opens_outside && !matches!(
                        stream.source,
                        stremio_core::types::resource::StreamSource::Torrent { .. }
                    ),
                });
            }
        }

        let mut ranked = stream_ranking::rank_streams(
            rank_inputs,
            self.ranking_mode(),
            self.show_filtered.load(Ordering::Acquire),
        );
        if crate::config::with_config(|config| config.children_recommendations) {
            stream_ranking::prefer_children_audio(&mut ranked);
        }
        // Cache is deleted after watch; recall the release name for first-hit.
        if let Some(selected) = details.selected.as_ref() {
            let video_id = selected
                .stream_path
                .as_ref()
                .map(|path| path.id.as_str());
            let key = crate::preferred_source::content_key_from_parts(
                &selected.meta_path.r#type,
                &selected.meta_path.id,
                video_id,
            );
            if let Some(remembered) = crate::preferred_source::get(&key) {
                stream_ranking::prefer_remembered_release(&mut ranked, &remembered);
            }
        }
        let ranking = ranked
            .into_iter()
            .enumerate()
            .map(|(position, ranked)| {
                let parsed = ranked.parsed;
                let reasons = ranked
                    .reasons
                    .into_iter()
                    .map(|reason| {
                        if reason.points == 0 { return reason.label; }
                        let prefix = if reason.points > 0 { "+" } else { "" };
                        format!("{prefix}{} {}", reason.points, reason.label)
                    })
                    .collect::<Vec<_>>();
                (
                    ranked.input.id,
                    (
                        position,
                        ranked.score,
                        reasons,
                        ranked.filtered,
                        stream_ranking::quality_tab(parsed.quality_height),
                        parsed,
                    ),
                )
            })
            .collect::<HashMap<_, _>>();
        views.retain(|view| ranking.contains_key(&view.id));
        for view in &mut views {
            if let Some((_, score, reasons, filtered, quality_tab, parsed)) = ranking.get(&view.id) {
                view.score = *score;
                view.score_reasons.clone_from(reasons);
                if let Some(reason) = view.autoplay_exclusion {
                    view.score_reasons.push(reason.to_owned());
                }
                view.filtered = *filtered;
                view.quality_tab = (*quality_tab).to_owned();
                if let Some(entry) = next_entries.get(&view.id)
                    && let Some(request) = entry.selected.stream_request.as_ref()
                {
                    view.torrent_key = torrent_variant_key(&entry.selected.stream, &request.path.id, parsed, &view.versions);
                }
            }
        }
        views.sort_by_key(|view| {
            ranking
                .get(&view.id)
                .map(|rank| rank.0)
                .unwrap_or(usize::MAX)
        });

        match self.entries.write() {
            Ok(mut entries) => *entries = next_entries,
            Err(poisoned) => *poisoned.into_inner() = next_entries,
        }
        match self.trailer_id.write() {
            Ok(mut current) => *current = trailer_id,
            Err(poisoned) => *poisoned.into_inner() = trailer_id,
        }
        match self.last_views.write() {
            Ok(mut current) => current.clone_from(&views),
            Err(poisoned) => poisoned.into_inner().clone_from(&views),
        }
        views
    }

    fn test_stream_snapshot(
        &self, details: &MetaDetails, key: &(String, String, Option<String>), series_names: &[String],
    ) -> Option<Option<&StreamSnapshot>> {
        // Movies also have a stream path. Only series stream IDs identify an episode.
        let episode = if key.0 == "series" { key.2.as_deref() } else { None };
        let mode = crate::startup_diagnostics::test_stream_snapshot_mode(&key.1, episode)?;
        let (capture, path) = mode;
        let snapshot = self.test_stream_snapshot.get().or_else(|| {
            let result = if capture && !path.exists() {
                let selected = details.selected.as_ref()?.stream_path.as_ref()?;
                let matching = details.streams.iter().filter(|resource| resource.request.path.eq_no_extra(selected));
                if (key.0 == "series" && series_names.is_empty()) || matching.clone().any(|resource|
                    matches!(resource.content, None | Some(Loadable::Loading))) {
                    return None;
                }
                let resources = matching.filter_map(|resource| {
                    let Some(Loadable::Ready(streams)) = &resource.content else { return None };
                    Some((resource.request.clone(), streams.clone()))
                }).collect::<Vec<_>>();
                if resources.is_empty() { return None; }
                let snapshot = StreamSnapshot {
                    title: key.1.clone(), episode: episode.map(str::to_owned), series_names: series_names.to_vec(), resources,
                };
                serde_json::to_vec(&snapshot).map_err(std::io::Error::other).and_then(|bytes| {
                    let temporary = path.with_extension("tmp");
                    std::fs::write(&temporary, bytes)?;
                    std::fs::rename(temporary, &path)?;
                    Ok(snapshot)
                })
            } else {
                std::fs::read(&path).and_then(|bytes| serde_json::from_slice(&bytes).map_err(std::io::Error::other))
            };
            match result {
                Ok(snapshot) if snapshot.title == key.1 && snapshot.episode.as_deref() == episode => {
                    Some(self.test_stream_snapshot.get_or_init(|| snapshot))
                }
                _ => {
                    tracing::warn!(capture, "playback_test_stream_snapshot_unavailable");
                    None
                }
            }
        });
        Some(snapshot)
    }

    pub fn remember_play(&self, id: &str, clicked_at: std::time::Instant) {
        self.clicked_at.write().unwrap_or_else(|e| e.into_inner()).get_or_insert(clicked_at);
        let identity = self.attempt_identity(id);
        let swarm = self.last_views.read().unwrap_or_else(|e| e.into_inner())
            .iter().find(|view| view.id == id).and_then(|view| view.torrent_swarm_key.clone());
        {
            let mut attempted = self.attempted.write().unwrap_or_else(|e| e.into_inner());
            attempted.insert(identity);
            attempted.extend(swarm);
        }
        match self.current_id.write() {
            Ok(mut current) => id.clone_into(&mut current),
            Err(poisoned) => id.clone_into(&mut poisoned.into_inner()),
        }
    }

    pub fn current_selection_id(&self) -> String {
        match self.current_id.read() {
            Ok(current) => current.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    /// Compact ranking snapshot for first-hit / failover diagnostics.
    pub fn log_ranked_play(&self, id: &str, event: &str, reason: Option<&str>) {
        let views = match self.last_views.read() {
            Ok(views) => views,
            Err(poisoned) => poisoned.into_inner(),
        };
        let Some(view) = views.iter().find(|view| view.id == id) else {
            tracing::info!(selection_id = %id, event, reason, "ranked_play_unknown_selection");
            return;
        };
        let position = views
            .iter()
            .position(|candidate| candidate.id == id)
            .map(|index| index + 1);
        let reasons = view.score_reasons.join("; ");
        tracing::info!(
            event,
            reason,
            selection_id = %id,
            position,
            score = view.score,
            quality = %view.quality_tab,
            torrent = view.torrent,
            name = %view.name,
            reasons = %reasons,
            "ranked_play"
        );
    }

    pub fn source_preference(&self) -> SourcePreference {
        *self.source_preference.read().unwrap_or_else(|e| e.into_inner())
    }

    pub fn refresh_source_preference(&self) -> SourcePreference {
        let preference = crate::config::with_config(|config| config.playback_source_preference);
        *self.source_preference.write().unwrap_or_else(|e| e.into_inner()) = preference;
        preference
    }

    pub fn best_stream_id(&self, quality: &str, provider: &str) -> Option<String> {
        self.best_stream_for(quality, provider, None)
    }

    fn season_probe_ranks(&self, candidates: &[&StreamSelectionView]) -> HashMap<String, usize> {
        let entries = self.entries.read().unwrap_or_else(|e| e.into_inner());
        let Some(key) = candidates.first().and_then(|view| entries.get(&view.id))
            .and_then(|entry| crate::preferred_source::season_probe_key(&entry.selected))
        else { return HashMap::new(); };
        let saved = crate::preferred_source::season_probes(&key);
        if saved.is_empty() { return HashMap::new(); }
        candidates.iter().filter_map(|view| {
            let selected = &entries.get(&view.id)?.selected;
            let identity = crate::preferred_source::season_probe_identity(selected)?;
            let rank = saved.iter().position(|saved| *saved == identity)?;
            let stremio_core::types::resource::StreamSource::Torrent { info_hash, file_idx, .. } =
                &selected.stream.source else { return None; };
            let episode = &selected.stream_request.as_ref()?.path.id;
            if stream_server::episode_file_mismatch(&hex::encode(info_hash), episode, file_idx.map(usize::from)) {
                return None;
            }
            Some((view.id.clone(), rank))
        }).collect()
    }

    pub(crate) fn best_stream_for(
        &self,
        quality: &str,
        provider: &str,
        previous: Option<&Stream>,
    ) -> Option<String> {
        *self.clicked_at.write().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        let preference = self.refresh_source_preference();
        let picker = self.picker(provider);
        let version = stream_ranking::polish_versions::Version::from_label(&picker.version);
        let views = match self.last_views.read() {
            Ok(views) => views,
            Err(poisoned) => poisoned.into_inner(),
        };
        let eligible = |view: &&StreamSelectionView| {
            stream_ranking::initial_quality_priority(quality, &view.quality_tab, "").is_some()
                && !view.filtered
                && view.autoplay_exclusion.is_none()
                && version.is_some_and(|v| view.versions.contains(&v))
                && (provider.is_empty() || provider == "All" || view.provider == provider)
                && !self.source_rejected(&view.id, &picker.version, quality, provider)
        };
        let mut candidates = views.iter().filter(eligible).collect::<Vec<_>>();
        let automatic = quality == stream_ranking::polish_versions::AUTO;
        let auto_quality = if automatic {
            let tabs: Vec<_> = candidates.iter().map(|view| view.quality_tab.as_str()).collect();
            stream_ranking::preferred_quality_tab(&tabs)
        } else {
            ""
        };
        let policy_priority = |view: &StreamSelectionView| {
            let quality_priority = stream_ranking::initial_quality_priority(
                quality, &view.quality_tab, auto_quality,
            ).unwrap_or(usize::MAX);
            let preferred_source = view.preference_priority(preference);
            let cooling = if preference == SourcePreference::Automatic {
                self.source_ranking_penalty(&view.id, &picker.version, quality, provider)
            } else { 0 };
            if automatic { (cooling, preferred_source, quality_priority as u64) }
            else { (cooling, quality_priority as u64, preferred_source) }
        };
        candidates.sort_by_key(|view| policy_priority(view));
        let preferred = (preference == SourcePreference::Automatic).then(|| candidates.iter().find(|view| self.resolve(&view.id).is_some_and(|(selected, _)| {
            let access = self.addon_configuration.read().unwrap_or_else(|e| e.into_inner());
            let key = crate::preferred_source::configuration(&selected, &picker.version, quality, provider, &access);
            key.and_then(|key| crate::preferred_source::preferred(&key)) == crate::preferred_source::identity(&selected)
                && crate::preferred_source::identity(&selected).is_some()
        }))).flatten().map(|view| view.id.clone());
        Self::deduplicate_candidates(&mut candidates);
        if preference == SourcePreference::Automatic {
            self.rank_torrent_shortlist(&mut candidates, |view| {
                let (cooldown, transport_or_quality, remaining_priority) = policy_priority(view);
                (cooldown, transport_or_quality, if automatic { 0 } else { remaining_priority })
            });
        }
        let probed = (preference == SourcePreference::Automatic).then(|| {
            let ranks = self.season_probe_ranks(&candidates);
            let first_priority = policy_priority(candidates.first()?);
            candidates.iter().filter(|view| {
                let priority = policy_priority(view);
                priority.0 == 0 && (automatic || priority.1 == first_priority.1)
            }).filter_map(|view| Some((ranks.get(&view.id)?, &view.id)))
                .min_by_key(|(rank, _)| **rank).map(|(_, id)| id.clone())
        }).flatten();
        let result = preferred.clone().or_else(|| probed.clone()).or_else(|| {
            let first = *candidates.first()?;
            let first_priority = policy_priority(first);
            let related = previous.and_then(|previous| {
                candidates.iter().copied().filter(|view| {
                    view.quality_tab == first.quality_tab && policy_priority(view) == first_priority
                }).filter_map(|view| {
                    let (selected, _) = self.resolve(&view.id)?;
                    let affinity = crate::next_episode::release_affinity(previous, &selected.stream);
                    (affinity > 0).then_some((affinity, view))
                }).fold(None, |best, (affinity, view)| match best {
                    Some((score, _)) if score >= affinity => best,
                    _ => Some((affinity, view)),
                }).map(|(_, view)| view)
            });
            Some(related.unwrap_or(first).id.clone())
        });
        *self.automatic_reason.write().unwrap_or_else(|e| e.into_inner()) = result.as_ref().map(|id| {
            let reason = if preferred.as_ref() == Some(id) {
                "Poprzednio odtworzone wydanie"
            } else if probed.as_ref() == Some(id) {
                "Wydanie sprawdzone podczas przygotowania sezonu"
            } else if self.torrent_observation(id, &views).trial_eta().is_some() {
                "Ranking z pomiarem transferu"
            } else {
                "Ranking dostępności i parametrów wydania"
            };
            (id.clone(), reason)
        });
        if result.is_some() {
            self.set_picker_request(&picker.version, quality);
            *self.picker_provider.write().unwrap_or_else(|e| e.into_inner()) = provider.to_owned();
            self.clear_attempts();
        }
        result
    }

    fn deduplicate_candidates(candidates: &mut Vec<&StreamSelectionView>) {
        torrent_selection::retain_unique(candidates, |view| view.torrent_key.clone());
    }

    fn rank_torrent_shortlist<K: PartialEq>(
        &self, candidates: &mut [&StreamSelectionView], policy_priority: impl Fn(&StreamSelectionView) -> K,
    ) {
        let Some(first) = candidates.first().filter(|view| view.torrent && view.debrid != Some(DebridAvailability::Cached)) else { return; };
        let priority = policy_priority(first);
        let limit = crate::config::with_config(|config| config.torrent_health_candidates.clamp(1, 20));
        let slots = candidates.iter().enumerate().filter(|(_, view)| {
            view.torrent && view.debrid != Some(DebridAvailability::Cached) && policy_priority(view) == priority
        }).map(|(index, _)| index).take(limit).collect::<Vec<_>>();
        let mut shortlist = slots.iter().map(|&index| candidates[index]).collect::<Vec<_>>();
        let health = self.torrent_health.read().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        let observe = |view: &StreamSelectionView| health.observation(view.torrent_key.as_deref().unwrap_or(&view.id), now);
        shortlist.sort_by(|left, right| torrent_selection::candidate_order(observe(left), observe(right)));
        for (index, view) in slots.into_iter().zip(shortlist) {
            candidates[index] = view;
        }
    }

    fn torrent_observation(&self, id: &str, views: &[StreamSelectionView]) -> Observation {
        let Some(view) = views.iter().find(|view| view.id == id) else { return Observation::default(); };
        self.torrent_health.read().unwrap_or_else(|e| e.into_inner())
            .observation(view.torrent_key.as_deref().unwrap_or(id), std::time::Instant::now())
    }

    pub fn record_torrent_observation(&self, id: &str, hash: &str, index: Option<usize>, observation: Observation) {
        let Some((selected, _)) = self.resolve(id) else { return; };
        let stremio_core::types::resource::StreamSource::Torrent { info_hash, file_idx, .. } = selected.stream.source else { return; };
        if hex::encode(info_hash) != hash || file_idx.is_some_and(|file| Some(usize::from(file)) != index) {
            return;
        }
        let views = self.last_views.read().unwrap_or_else(|e| e.into_inner());
        let Some(view) = views.iter().find(|view| view.id == id) else { return; };
        let key = view.torrent_key.as_ref().unwrap_or(&view.id).clone();
        self.torrent_health.write().unwrap_or_else(|e| e.into_inner()).record(key, std::time::Instant::now(), observation);
    }

    pub fn take_selection_reason(&self, id: &str) -> &'static str {
        self.automatic_reason.write().unwrap_or_else(|e| e.into_inner()).take()
            .filter(|(selected, _)| selected == id).map_or("Wybór źródła", |(_, reason)| reason)
    }

    pub fn mark_failover_reason(&self, id: &str, faster: bool) {
        let reason = if faster { "Krótszy zmierzony ETA" } else { "Kolejne źródło z rankingu" };
        *self.automatic_reason.write().unwrap_or_else(|e| e.into_inner()) = Some((id.to_owned(), reason));
    }

    pub fn set_picker_request(&self, version: &str, quality: &str) {
        *self.picker_request.write().unwrap_or_else(|e| e.into_inner()) = (
            stream_ranking::polish_versions::Version::from_label(version),
            (!quality.is_empty()).then(|| quality.to_owned()),
        );
    }

    pub(crate) fn quality_range(&self) -> Option<stream_ranking::QualityRange> {
        self.picker_request.read().unwrap_or_else(|e| e.into_inner()).1.as_deref()
            .and_then(stream_ranking::QualityRange::parse)
    }

    pub fn picker(&self, provider: &str) -> stream_ranking::polish_versions::Picker {
        let views = self.last_views.read().unwrap_or_else(|e| e.into_inner());
        self.picker_for_views(&views, provider)
    }

    pub fn picker_for_views(&self, views: &[StreamSelectionView], provider: &str) -> stream_ranking::polish_versions::Picker {
        use stream_ranking::polish_versions::{self, Source, Version};
        let sources: Vec<_> = views.iter()
            .filter(|v| !v.filtered && v.autoplay_exclusion.is_none()
                && (provider.is_empty() || provider == "All" || v.provider == provider))
            .map(|v| Source { quality: &v.quality_tab, versions: &v.versions }).collect();
        let request = self.picker_request.read().unwrap_or_else(|e| e.into_inner());
        let preferred = crate::config::with_config(|c| {
            if c.children_recommendations || self.cartoon.load(Ordering::Acquire) { Version::Dubbing }
            else { Version::from_label(&c.preferred_polish_version).unwrap_or(Version::Subtitles) }
        });
        polish_versions::picker(&sources, request.0, request.1.as_deref(), preferred)
    }

    pub fn current_version(&self) -> Option<stream_ranking::polish_versions::Version> {
        let id = self.current_id.read().unwrap_or_else(|e| e.into_inner());
        let views = self.last_views.read().unwrap_or_else(|e| e.into_inner());
        let view = views.iter().find(|v| v.id == *id)?;
        let requested = self.picker_request.read().unwrap_or_else(|e| e.into_inner()).0;
        requested.filter(|v| view.versions.contains(v)).or_else(|| {
            let preferred = crate::config::with_config(|c| if c.children_recommendations || self.cartoon.load(Ordering::Acquire) {
                stream_ranking::polish_versions::Version::Dubbing
            } else { stream_ranking::polish_versions::Version::from_label(&c.preferred_polish_version)
                .unwrap_or(stream_ranking::polish_versions::Version::Subtitles) });
            let p = stream_ranking::polish_versions::picker(&[stream_ranking::polish_versions::Source {
                quality: &view.quality_tab, versions: &view.versions,
            }], None, None, preferred);
            stream_ranking::polish_versions::Version::from_label(&p.version)
        })
    }

    pub fn next_failover(&self) -> Option<String> {
        self.next_failover_for(None)
    }

    pub(crate) fn next_episode_alternatives(&self) -> Vec<String> {
        self.ranked_failover_ids(None).map(|(ids, _)| ids).unwrap_or_default()
    }

    pub(crate) fn reject_release_in_queue(&self, rejected: &Selected) {
        let matching = self.entries.read().unwrap_or_else(|e| e.into_inner()).iter()
            .filter(|(_, entry)| {
                rejected.stream_request.as_ref().zip(entry.selected.stream_request.as_ref())
                    .is_some_and(|(rejected, candidate)| rejected.path.eq_no_extra(&candidate.path))
                    && crate::next_episode::matches_rejected_source(&rejected.stream, &entry.selected.stream)
            })
            .map(|(id, _)| id.clone()).collect::<Vec<_>>();
        let keys = matching.iter().map(|id| self.attempt_identity(id)).collect::<Vec<_>>();
        self.attempted.write().unwrap_or_else(|e| e.into_inner()).extend(keys);
    }

    pub(crate) fn remember_prepared_episode(&self, id: &str, version: &str, quality: &str, provider: &str) {
        self.set_picker_request(version, quality);
        *self.picker_provider.write().unwrap_or_else(|e| e.into_inner()) = provider.to_owned();
        self.refresh_source_preference();
        self.remember_play(id, std::time::Instant::now());
    }

    pub fn next_failover_for(&self, current_transfer: Option<Transfer>) -> Option<String> {
        self.next_failover_decision(current_transfer).map(|(id, _)| id)
    }

    pub fn next_failover_decision(&self, current_transfer: Option<Transfer>) -> Option<(String, bool)> {
        if let Some((ids, promoted_by_preview)) = self.ranked_failover_ids(current_transfer)
            && let Some(first) = ids.into_iter().next()
        {
            return Some((first, promoted_by_preview));
        }
        // Everything else was tried: give the sources cut early for a missing
        // file list their second, full-length attempt.
        let keys = self.early_cuts.write().unwrap_or_else(|e| e.into_inner()).requeue();
        if keys.is_empty() {
            return None;
        }
        {
            let mut attempted = self.attempted.write().unwrap_or_else(|e| e.into_inner());
            for key in &keys {
                attempted.remove(key);
            }
        }
        tracing::info!(count = keys.len(), "retrying sources replaced early for missing metadata");
        let (ids, promoted_by_preview) = self.ranked_failover_ids(current_transfer)?;
        Some((ids.into_iter().next()?, promoted_by_preview))
    }

    /// Whether the startup watch may replace this source after the short
    /// no-metadata limit (false on its second, requeued try).
    pub(crate) fn allows_early_cut(&self, id: &str) -> bool {
        self.early_cuts.read().unwrap_or_else(|e| e.into_inner()).allows_cut(&self.attempt_identity(id))
    }

    pub(crate) fn defer_after_early_cut(&self, id: &str) {
        let key = self.attempt_identity(id);
        self.early_cuts.write().unwrap_or_else(|e| e.into_inner()).record(key);
    }

    fn clear_attempts(&self) {
        self.attempted.write().unwrap_or_else(|e| e.into_inner()).clear();
        self.early_cuts.write().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn ranked_failover_ids(&self, current_transfer: Option<Transfer>) -> Option<(Vec<String>, bool)> {
        let preference = self.source_preference();
        let version = self.current_version();
        let current = match self.current_id.read() {
            Ok(current) => current.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        };
        let views = match self.last_views.read() {
            Ok(views) => views,
            Err(poisoned) => poisoned.into_inner(),
        };
        let request = self.picker_request.read().unwrap_or_else(|e| e.into_inner());
        let quality = request.1.as_deref().unwrap_or(stream_ranking::polish_versions::AUTO);
        let range = stream_ranking::QualityRange::parse(quality);
        let provider = self.picker_provider.read().unwrap_or_else(|e| e.into_inner());
        let attempted = self.attempted.read().unwrap_or_else(|e| e.into_inner());
        // Once the details route has moved on, its candidates belong to a
        // different video. Do not fail over into that list.
        let current_view = views.iter().find(|view| view.id == current)?;
        let current_quality = current_view.quality_tab.as_str();
        let favor_same_quality = stream_ranking::startup::fast_startup(current_quality).progress_limit_ms.is_some();
        let automatic_quality = quality == stream_ranking::polish_versions::AUTO;
        let mut candidates = views.iter().filter(|view| view.id != current && !view.filtered && view.autoplay_exclusion.is_none()
            && version.is_none_or(|version| view.versions.contains(&version))
            && (provider.is_empty() || *provider == "All" || view.provider == *provider)
            && !(view.torrent && self.resolve(&view.id).is_some_and(|(selected, _)| {
                use stremio_core::types::resource::StreamSource;
                let StreamSource::Torrent { info_hash, file_idx, .. } = &selected.stream.source else {
                    return false;
                };
                selected.stream_request.as_ref().is_some_and(|request| request.path.r#type == "series"
                    && stream_server::episode_file_mismatch(&hex::encode(info_hash), &request.path.id, file_idx.map(usize::from)))
            }))
            && !self.source_rejected(&view.id, version.map(|v| v.label()).unwrap_or_default(), quality, &provider)
            && !attempted.contains(&view.torrent_key.clone().unwrap_or_else(|| self.unkeyed_attempt_identity(&view.id))))
            .filter_map(|view| {
                let quality_order = if let Some(range) = range {
                    (view.quality_tab != current_quality, range.priority(&view.quality_tab)?)
                } else if matches!(current_quality, "Auto" | stream_ranking::polish_versions::AUTO | "") {
                    (false, 0)
                } else {
                    match stream_ranking::failover_quality_order(current_quality, &view.quality_tab) {
                        Some((same, distance)) if favor_same_quality => (!same, distance),
                        Some(order) => order,
                        None if automatic_quality => (true, usize::MAX),
                        None => return None,
                    }
                };
                let cooling = if preference == SourcePreference::Automatic {
                    self.source_ranking_penalty(&view.id, version.map(|v| v.label()).unwrap_or_default(), quality, &provider)
                } else { 0 };
                Some((view, (cooling, view.preference_priority(preference), quality_order)))
            })
            .collect::<Vec<_>>();
        candidates.sort_by_key(|(_, priority)| *priority);
        let priorities = candidates.iter().map(|(view, priority)| (&view.id, *priority)).collect::<HashMap<_, _>>();
        let mut candidates = candidates.into_iter().map(|(view, _)| view).collect::<Vec<_>>();
        Self::deduplicate_candidates(&mut candidates);
        if let Some(transfer) = current_transfer {
            // Only a recently measured torrent can justify discarding a live
            // attempt. HTTP availability provides no comparable completion ETA.
            candidates.retain(|view| view.torrent && view.debrid != Some(DebridAvailability::Cached)
                && torrent_selection::should_switch(transfer, self.torrent_observation(&view.id, &views), 3));
        }
        if preference == SourcePreference::Automatic {
            self.rank_torrent_shortlist(&mut candidates, |view| {
                let (cooldown, transport, quality) = priorities[&view.id];
                (cooldown, transport, if current_transfer.is_some() { (false, 0) } else { quality })
            });
        }
        let tried_swarm = |view: &StreamSelectionView| view.torrent_swarm_key.as_ref()
            .is_some_and(|key| attempted.contains(key));
        if preference == SourcePreference::Automatic && current_transfer.is_none() {
            torrent_selection::prefer_untried_swarms(&mut candidates, |view| tried_swarm(view));
        }
        let ranks = if preference == SourcePreference::Automatic && current_transfer.is_none() {
            self.season_probe_ranks(&candidates)
        } else { HashMap::new() };
        if !ranks.is_empty() && let Some(first) = candidates.first() {
            let (best_cooling, _, best_quality) = priorities[&first.id];
            let first_swarm_tried = tried_swarm(first);
            candidates.sort_by_key(|view| {
                let (cooling, _, quality) = priorities[&view.id];
                if cooling == best_cooling && tried_swarm(view) == first_swarm_tried
                    && (automatic_quality || quality == best_quality)
                {
                    ranks.get(&view.id).copied().unwrap_or(usize::MAX)
                } else {
                    usize::MAX
                }
            });
        }
        let first = *candidates.first()?;
        let mut promote = None;
        let mut promoted_by_preview = false;
        let mut hinted_peers: Vec<(String, Option<bool>)> = Vec::new();
        let uncached_torrent = |view: &StreamSelectionView|
            view.torrent && view.debrid != Some(DebridAvailability::Cached);
        if preference == SourcePreference::Automatic && (automatic_quality || range.is_some()) && current_transfer.is_none()
            && uncached_torrent(current_view) && uncached_torrent(first)
        {
            let (cooling, _, _) = priorities[&first.id];
            let peers = candidates.iter().copied().filter(|view| {
                uncached_torrent(view) && priorities[&view.id].0 == cooling
                    && tried_swarm(view) == tried_swarm(first)
                    && (!favor_same_quality || view.quality_tab == first.quality_tab)
            }).collect::<Vec<_>>();
            let preview = {
                let results = self.preview_results.read().unwrap_or_else(|e| e.into_inner());
                let now = std::time::Instant::now();
                // Older previews no longer guarantee a quick start, but within a
                // few minutes they still tell live sources from ones without a
                // file list. Each failover takes long enough that the 20 s window
                // alone left this information unused.
                let hint_ms = stream_ranking::startup::PREVIEW_METADATA_HINT_MS;
                hinted_peers = peers.iter().map(|view| {
                    let found = results.values().filter(|result| result.id == view.id && !result.episode_rejected)
                        .filter(|result| now.saturating_duration_since(result.checked_at).as_millis() < u128::from(hint_ms))
                        .map(|result| result.ready).reduce(|left, right| left || right);
                    (view.id.clone(), found)
                }).collect();
                let matching = |view: &StreamSelectionView, payload| {
                    results.values().any(|result| result.id == view.id &&
                        if payload { result.has_fresh_payload(now, stream_ranking::startup::PREVIEW_MAX_AGE_MS) }
                        else { result.has_fresh_metadata(now, stream_ranking::startup::PREVIEW_MAX_AGE_MS) })
                };
                peers.iter().find(|view| matching(view, true)).map(|view| (*view, true))
                    .or_else(|| peers.iter().find(|view| matching(view, false)).map(|view| (*view, false)))
            };
            if let Some((verified, true)) = preview {
                promoted_by_preview = verified.id != first.id;
                promote = Some(verified.id.clone());
            } else if let Some(best_live) = peers.iter().filter_map(|view| {
                let eta = self.torrent_observation(&view.id, &views).trial_eta()?;
                Some((view, eta))
            }).min_by(|(_, left), (_, right)| left.total_cmp(right)) {
                promote = Some(best_live.0.id.clone());
            } else if let Some((verified, _)) = preview {
                promoted_by_preview = verified.id != first.id;
                promote = Some(verified.id.clone());
            } else if let Some((live, _)) = hinted_peers.iter().find(|(_, found)| *found == Some(true)) {
                // Not counted as a preview promotion: the result is past its
                // freshness window, so no immediate start is promised.
                promote = Some(live.clone());
            } else if !ranks.contains_key(&first.id) && let Some(index) = torrent_selection::cold_fallback_index(&current_view.provider, peers.iter().map(|view| {
                let seeders = stream_ranking::parse_seeders_from_text(&view.description)
                    .or_else(|| stream_ranking::parse_seeders_from_text(&view.name));
                (view.provider.as_str(), seeders)
            })) {
                promote = Some(peers[index].id.clone());
            }
        }
        let mut ids: Vec<_> = candidates.into_iter().map(|view| view.id.clone()).collect();
        if let Some(index) = promote.and_then(|id| ids.iter().position(|entry| *entry == id)) {
            let id = ids.remove(index);
            ids.insert(0, id);
        }
        // The first source stays as chosen; among the remaining same-bucket
        // peers, recently probed live ones move up and empty probes move back.
        if ids.len() > 1 {
            let hint = |id: &String| hinted_peers.iter().find(|(peer, _)| peer == id).map(|(_, found)| *found);
            stream_ranking::startup::reorder_members(&mut ids[1..],
                |id| hint(id).is_some(),
                |id| stream_ranking::startup::preview_hint_tier(hint(id).flatten()));
        }
        Some((ids, promoted_by_preview))
    }

    pub fn reset_source_previews(&self) {
        self.preview_results.write().unwrap_or_else(|e| e.into_inner()).clear();
    }

    pub(crate) fn reset_startup_attempts(&self) {
        self.clear_attempts();
        self.reset_source_previews();
    }

    pub fn record_source_preview(&self, outcome: stream_server::source_preview::Outcome) {
        if outcome.ready {
            // Callers may hold the session lock: the store is updated off-thread.
            let hash = outcome.hash.clone();
            core_env::spawn_on_runtime(async move {
                let _ = tokio::task::spawn_blocking(move || crate::preferred_source::torrent_has_metadata(&hash)).await;
            });
        }
        self.preview_results.write().unwrap_or_else(|e| e.into_inner())
            .insert(outcome.hash.clone(), outcome);
    }

    pub fn next_failover_has_fresh_payload(&self) -> bool {
        self.next_failover().is_some_and(|id| self.source_has_fresh_payload(&id)
            && self.preserves_startup_quality(&id))
    }

    fn preserves_startup_quality(&self, id: &str) -> bool {
        let current = self.current_selection_id();
        let views = self.last_views.read().unwrap_or_else(|e| e.into_inner());
        views.iter().find(|view| view.id == current).is_none_or(|active| {
            views.iter().any(|view| view.id == id && view.quality_tab == active.quality_tab)
        })
    }

    pub fn source_has_fresh_payload(&self, id: &str) -> bool {
        self.preview_results.read().unwrap_or_else(|e| e.into_inner()).values()
            .any(|result| result.id == id && result.has_fresh_payload(
                std::time::Instant::now(), stream_ranking::startup::PREVIEW_MAX_AGE_MS))
    }

    pub fn alternate_preview_wave(&self, current_hash: &str) -> Vec<stream_server::source_preview::WaveCandidate> {
        self.alternate_probe_candidates(current_hash, None, false, false, None).into_iter().map(|(candidate, _)| {
            stream_server::source_preview::WaveCandidate {
                eligible: self.preserves_startup_quality(&candidate.id), candidate,
            }
        }).collect()
    }

    pub fn rescue_preview_wave(&self, current_hash: &str, excluded: &HashSet<String>) -> Vec<stream_server::source_preview::WaveCandidate> {
        self.alternate_probe_candidates(current_hash, None, false, true, Some(excluded))
            .into_iter().map(|(candidate, _)| stream_server::source_preview::WaveCandidate {
                candidate, eligible: true,
            }).collect()
    }

    pub fn recovery_preview_batch(&self, current_hash: &str) -> Vec<stream_server::source_preview::Candidate> {
        self.alternate_probe_candidates(current_hash, None, true, false, None).into_iter().map(|(candidate, _)| candidate).collect()
    }

    pub fn handoff_candidates(&self, current_hash: &str, allow_refresh: bool, allow_quality_change: bool) -> Vec<stream_server::source_preview::HandoffCandidate> {
        self.alternate_probe_candidates(current_hash, Some(allow_refresh), false, allow_quality_change, None).into_iter()
            .filter_map(|(candidate, age_ms)| {
                let age_ms = age_ms?;
                Some(stream_server::source_preview::HandoffCandidate {
                    candidate, valid_for_ms: stream_ranking::startup::PREVIEW_MAX_AGE_MS.saturating_sub(age_ms),
                    age_ms: allow_refresh.then_some(age_ms),
                })
            }).collect()
    }

    pub fn discard_handoff_preview(&self, id: &str) {
        if let Some(outcome) = self.preview_results.write().unwrap_or_else(|e| e.into_inner())
            .values_mut().find(|outcome| outcome.id == id)
        {
            outcome.ready = false;
            outcome.payload_ready = false;
            outcome.checked_at = std::time::Instant::now();
        }
    }

    pub fn can_failover_to(&self, id: &str) -> bool {
        self.ranked_failover_ids(None).is_some_and(|(ids, _)| ids.iter().any(|candidate| candidate == id))
    }

    fn alternate_probe_candidates(
        &self, current_hash: &str, handoff_refresh: Option<bool>, retry: bool,
        allow_quality_change: bool, rescue_excluding: Option<&HashSet<String>>,
    )
        -> Vec<(stream_server::source_preview::Candidate, Option<u64>)>
    {
        let requested_quality = self.picker_request.read().unwrap_or_else(|e| e.into_inner()).1.clone();
        let automatic_quality = requested_quality.as_deref()
            .is_none_or(|quality| quality == stream_ranking::polish_versions::AUTO);
        let explicit_high_quality = requested_quality.as_deref().is_some_and(|quality|
            stream_ranking::startup::fast_startup(quality).progress_limit_ms.is_some());
        let range = requested_quality.as_deref().and_then(stream_ranking::QualityRange::parse);
        if !automatic_quality && !retry && !explicit_high_quality && range.is_none() && !allow_quality_change {
            return Vec::new();
        }
        let (mut ids, _) = self.ranked_failover_ids(None).unwrap_or_default();
        let confirming = handoff_refresh.is_some();
        let startup_wave = !confirming && !retry;
        let current_id = (!retry).then(|| self.current_selection_id());
        let views = self.last_views.read().unwrap_or_else(|e| e.into_inner());
        let active_quality = current_id.as_ref().and_then(|id| views.iter().find(|view| view.id == *id))
            .map(|view| view.quality_tab.as_str());
        if let Some(quality) = active_quality.filter(|_| startup_wave) {
            ids.sort_by_key(|id| views.iter().find(|view| view.id == *id)
                .is_none_or(|view| view.quality_tab != quality));
        } else if (retry || explicit_high_quality) && !automatic_quality && range.is_none() {
            ids.sort_by_key(|id| views.iter().find(|view| view.id == *id)
                .is_none_or(|view| Some(view.quality_tab.as_str()) != requested_quality.as_deref()));
        }
        let seen = self.preview_results.read().unwrap_or_else(|e| e.into_inner());
        let now = std::time::Instant::now();
        let evidence_age = |outcome: &stream_server::source_preview::Outcome| {
            now.saturating_duration_since(outcome.checked_at).as_millis() as u64
        };
        if let Some(allow_refresh) = handoff_refresh {
            let evidence: HashMap<_, _> = seen.values().filter(|outcome| outcome.payload_ready)
                .filter_map(|outcome| {
                    let refresh = stream_ranking::startup::preview_needs_refresh(evidence_age(outcome))?;
                    (!refresh || allow_refresh).then_some((outcome.id.as_str(), refresh))
                })
                .collect();
            ids.retain(|id| evidence.contains_key(id.as_str()));
            ids.sort_by_key(|id| evidence[id.as_str()]);
        }
        let mut distinct = HashSet::new();
        let mut provider_counts = HashMap::new();
        let candidates = ids.into_iter().filter_map(|id| {
            let view = views.iter().find(|view| view.id == id)?;
            if (confirming || rescue_excluding.is_some())
                && !(allow_quality_change && (automatic_quality || range.is_some()))
                && active_quality.is_some_and(|quality| view.quality_tab != quality) { return None; }
            if !view.torrent || view.debrid == Some(DebridAvailability::Cached) { return None; }
            let (selected, _) = self.resolve(&id)?;
            let expected_episode = selected.stream_request.as_ref()
                .filter(|request| request.path.r#type == "series")
                .map(|request| request.path.id.clone());
            let expected_series_names = expected_episode.as_deref()
                .map(|episode| self.names_for_episode(episode)).unwrap_or_default();
            let episode_air_date = self.episode_date_for(&id);
            crate::vpn::register_selection(&selected);
            let stremio_core::types::resource::StreamSource::Torrent { info_hash, file_idx, announce, .. } = selected.stream.source else {
                return None;
            };
            let hash = hex::encode(info_hash);
            let evidence = seen.get(&hash);
            let age_ms = evidence.filter(|outcome| outcome.id == id && outcome.payload_ready).map(evidence_age);
            if hash.eq_ignore_ascii_case(current_hash) || (confirming && age_ms.is_none())
                || rescue_excluding.is_some_and(|excluded| excluded.contains(&hash))
                || (!confirming && !retry && evidence.is_some_and(|outcome|
                    outcome.id == id && outcome.blocks_reprobe(now)
                        && !(rescue_excluding.is_some() && outcome.ready && !outcome.payload_ready)))
                || core_env::vpn_policy::gate(Some(&hash)) != core_env::vpn_policy::VpnGate::None
                || !distinct.insert(hash.clone()) {
                return None;
            }
            let provider_position = if rescue_excluding.is_some() {
                let count = provider_counts.entry(view.provider.as_str()).or_insert(0usize);
                *count += 1;
                *count
            } else { 0 };
            Some((provider_position, stream_server::source_preview::Candidate {
                id, hash, file_index: file_idx.map(usize::from), trackers: announce,
                expected_episode, expected_series_names, episode_air_date, absolute_episode: None,
            }, age_ms))
        });
        if rescue_excluding.is_some() {
            let mut candidates = candidates.collect::<Vec<_>>();
            candidates.sort_by_key(|(provider_position, _, _)| *provider_position);
            return candidates.into_iter().take(stream_ranking::startup::RESCUE_PREVIEW_LIMIT)
                .map(|(_, candidate, age)| (candidate, age)).collect();
        }
        candidates.take(if startup_wave {
            stream_server::source_preview::ADAPTIVE_PREVIEW_LIMIT
        } else { stream_server::source_preview::PARALLEL_LIMIT })
            .map(|(_, candidate, age)| (candidate, age)).collect()
    }

    fn attempt_identity(&self, id: &str) -> String {
        if let Some(key) = self.last_views.read().unwrap_or_else(|e| e.into_inner())
            .iter().find(|view| view.id == id).and_then(|view| view.torrent_key.clone())
        {
            return key;
        }
        self.unkeyed_attempt_identity(id)
    }

    fn unkeyed_attempt_identity(&self, id: &str) -> String {
        self.resolve(id).map(|(selected, _)| {
            crate::preferred_source::identity(&selected).unwrap_or_else(||
                blake3::hash(&serde_json::to_vec(&selected.stream.source).unwrap_or_default()).to_hex().to_string())
        }).unwrap_or_else(|| id.to_owned())
    }

    fn source_ranking_penalty(&self, id: &str, version: &str, quality: &str, provider: &str) -> u8 {
        self.source_history_key(id, version, quality, provider)
            .map_or(0, |(key, id)| crate::preferred_source::ranking_penalty(&key, &id))
    }

    fn source_rejected(&self, id: &str, version: &str, quality: &str, provider: &str) -> bool {
        self.resolve(id).is_some_and(|(selected, _)| crate::preferred_source::release_rejected(&selected))
            || self.source_history_key(id, version, quality, provider)
            .is_some_and(|(key, id)| crate::preferred_source::rejected(&key, &id))
    }

    fn source_history_key(&self, id: &str, version: &str, quality: &str, provider: &str) -> Option<(String, String)> {
        self.resolve(id).and_then(|(selected, _)| {
            let access = self.addon_configuration.read().unwrap_or_else(|e| e.into_inner());
            let key = crate::preferred_source::configuration(&selected, version, quality, provider, &access);
            key.zip(crate::preferred_source::identity(&selected))
        })
    }

    pub(crate) fn current_source_policy(&self) -> (String, String, String) {
        let version = self.current_version().map(|v| v.label()).unwrap_or_default().to_owned();
        let quality = self.picker_request.read().unwrap_or_else(|e| e.into_inner()).1.clone()
            .unwrap_or_else(|| stream_ranking::polish_versions::AUTO.to_owned());
        let provider = self.picker_provider.read().unwrap_or_else(|e| e.into_inner()).clone();
        (version, quality, provider)
    }

    pub fn history_context(&self, selected: &Selected) -> Option<(String, String, String)> {
        let (version, quality, provider) = self.current_source_policy();
        let access = self.addon_configuration.read().unwrap_or_else(|e| e.into_inner());
        let configuration = crate::preferred_source::configuration(selected, &version, &quality, &provider, &access)?;
        Some((configuration, quality, version))
    }

    pub fn startup_details(&self) -> serde_json::Value {
        let id = self.current_selection_id();
        let torrent = self.resolve(&id).and_then(|(selected, _)| match selected.stream.source {
            stremio_core::types::resource::StreamSource::Torrent { info_hash, file_idx, .. } =>
                Some((hex::encode(info_hash), file_idx)),
            _ => None,
        });
        let views = self.last_views.read().unwrap_or_else(|e| e.into_inner());
        let requested_quality = self.picker_request.read().unwrap_or_else(|e| e.into_inner()).1.clone();
        views.iter().find(|view| view.id == id).map(|view| serde_json::json!({
            "selection_id":view.id, "score":view.score, "rank_reasons":view.score_reasons,
            "release":view.name, "release_description":view.description,
            "quality":view.quality_tab, "provider":view.provider,
            "providers":views.iter().filter(|other| other.id == view.id ||
                view.torrent_key.as_ref().is_some_and(|key| other.torrent_key.as_ref() == Some(key)))
                .map(|other| other.provider.as_str()).collect::<std::collections::BTreeSet<_>>(),
            "requested_quality":requested_quality,
            "seeders":stream_ranking::parse_seeders_from_text(&view.description),
            "reported_seeders":stream_ranking::parse_seeders_from_text(&view.description),
            "seeders_source":"addon_reported",
            "torrent_hash":torrent.as_ref().map(|(hash, _)| hash),
            "requested_file_index":torrent.as_ref().and_then(|(_, index)| *index),
            "size_bytes":view.size_bytes,
            "direct_http":view.http, "torrent":view.torrent, "debrid_availability":view.debrid
        })).unwrap_or_default()
    }

    pub fn take_startup_clicked_at(&self) -> Option<std::time::Instant> {
        self.clicked_at.write().unwrap_or_else(|e| e.into_inner()).take()
    }

    pub fn source_identity_for(&self, selected: &Selected) -> Option<String> {
        let id = self.current_selection_id();
        let (original, _) = self.resolve(&id)?;
        if original.meta_request != selected.meta_request || original.stream_request != selected.stream_request {
            return None;
        }
        crate::preferred_source::identity(&original)
    }

    pub fn trailer_id(&self) -> Option<String> {
        match self.trailer_id.read() {
            Ok(id) => id.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    pub fn set_ranking_mode(&self, mode: stream_ranking::RankingMode) {
        self.ranking_mode
            .store(ranking_mode_byte(mode), Ordering::Release);
    }

    pub fn ranking_mode(&self) -> stream_ranking::RankingMode {
        match self.ranking_mode.load(Ordering::Acquire) {
            1 => stream_ranking::RankingMode::Quality,
            2 => stream_ranking::RankingMode::Smallest,
            3 => stream_ranking::RankingMode::Seeders,
            4 => stream_ranking::RankingMode::Original,
            _ => stream_ranking::RankingMode::Smart,
        }
    }

    pub fn set_show_filtered(&self, show: bool) {
        self.show_filtered.store(show, Ordering::Release);
    }

    pub fn debrid_candidates(&self) -> (u64, Vec<(String, String)>) {
        let availability = self
            .debrid_availability
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entries = self
            .entries
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let candidates = entries
            .iter()
            .filter(|(id, entry)| !availability.contains_key(*id)
                && crate::integrations::can_resolve_torrent_without_file_selector(&entry.selected))
            .filter_map(|(id, entry)| match &entry.selected.stream.source {
                stremio_core::types::resource::StreamSource::Torrent { info_hash, .. } => {
                    Some((id.clone(), hex::encode(info_hash)))
                }
                _ => None,
            })
            .collect();
        (self.source_generation.load(Ordering::Acquire), candidates)
    }

    pub fn apply_debrid_availability(
        &self,
        generation: u64,
        availability: HashMap<String, stream_ranking::DebridAvailability>,
    ) -> bool {
        if self.source_generation.load(Ordering::Acquire) != generation {
            return false;
        }
        self.debrid_availability
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend(availability);
        true
    }

    /// Resolves the hover trailer preview for an arbitrary catalog item.
    ///
    /// Hovering happens far away from the details route, so this reads the
    /// metadata previews the loaded catalogs already carry instead of
    /// dispatching a metadata request that would disturb the current route.
    /// Items reachable only through the library still project their card
    /// metadata; they simply have no trailer to play.
    pub fn resolve_trailer_for_meta_id(
        &self,
        model: &AppModel,
        meta_id: &str,
    ) -> Option<TrailerPreview> {
        let in_library = model
            .ctx
            .library
            .items
            .get(meta_id)
            .is_some_and(|item| !item.removed);
        let streaming_server_url = model.streaming_server.base_url.as_ref();
        let settings = &model.ctx.profile.settings;

        if let Some(preview) = find_meta_preview(model, meta_id) {
            let stream_url = preview
                .trailer_streams
                .first()
                .and_then(|stream| trailer_stream_url(stream, streaming_server_url, settings));
            return Some(TrailerPreview {
                meta_id: preview.id.clone(),
                title: crate::localized_titles::display(&preview.id, &preview.name),
                year: preview_year(preview),
                runtime: preview.runtime.clone().unwrap_or_default(),
                rating: preview
                    .links
                    .iter()
                    .find(|link| link.category.eq_ignore_ascii_case("imdb"))
                    .map(|link| link.name.clone())
                    .unwrap_or_default(),
                description: preview.description.clone().unwrap_or_default(),
                genres: preview
                    .links
                    .iter()
                    .filter(|link| {
                        link.category.eq_ignore_ascii_case("genre")
                            || link.category.eq_ignore_ascii_case("genres")
                    })
                    .map(|link| link.name.clone())
                    .take(TRAILER_PREVIEW_GENRE_LIMIT)
                    .collect(),
                poster: preview.poster.clone(),
                in_library,
                stream_url,
                preview: Some(preview.clone()),
            });
        }

        let item = model.ctx.library.items.get(meta_id)?;
        Some(TrailerPreview {
            meta_id: item.id.clone(),
            title: crate::localized_titles::display(&item.id, &item.name),
            year: String::new(),
            runtime: String::new(),
            rating: String::new(),
            description: String::new(),
            genres: Vec::new(),
            poster: item.poster.clone(),
            in_library,
            stream_url: None,
            preview: None,
        })
    }

    /// Resolves an opaque UI ID back to the full core selection and label.
    pub fn resolve(&self, id: &str) -> Option<(Selected, String)> {
        let entries = match self.entries.read() {
            Ok(entries) => entries,
            Err(poisoned) => poisoned.into_inner(),
        };
        entries
            .get(id)
            .map(|entry| (entry.selected.clone(), entry.stream_name.clone()))
    }

    pub(crate) fn episode_date_for(&self, id: &str) -> Option<u32> {
        self.entries.read().ok()?.get(id)?.episode_air_date
    }

    pub(crate) fn names_for_episode(&self, episode: &str) -> Vec<String> {
        let names = self.series_names.read().unwrap_or_else(|e| e.into_inner());
        let series = episode.rsplitn(3, ':').nth(2);
        if series == Some(names.0.as_str()) { names.1.clone() } else { Vec::new() }
    }
}

/// Searches every loaded catalog for the metadata preview of one item.
fn find_meta_preview<'a>(model: &'a AppModel, meta_id: &str) -> Option<&'a MetaItemPreview> {
    let details =
        model
            .meta_details
            .meta_items
            .iter()
            .find_map(|resource| match resource.content.as_ref() {
                Some(Loadable::Ready(meta)) if meta.preview.id == meta_id => Some(&meta.preview),
                _ => None,
            });
    if details.is_some() {
        return details;
    }

    model
        .board
        .catalogs
        .iter()
        .chain(model.search.catalogs.iter())
        .flatten()
        .chain(model.discover.catalog.iter())
        .find_map(|page| match page.content.as_ref() {
            Some(Loadable::Ready(items)) => items.iter().find(|item| item.id == meta_id),
            _ => None,
        })
}

/// Renders the trailer stream as a URL the preview MPV worker can open.
fn trailer_stream_url(
    stream: &Stream,
    streaming_server_url: Option<&url::Url>,
    settings: &Settings,
) -> Option<String> {
    if let stremio_core::types::resource::StreamSource::YouTube { yt_id } = &stream.source {
        return Some(format!("https://www.youtube.com/watch?v={yt_id}"));
    }
    let links =
        stremio_core::deep_links::StreamDeepLinks::from((stream, streaming_server_url, settings));
    links
        .external_player
        .streaming
        .map(crate::local_media::media_url_for_player)
}

fn preview_year(preview: &MetaItemPreview) -> String {
    preview
        .release_info
        .clone()
        .or_else(|| preview.released.map(|date| date.format("%Y").to_string()))
        .unwrap_or_default()
}

fn ranking_mode_byte(mode: stream_ranking::RankingMode) -> u8 {
    match mode {
        stream_ranking::RankingMode::Smart => 0,
        stream_ranking::RankingMode::Quality => 1,
        stream_ranking::RankingMode::Smallest => 2,
        stream_ranking::RankingMode::Seeders => 3,
        stream_ranking::RankingMode::Original => 4,
    }
}

#[cfg(test)]
mod tests {
    use super::{PlaybackSelections, StreamSelectionView, stream_selection_id};
    use std::time::Instant;
    use stremio_core::{
        models::{
            common::{Loadable, ResourceLoadable},
            meta_details::{MetaDetails, Selected},
        },
        types::{
            addon::{ResourcePath, ResourceRequest},
            resource::Stream,
        },
    };
    use stream_ranking::polish_versions::AUTO;

    const SERIES: &str = "tt14688458";
    const FIRST: &str = "tt14688458:1:1";
    const THIRD: &str = "tt14688458:1:3";

    fn episode_details(
        episode: &str,
        streams: Vec<ResourceLoadable<Vec<Stream>>>,
    ) -> MetaDetails {
        MetaDetails {
            selected: Some(Selected {
                meta_path: ResourcePath::without_extra("meta", "series", SERIES),
                stream_path: Some(ResourcePath::without_extra("stream", "series", episode)),
                guess_stream: true,
            }),
            streams,
            ..Default::default()
        }
    }

    fn episode_source(
        episode: &str,
        quality: &str,
        file: &str,
    ) -> ResourceLoadable<Vec<Stream>> {
        let stream = serde_json::from_value(serde_json::json!({
            "name": format!("{quality} WEB-DL Napisy PL"),
            "url": format!("https://media.example.test/{file}"),
            "behaviorHints": { "filename": file },
        }))
        .expect("valid addon stream fixture");
        ResourceLoadable {
            request: ResourceRequest::new(
                url::Url::parse("https://addon.example.test/manifest.json").unwrap(),
                ResourcePath::without_extra("stream", "series", episode),
            ),
            content: Some(Loadable::Ready(vec![stream])),
        }
    }

    fn requested_episode(selections: &PlaybackSelections, id: &str) -> String {
        selections.resolve(id).unwrap().0.stream_request.unwrap().path.id
    }

    fn quality_id<'a>(views: &'a [StreamSelectionView], quality: &str) -> &'a str {
        &views.iter().find(|view| view.quality_tab == quality).unwrap().id
    }

    #[test]
    fn stream_selection_ids_are_stable_and_resource_scoped() {
        let first: Stream = serde_json::from_str(r#"{"url":"https://example.test/first.mp4"}"#).unwrap();
        let second: Stream = serde_json::from_str(r#"{"url":"https://example.test/second.mp4"}"#).unwrap();
        let id = stream_selection_id("episode-one", 0, &first);
        assert_eq!(id, stream_selection_id("episode-one", 0, &first));
        assert_ne!(id, stream_selection_id("episode-two", 0, &first));
        assert_ne!(id, stream_selection_id("episode-one", 0, &second));
    }

    #[test]
    fn episode_regression_timeout_keeps_the_requested_episode_with_a_late_addon_response() {
        let selections = PlaybackSelections::default();
        let primary = episode_source(THIRD, "1080p", "Silo.S01E03.1080p.mkv");
        let fallback = episode_source(THIRD, "480p", "Silo.S01E03.480p.mkv");
        let stale = episode_source(FIRST, "720p", "Silo.S01E01.720p.mkv");
        let views = selections.rebuild(
            &episode_details(THIRD, vec![primary.clone(), fallback.clone()]),
            &[],
        );
        let current = quality_id(&views, "1080p").to_owned();
        assert_eq!(requested_episode(&selections, &current), THIRD);
        selections.remember_play(&current, Instant::now());
        selections.set_picker_request("Napisy", AUTO);
        let safe_fallback = quality_id(&views, "480p");
        assert_eq!(selections.next_failover().as_deref(), Some(safe_fallback));

        // The addon response still carries its original episode even though the
        // details route has moved to episode three.
        selections.rebuild(&episode_details(THIRD, vec![primary, stale, fallback]), &[]);
        let next = selections.next_failover().expect("episode three has a fallback");
        assert_eq!(
            requested_episode(&selections, &next),
            THIRD,
            "changing source after a timeout must keep the playing episode"
        );
        assert_eq!(next, safe_fallback);
    }

    #[test]
    fn an_addon_link_to_a_web_page_is_never_played_automatically() {
        const MOVIE: &str = "tt0137523";
        let source = |stream: serde_json::Value| -> ResourceLoadable<Vec<Stream>> {
            ResourceLoadable {
                request: ResourceRequest::new(
                    url::Url::parse("https://addon.example.test/manifest.json").unwrap(),
                    ResourcePath::without_extra("stream", "movie", MOVIE),
                ),
                content: Some(Loadable::Ready(vec![
                    serde_json::from_value(stream).expect("valid addon stream fixture"),
                ])),
            }
        };
        let details = MetaDetails {
            selected: Some(Selected {
                meta_path: ResourcePath::without_extra("meta", "movie", MOVIE),
                stream_path: Some(ResourcePath::without_extra("stream", "movie", MOVIE)),
                guess_stream: true,
            }),
            streams: vec![source(serde_json::json!({
                "name": "Nothing here? Hunt it down",
                "externalUrl": "https://search.example.test/",
            }))],
            ..Default::default()
        };
        let selections = PlaybackSelections::default();
        let views = selections.rebuild(&details, &[]);
        assert!(views.iter().all(|view| view.autoplay_exclusion.is_some()));
        assert!(selections.best_stream_id(AUTO, "All").is_none());

        let mut details = details;
        details.streams.push(source(serde_json::json!({
            "name": "1080p WEB-DL",
            "url": "https://media.example.test/fight.club.1999.1080p.mkv",
        })));
        selections.rebuild(&details, &[]);
        let pick = selections.best_stream_id(AUTO, "All").expect("the video is playable");
        assert!(matches!(
            selections.resolve(&pick).unwrap().0.stream.source,
            stremio_core::types::resource::StreamSource::Url { .. }
        ));
    }

    #[test]
    fn episode_regression_initial_pick_stays_on_the_selected_episode() {
        let selections = PlaybackSelections::default();
        selections.rebuild(
            &episode_details(
                THIRD,
                vec![
                    episode_source(FIRST, "1080p", "Silo.S01E01.1080p.mkv"),
                    episode_source(THIRD, "720p", "Silo.S01E03.720p.mkv"),
                ],
            ),
            &[],
        );
        selections.set_picker_request("Napisy", AUTO);

        let initial = selections
            .best_stream_id(AUTO, "All")
            .expect("episode three has a source");
        assert_eq!(requested_episode(&selections, &initial), THIRD);
    }

    #[test]
    fn episode_regression_explicit_episode_change_drops_the_old_failover_queue() {
        let selections = PlaybackSelections::default();
        let views = selections.rebuild(
            &episode_details(THIRD, vec![episode_source(THIRD, "1080p", "Silo.S01E03.mkv")]),
            &[],
        );
        let current = quality_id(&views, "1080p");
        selections.remember_play(current, Instant::now());
        selections.set_picker_request("Napisy", AUTO);

        selections.rebuild(
            &episode_details(FIRST, vec![episode_source(FIRST, "720p", "Silo.S01E01.mkv")]),
            &[],
        );
        assert!(selections.next_failover().is_none());
        let explicit = selections
            .best_stream_id(AUTO, "All")
            .expect("explicit episode has a source");
        assert_eq!(requested_episode(&selections, &explicit), FIRST);
    }

    #[test]
    fn episode_regression_wrong_episode_filename_is_not_an_automatic_fallback() {
        let selections = PlaybackSelections::default();
        let views = selections.rebuild(
            &episode_details(THIRD, vec![
                episode_source(THIRD, "1080p", "Silo.S01E03.1080p.mkv"),
                episode_source(THIRD, "720p", "Silo.S01E01.720p.mkv"),
            ]),
            &[],
        );
        let current = quality_id(&views, "1080p");
        selections.remember_play(current, Instant::now());
        selections.set_picker_request("Napisy", AUTO);
        assert!(selections.next_failover().is_none());
    }
}
