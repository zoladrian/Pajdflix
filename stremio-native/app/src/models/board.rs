use crate::models::details::{load_meta_details_for_video, open_details_route};
use crate::models::{
    CatalogScope, Fingerprint, SyncFingerprint, fingerprint_catalog_projection,
    library_details_video_id, project_catalog_section, queue_visible_catalog,
    spawn_catalog_visibility_loader, sync_fingerprint_changed,
};
use crate::{AppModel, MainWindow, NavigationController};
use crate::{BoardSection, MediaCardItem};
use core_env::DesktopEnv;
use slint::{ComponentHandle, Model};
use std::cmp::Reverse;
use std::sync::{Arc, Mutex, OnceLock};

static SECTION_FINGERPRINTS: OnceLock<Mutex<Vec<SyncFingerprint>>> = OnceLock::new();
use stremio_core::{
    models::{
        catalogs_with_extra::{Catalog, CatalogsWithExtra},
        common::Loadable,
        continue_watching_preview::ContinueWatchingPreview,
    },
    runtime::{
        Runtime, RuntimeAction,
        msg::{Action, ActionCtx, ActionLoad},
    },
    types::streams::StreamsItemKey,
    types::{addon::Descriptor, resource::MetaItemPreview},
};
use url::Url;

static LAST_SYNC_STATE: OnceLock<Mutex<Option<SyncFingerprint>>> = OnceLock::new();
const FEATURED_SERIES_CATALOG: usize = 4;
const FEATURED_MOVIES_CATALOG: usize = 14;

pub fn clear_sync_state() {
    if let Some(lock) = LAST_SYNC_STATE.get() {
        *lock
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }
    if let Some(lock) = SECTION_FINGERPRINTS.get() {
        lock.lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }
}

pub fn setup(
    ui: &MainWindow,
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
    navigation: &NavigationController,
) {
    let ui_weak = ui.as_weak();
    let catalog_loader = spawn_catalog_visibility_loader(runtime, CatalogScope::Board);

    ui.on_board_catalog_visible(move |index| {
        let Ok(index) = usize::try_from(index) else {
            return;
        };
        match index {
            // Genre rows share the same provider pool as the preview for their type.
            0 | 1 | 3 | 5..=7 | FEATURED_MOVIES_CATALOG => {
                queue_visible_catalog(&catalog_loader, 0)
            }
            FEATURED_SERIES_CATALOG | 8..=13 => queue_visible_catalog(&catalog_loader, 1),
            _ => {}
        }
    });

    ui.on_board_item_selected({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        let navigation = navigation.clone();
        move |id, media_type, video_id| {
            let id = id.to_string();
            if let Some(ui) = ui_weak.upgrade() {
                if media_type.as_str() == "series" && !video_id.is_empty() {
                    super::details::open_episode_details(&ui, &runtime, &navigation, &id, video_id.as_str());
                    return;
                }
                open_details_route(&ui, &runtime, &navigation, &id);
            }
            let media_type = media_type.to_string();
            let video_id = (!video_id.is_empty()).then(|| video_id.to_string());
            load_meta_details_for_video(&runtime, id, Some(media_type), video_id);
        }
    });

    ui.on_remove_continue_watching({
        let runtime = runtime.clone();
        move |id| {
            let rt = runtime.clone();
            let id = id.to_string();
            tokio::spawn(async move {
                rt.dispatch(RuntimeAction {
                    field: None,
                    action: Action::Ctx(ActionCtx::RewindLibraryItem(id.clone())),
                });
                rt.dispatch(RuntimeAction {
                    field: None,
                    action: Action::Ctx(ActionCtx::DismissNotificationItem(id)),
                });
            });
        }
    });

    ui.on_board_see_all_continue_watching({
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.invoke_tab_changed(2);
            }
        }
    });

    ui.on_board_see_all_clicked({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move |catalog_index| {
            let Ok(catalog_index) = usize::try_from(catalog_index) else {
                return;
            };
            let request = runtime.model().ok().and_then(|model| {
                if catalog_index == crate::home_catalogs::PREMIERES_CATALOG {
                    Some(crate::home_catalogs::premiere_request(
                        &model.ctx.profile.addons,
                        crate::config::with_config(|config| config.children_recommendations),
                    ))
                } else if let Some((genre, _)) = genre_for_see_all(catalog_index) {
                    Some(crate::home_catalogs::fallback_request(
                        "movie",
                        Some(genre.as_str()),
                        &model.ctx.profile.addons,
                    ))
                } else if let Some((genre, _)) = series_genre_for_see_all(catalog_index) {
                    let mut request = crate::home_catalogs::fallback_request(
                        "series",
                        Some(genre.as_str()),
                        &model.ctx.profile.addons,
                    );
                    request.path.id = "imdbRating".into();
                    Some(request)
                } else if matches!(
                    catalog_index,
                    FEATURED_MOVIES_CATALOG | FEATURED_SERIES_CATALOG
                ) {
                    let pool_index = usize::from(catalog_index == FEATURED_SERIES_CATALOG);
                    model
                        .board
                        .catalogs
                        .get(pool_index)
                        .and_then(|catalog| catalog.first())
                        .map(|page| page.request.clone())
                } else {
                    None
                }
            });
            let Some(request) = request else {
                tracing::warn!(catalog_index, "cannot navigate to a missing Board catalog");
                return;
            };
            if let Some(ui) = ui_weak.upgrade() {
                super::discover::clear_sync_state();
                ui.set_discover_has_next_page(false);
                ui.set_discover_scroll_y(0.0);
            }
            runtime.dispatch(RuntimeAction {
                field: None,
                action: Action::Load(ActionLoad::CatalogWithFilters(Some(
                    stremio_core::models::catalog_with_filters::Selected { request },
                ))),
            });
            if let Some(ui) = ui_weak.upgrade() {
                ui.invoke_tab_changed(1);
            }
        }
    });

    ui.on_board_play_clicked({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        let navigation = navigation.clone();
        move |id, clicked_video_id| {
            let id = id.to_string();
            // Extract needed data while holding the model read lock, then drop
            // the lock before dispatching (which acquires a write lock).
            let play_info = runtime.model().ok().and_then(|model| {
                model
                    .continue_watching_preview
                    .items
                    .iter()
                    .find(|i| i.library_item.id == id)
                    .map(|item| {
                        let video_id = if clicked_video_id.is_empty() {
                            item.library_item.state.video_id.as_deref()
                        } else {
                            Some(clicked_video_id.as_str())
                        };
                        let saved_stream = video_id.and_then(|video_id| {
                                model.ctx.streams.items.get(&StreamsItemKey {
                                    meta_id: item.library_item.id.clone(),
                                    video_id: video_id.to_owned(),
                                })
                            })
                            .cloned();
                        (
                            item.library_item.r#type.clone(),
                            video_id.map(String::from),
                            saved_stream,
                        )
                    })
            });
            // Read lock is now dropped — safe to dispatch and navigate.
            if let Some((_media_type, _video_id, Some(saved_stream))) = play_info.as_ref() {
                if let Some(ui) = ui_weak.upgrade() {
                    crate::deep_link::open_saved_stream(
                        &ui,
                        &runtime,
                        &navigation,
                        saved_stream.clone(),
                    );
                }
                return;
            }
            if let Some(ui) = ui_weak.upgrade() {
                if let Some((media_type, Some(video_id), _)) = play_info.as_ref()
                    && media_type == "series"
                {
                    super::details::open_episode_details(&ui, &runtime, &navigation, &id, video_id);
                } else {
                    if let Some((media_type, video_id, _)) = play_info {
                        load_meta_details_for_video(&runtime, id.clone(), Some(media_type), video_id);
                    }
                    open_details_route(&ui, &runtime, &navigation, &id);
                }
            }
        }
    });

    ui.on_board_dismiss_server_warning({
        let ui_weak = ui_weak.clone();
        move || {
            if let Err(error) = open::that("https://www.stremio.com/download-service") {
                tracing::warn!(%error, "could not open the streaming-service download page");
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_board_show_server_warning(false);
            }
        }
    });

    ui.on_board_reload_server({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move || {
            let dismissed_until = chrono::Utc::now()
                .checked_add_months(chrono::Months::new(1))
                .unwrap_or_else(chrono::Utc::now);
            crate::models::settings::update_profile_settings(&runtime, |settings| {
                settings.streaming_server_warning_dismissed = Some(dismissed_until);
            });
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_board_show_server_warning(false);
            }
        }
    });

    ui.on_board_open_server_settings({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move || {
            let dismissed_until = chrono::Utc::now()
                .checked_add_months(chrono::Months::new(600))
                .unwrap_or_else(chrono::Utc::now);
            crate::models::settings::update_profile_settings(&runtime, |settings| {
                settings.streaming_server_warning_dismissed = Some(dismissed_until);
            });
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_board_show_server_warning(false);
            }
        }
    });
}

#[tracing::instrument(skip_all)]
#[cfg_attr(feature = "profiling", hotpath::measure)]
pub fn sync(
    ui: &MainWindow,
    continue_watching: &ContinueWatchingPreview,
    board: &CatalogsWithExtra,
    addons: &[Descriptor],
    _ui_weak: &slint::Weak<MainWindow>,
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
) {
    if let Ok(model) = runtime.model() {
        let show_warning = model
            .ctx
            .profile
            .settings
            .streaming_server_warning_dismissed
            .is_none_or(|dismissed_until| dismissed_until < chrono::Utc::now())
            && matches!(
                &model.streaming_server.settings,
                stremio_core::models::common::Loadable::Err(_)
            );
        ui.set_board_show_server_warning(show_warning);
    }

    let children = crate::config::with_config(|c| c.children_recommendations);
    let movie_genres = crate::home_catalogs::movie_genres();
    let series_genres = if children {
        Vec::new()
    } else {
        crate::home_catalogs::series_genres()
    };
    let mut fingerprint = Fingerprint::new();
    fingerprint.bool(children);
    for (genre, _) in &movie_genres {
        fingerprint.str(genre);
    }
    fingerprint.str("|series");
    for (genre, _) in &series_genres {
        fingerprint.str(genre);
    }
    for item in &continue_watching.items {
        let library_item = &item.library_item;
        fingerprint.str(&library_item.id);
        fingerprint.str(&library_item.r#type);
        fingerprint.optional_str(library_item.state.video_id.as_deref());
        fingerprint.optional_str(library_item.behavior_hints.default_video_id.as_deref());
        fingerprint.str(&library_item.name);
        fingerprint.optional_str(library_item.poster.as_ref().map(Url::as_str));
        fingerprint.u64(library_item.mtime.timestamp_millis() as u64);
        fingerprint.u64(library_item.progress().to_bits());
        fingerprint.usize(item.notifications);
    }
    for addon in addons {
        fingerprint.str(addon.transport_url.as_str());
        for catalog in &addon.manifest.catalogs {
            fingerprint.str(&catalog.id);
            fingerprint.str(&catalog.r#type);
            fingerprint.optional_str(catalog.name.as_deref());
        }
    }
    fingerprint_catalog_projection(&mut fingerprint, board);
    // Every movie in the shared pool can enter one of the ranked genre rows.
    // The generic projection fingerprints only the first ten source items.
    for page in board.catalogs.iter().flatten() {
        if let Some(Loadable::Ready(items)) = &page.content {
            for item in items {
                fingerprint.str(&item.id);
                fingerprint.str(&item.name);
                fingerprint.optional_str(item.poster.as_ref().map(Url::as_str));
                for link in &item.links {
                    fingerprint.str(&link.category);
                    fingerprint.str(&link.name);
                }
            }
        }
    }
    if !sync_fingerprint_changed(&LAST_SYNC_STATE, fingerprint.finish()) {
        crate::localized_titles::hydrate_visible(ui, addons);
        return;
    }

    // 1. Sync Continue Watching
    let continue_watching_items: Vec<MediaCardItem> = {
        let _span = tracing::info_span!("sync_continue_watching").entered();
        let saved_stream_keys = runtime
            .model()
            .ok()
            .map(|model| {
                model
                    .ctx
                    .streams
                    .items
                    .keys()
                    .cloned()
                    .collect::<std::collections::HashSet<_>>()
            })
            .unwrap_or_default();
        let children_ids = crate::home_catalogs::known_children_ids(board);
        let mut items = Vec::with_capacity(continue_watching.items.len());
        let mut recent: Vec<_> = continue_watching.items.iter().collect();
        recent.sort_by_key(|item| Reverse(item.library_item.mtime));
        for item in recent {
            let library_item = &item.library_item;
            if children && !children_ids.contains(&library_item.id) {
                continue;
            }
            if !matches!(library_item.r#type.as_str(), "movie" | "series")
                || ["kitsu:", "mal:", "anilist:"]
                    .iter()
                    .any(|prefix| library_item.id.starts_with(prefix))
            {
                continue;
            }
            let prog = library_item.progress();
            let video_id = library_details_video_id(
                library_item.state.video_id.as_deref(),
                library_item.state.time_offset,
                library_item.behavior_hints.default_video_id.as_deref(),
                false,
            );
            items.push(MediaCardItem {
                id: library_item.id.as_str().into(),
                media_type: library_item.r#type.as_str().into(),
                video_id: video_id.unwrap_or_default().into(),
                title: crate::localized_titles::display(&library_item.id, &library_item.name)
                    .into(),
                poster_url: library_item
                    .poster
                    .as_ref()
                    .map(Url::as_str)
                    .unwrap_or_default()
                    .into(),
                poster: crate::image_cache::get_cached_image(&library_item.poster),
                description: library_item.r#type.as_str().into(),
                imdb_rating: "".into(),
                rt_rating: "".into(),
                metacritic_rating: "".into(),
                show_checkmark: false,
                show_progress: prog > 0.0,
                progress_value: (prog / 100.0).clamp(0.0, 1.0) as f32,
                new_videos: i32::try_from(item.notifications.min(99)).unwrap_or(99),
                can_play: video_id.or(library_item.state.video_id.as_deref())
                    .is_some_and(|video_id| {
                        saved_stream_keys.contains(&StreamsItemKey {
                            meta_id: library_item.id.clone(),
                            video_id: video_id.to_owned(),
                        })
                    }),
            });
        }
        items
    };
    let has_continue_watching = !continue_watching_items.is_empty();
    let continue_watching_model =
        slint::ModelRc::new(slint::VecModel::from(continue_watching_items));
    ui.set_board_continue_watching(continue_watching_model.clone());

    // 2. Sync Board Sections
    let board_sections = {
        let _span = tracing::info_span!("sync_board_sections").entered();
        let mut board_sections = Vec::with_capacity(16);
        if has_continue_watching {
            board_sections.push(BoardSection {
                catalog_index: -1,
                items: continue_watching_model,
                is_continue_watching: true,
                poster_shape: "poster".into(),
                ..Default::default()
            });
        }
        let movie_pool = board.catalogs.first();
        let series_pool = board.catalogs.get(1);
        for (pool, index, kind, title) in [
            (movie_pool, FEATURED_MOVIES_CATALOG, "movie", "Filmy"),
            (series_pool, FEATURED_SERIES_CATALOG, "series", "Seriale"),
        ] {
            if let Some(pool) = pool {
                let section = project_home_catalog(pool, index, title, |items| {
                    items.retain(|item| crate::home_catalogs::recommendable(item, kind));
                })
                .unwrap_or_else(|| BoardSection {
                    title: title.into(),
                    catalog_index: index as i32,
                    error_message: "Brak propozycji.".into(),
                    ..Default::default()
                });
                board_sections.push(section);
            }
        }
        if let Some(section) = board
            .catalogs
            .get(crate::home_catalogs::PREMIERES_CATALOG)
            .and_then(|pool| {
                project_home_catalog(
                    pool,
                    crate::home_catalogs::PREMIERES_CATALOG,
                    crate::home_catalogs::PREMIERES_TITLE,
                    |items| *items = crate::home_catalogs::recent_premieres(items),
                )
            })
        {
            board_sections.push(section);
        }
        for (pool, kind, group_title, genres, see_all_index) in [
            (
                movie_pool,
                "movie",
                "Filmy według gatunku",
                movie_genres,
                genre_see_all_index as fn(usize) -> usize,
            ),
            (
                series_pool,
                "series",
                "Seriale według gatunku",
                series_genres,
                series_genre_see_all_index,
            ),
        ] {
            let Some(pool) = pool else { continue };
            if pool
                .first()
                .is_some_and(|page| matches!(&page.content, Some(Loadable::Err(_))))
            {
                continue;
            }
            let mut first = true;
            for (slot, (genre, title)) in genres.iter().enumerate() {
                if let Some(mut section) =
                    project_home_catalog(pool, see_all_index(slot), title, |items| {
                        *items = crate::home_catalogs::ranked_titles(items, kind, genre);
                    })
                {
                    section.genre_row = true;
                    if first {
                        section.group_title = group_title.into();
                        first = false;
                    }
                    board_sections.push(section);
                }
            }
        }
        board_sections
    };

    // Update rows in-place when the section count is stable so the ListView
    // keeps its current viewport-y. A full model replacement resets scroll
    // position, which causes a visible snap-back during lazy catalog loading.
    // Per-section fingerprints skip set_row_data for unchanged rows, avoiding
    // Slint re-instantiating all cards in rows whose data didn't change.
    let existing = ui.get_board_sections();
    let mut cached_fps = SECTION_FINGERPRINTS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if existing.row_count() == board_sections.len() {
        for (index, section) in board_sections.into_iter().enumerate() {
            let fp = section_data_fingerprint(&section);
            if cached_fps.get(index) != Some(&fp) {
                existing.set_row_data(index, section);
                if index < cached_fps.len() {
                    cached_fps[index] = fp;
                } else {
                    cached_fps.push(fp);
                }
            }
        }
    } else {
        *cached_fps = board_sections
            .iter()
            .map(section_data_fingerprint)
            .collect();
        let sections_model = slint::VecModel::from(board_sections);
        ui.set_board_sections(slint::ModelRc::new(sections_model));
    }
    crate::localized_titles::hydrate_visible(ui, addons);
    crate::ratings::enrich_board_posters(ui.as_weak());
}

fn project_home_catalog(
    pool: &Catalog<MetaItemPreview>,
    index: usize,
    title: &str,
    mut prepare: impl FnMut(&mut Vec<MetaItemPreview>),
) -> Option<BoardSection> {
    let mut catalog = pool.clone();
    for page in &mut catalog {
        if let Some(Loadable::Ready(items)) = &mut page.content {
            prepare(items);
        }
    }
    let mut section = project_catalog_section(index, &catalog, title)?;
    section.title = title.into();
    Some(section)
}

fn genre_see_all_index(slot: usize) -> usize {
    const RESERVED: [usize; 4] = [0, 1, 3, 6];
    if let Some(index) = RESERVED.get(slot) {
        return *index;
    }
    let mut left = slot - RESERVED.len();
    let mut candidate = 5;
    loop {
        if candidate != 2 && candidate != 4 && !RESERVED.contains(&candidate) {
            if left == 0 {
                return candidate;
            }
            left -= 1;
        }
        candidate += 1;
    }
}

fn genre_for_see_all(catalog_index: usize) -> Option<(String, String)> {
    crate::home_catalogs::movie_genres()
        .into_iter()
        .enumerate()
        .find(|(slot, _)| genre_see_all_index(*slot) == catalog_index)
        .map(|(_, (id, title))| (id.to_owned(), title))
}

fn series_genre_see_all_index(slot: usize) -> usize {
    // Premieres use catalog 2. The untouched popular-series row uses 4.
    // Movie genre slots use 0, 1, 3, 5, 6 and 7, so series genres start at 8.
    8 + slot
}

fn series_genre_for_see_all(catalog_index: usize) -> Option<(String, String)> {
    if crate::config::with_config(|config| config.children_recommendations) {
        return None;
    }
    crate::home_catalogs::series_genres()
        .into_iter()
        .enumerate()
        .find(|(slot, _)| series_genre_see_all_index(*slot) == catalog_index)
        .map(|(_, (id, title))| (id.to_owned(), title))
}

#[cfg(test)]
mod see_all_tests {
    use super::{
        FEATURED_MOVIES_CATALOG, FEATURED_SERIES_CATALOG, genre_see_all_index,
        series_genre_see_all_index,
    };

    #[test]
    fn see_all_indexes_skip_featured_rows_and_premieres_and_stay_unique() {
        let movies: Vec<_> = (0..6).map(genre_see_all_index).collect();
        let series: Vec<_> = (0..6).map(series_genre_see_all_index).collect();
        assert_eq!(&movies[..4], &[0, 1, 3, 6]);
        assert!(!movies.contains(&2) && !series.contains(&2));
        let mut all = movies;
        all.extend(series);
        all.extend([FEATURED_MOVIES_CATALOG, FEATURED_SERIES_CATALOG]);
        let mut unique = all.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), all.len());
    }
}

fn section_data_fingerprint(section: &BoardSection) -> SyncFingerprint {
    let mut fp = Fingerprint::new();
    fp.str(section.title.as_str());
    fp.u64(section.catalog_index as u64);
    fp.bool(section.loading);
    fp.str(section.error_message.as_str());
    fp.bool(section.is_continue_watching);
    fp.str(section.poster_shape.as_str());
    fp.bool(section.genre_row);
    fp.str(section.group_title.as_str());
    let items = &section.items;
    fp.usize(items.row_count());
    for i in 0..items.row_count() {
        if let Some(item) = items.row_data(i) {
            fp.str(item.id.as_str());
            fp.str(item.media_type.as_str());
            fp.str(item.video_id.as_str());
            fp.str(item.title.as_str());
            fp.str(item.poster_url.as_str());
            fp.bool(item.show_progress);
            fp.u64(u64::from(item.progress_value.to_bits()));
            fp.usize(item.new_videos.max(0) as usize);
        }
    }
    fp.finish()
}
