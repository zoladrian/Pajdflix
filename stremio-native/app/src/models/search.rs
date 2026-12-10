use crate::models::details::{load_meta_details_for_video, open_details_route};
use crate::models::{
    CatalogScope, Fingerprint, SyncFingerprint, catalog_name_index, fingerprint_catalog_projection,
    project_catalog_section, queue_visible_catalog, spawn_catalog_visibility_loader,
    sync_fingerprint_changed,
};
use crate::{
    AppModel, AppModelField, BoardSection, MainWindow, MediaCardItem, NavigationController,
    NavigationIntent, SearchSuggestion,
};
use core_env::DesktopEnv;
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, OnceLock},
};
use stremio_core::{
    constants::CINEMETA_URL,
    models::{
        catalogs_with_extra::{CatalogsWithExtra, Selected},
        common::Loadable,
        local_search::LocalSearch,
    },
    runtime::{
        Runtime, RuntimeAction,
        msg::{Action, ActionCatalogsWithExtra, ActionLoad, ActionSearch},
    },
    types::addon::{Descriptor, ExtraValue},
};

static LAST_LOCAL_SYNC_STATE: OnceLock<Mutex<Option<SyncFingerprint>>> = OnceLock::new();
static LAST_RESULTS_SYNC_STATE: OnceLock<Mutex<Option<SyncFingerprint>>> = OnceLock::new();
const LOCAL_SEARCH_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(250);
// The dependency builds a bounded Levenshtein automaton for each token.
const MAX_LOCAL_SEARCH_TOKEN_BYTES: usize = 64;

fn is_app_link(query: &str) -> bool {
    query.starts_with("magnet:") || query.starts_with("stremio:")
}

fn supports_local_suggestions(query: &str) -> bool {
    !query.is_empty()
        && !is_app_link(query)
        && query
            .split_whitespace()
            .all(|token| token.len() <= MAX_LOCAL_SEARCH_TOKEN_BYTES)
}

#[cfg(test)]
mod tests {
    use super::{keep_current_search, supports_local_suggestions};

    #[test]
    fn repeated_search_keeps_pending_or_visible_results_and_retries_empty_search() {
        assert!(keep_current_search(true, true, false));
        assert!(keep_current_search(true, false, true));
        assert!(!keep_current_search(true, false, false));
        assert!(!keep_current_search(false, true, true));
    }

    #[test]
    fn skips_links_and_overlong_tokens_in_local_suggestions() {
        assert!(supports_local_suggestions("Podziemny krąg"));
        assert!(!supports_local_suggestions(""));
        assert!(!supports_local_suggestions("magnet:?xt=urn:btih:123"));
        assert!(!supports_local_suggestions("stremio://detail/movie/tt0137523"));
        assert!(!supports_local_suggestions(&"x".repeat(512)));
    }
}

pub fn setup(
    ui: &MainWindow,
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
    navigation: &NavigationController,
) {
    let catalog_loader = spawn_catalog_visibility_loader(runtime, CatalogScope::Search);
    let pending_local_search = Arc::new(Mutex::new(None::<tokio::task::JoinHandle<()>>));
    ui.on_search_catalog_visible(move |index| {
        queue_visible_catalog(&catalog_loader, index);
    });

    ui.on_global_search_edited({
        let runtime = runtime.clone();
        let ui_weak = ui.as_weak();
        let pending_local_search = Arc::clone(&pending_local_search);
        move |query| {
            let mut pending = pending_local_search
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(task) = pending.take() {
                task.abort();
            }
            let query = query.trim();
            if !supports_local_suggestions(query) {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_search_suggestions(ModelRc::new(VecModel::from(Vec::new())));
                }
                return;
            }
            let runtime = runtime.clone();
            let query = query.to_owned();
            *pending = Some(tokio::spawn(async move {
                tokio::time::sleep(LOCAL_SEARCH_DEBOUNCE).await;
                runtime.dispatch(RuntimeAction {
                    field: Some(AppModelField::LocalSearch),
                    action: Action::Search(ActionSearch::Search {
                        search_query: query,
                        max_results: 5,
                    }),
                });
            }));
        }
    });

    ui.on_global_search_submitted({
        let runtime = runtime.clone();
        let ui_weak = ui.as_weak();
        let navigation = navigation.clone();
        let pending_local_search = Arc::clone(&pending_local_search);
        move |query| {
            cancel_pending_local_search(&pending_local_search);
            if let Some(ui) = ui_weak.upgrade() {
                submit_search(&ui, &runtime, &navigation, query.as_str());
            }
        }
    });

    ui.on_global_search_suggestion_selected({
        let runtime = runtime.clone();
        let ui_weak = ui.as_weak();
        let navigation = navigation.clone();
        let pending_local_search = Arc::clone(&pending_local_search);
        move |query| {
            cancel_pending_local_search(&pending_local_search);
            if let Some(ui) = ui_weak.upgrade() {
                submit_search(&ui, &runtime, &navigation, query.as_str());
            }
        }
    });

    ui.on_search_item_selected({
        let runtime = runtime.clone();
        let ui_weak = ui.as_weak();
        let navigation = navigation.clone();
        move |id, media_type, video_id| {
            if let Some(ui) = ui_weak.upgrade() {
                let video_id = (!video_id.is_empty()).then_some(video_id);
                open_details(&ui, &runtime, &navigation, id, media_type, video_id);
            }
        }
    });
}

fn cancel_pending_local_search(pending: &Mutex<Option<tokio::task::JoinHandle<()>>>) {
    if let Some(task) = pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .take()
    {
        task.abort();
    }
}

fn submit_search(
    ui: &MainWindow,
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
    navigation: &NavigationController,
    query: &str,
) {
    let query = query.trim().to_owned();
    if query.is_empty() {
        return;
    }

    if is_app_link(&query) {
        crate::deep_link::handle(
            crate::single_instance::AppCommand::Open(query),
            ui,
            runtime,
            navigation,
        );
        return;
    }

    let same_query = runtime.model().is_ok_and(|model| {
        selected_query(&model.search) == Some(query.as_str())
    });
    ui.set_search_query(query.as_str().into());
    ui.set_search_suggestions(ModelRc::new(VecModel::from(Vec::new())));
    navigation.dispatch_and_project(
        ui,
        NavigationIntent::OpenSearch {
            query: query.clone(),
        },
    );
    if keep_current_search(
        same_query,
        ui.get_search_loading(),
        ui.get_search_sections().iter().any(|section| section.items.row_count() > 0),
    ) {
        return;
    }
    ui.set_search_sections(ModelRc::new(VecModel::from(Vec::new())));
    ui.set_search_catalog_count(0);
    ui.set_search_loading(true);
    crate::models::clear_sync_fingerprint(&LAST_RESULTS_SYNC_STATE);
    if same_query {
        runtime.dispatch(RuntimeAction {
            field: Some(AppModelField::Search),
            action: Action::Unload,
        });
    }

    runtime.dispatch(RuntimeAction {
        field: Some(AppModelField::Search),
        action: Action::Load(ActionLoad::CatalogsWithExtra(Selected {
            r#type: None,
            extra: vec![ExtraValue {
                name: "search".to_owned(),
                value: query,
            }],
        })),
    });

    // Start the built-in movie/series results even if several other addons are
    // ahead of them in the visible catalog list.
    let primary_catalogs = runtime.model().map(|model| {
        model.search.catalogs.iter().enumerate().filter_map(|(index, catalog)| {
            let page = catalog.first()?;
            let primary = page.request.base.host_str() == CINEMETA_URL.host_str()
                && matches!(page.request.path.r#type.as_str(), "movie" | "series");
            primary.then_some(index)
        }).collect::<Vec<_>>()
    }).unwrap_or_default();
    for index in primary_catalogs {
        runtime.dispatch(RuntimeAction {
            field: Some(AppModelField::Search),
            action: Action::CatalogsWithExtra(ActionCatalogsWithExtra::LoadRange(index..index)),
        });
    }
}

fn keep_current_search(same_query: bool, loading: bool, has_results: bool) -> bool {
    same_query && (loading || has_results)
}

fn selected_query(search: &CatalogsWithExtra) -> Option<&str> {
    search.selected.as_ref()?.extra.iter()
        .find(|extra| extra.name == "search")
        .map(|extra| extra.value.as_str())
}

fn cached_cards(
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
    query: &str,
) -> Vec<MediaCardItem> {
    // Autocomplete and the title cache lack genre data for the children's filter.
    if crate::config::with_config(|config| config.children_recommendations) {
        return Vec::new();
    }
    let matches = crate::localized_titles::cached_search_matches(query);
    if matches.is_empty() {
        return Vec::new();
    }
    let Ok(model) = runtime.model() else { return Vec::new(); };
    matches.into_iter().filter_map(|(id, title)| {
        let (kind, poster, description) = if let Some(item) = model.ctx.library.items.get(&id) {
            (item.r#type.as_str(), item.poster.as_ref(), "")
        } else {
            let item = model.local_search.current_records.iter().find(|item| item.id == id)?;
            (item.r#type.as_str(), item.poster.as_ref(), item.release_info.as_deref().unwrap_or_default())
        };
        matches!(kind, "movie" | "series").then(|| MediaCardItem {
            id: id.into(),
            title: title.into(),
            media_type: kind.into(),
            poster_url: poster.map(url::Url::as_str).unwrap_or_default().into(),
            description: description.into(),
            ..Default::default()
        })
    }).collect()
}

fn open_details(
    ui: &MainWindow,
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
    navigation: &NavigationController,
    id: slint::SharedString,
    media_type: slint::SharedString,
    video_id: Option<slint::SharedString>,
) {
    let id = id.to_string();
    ui.set_search_suggestions(ModelRc::new(VecModel::from(Vec::new())));
    open_details_route(ui, runtime, navigation, &id);
    load_meta_details_for_video(
        runtime,
        id,
        Some(media_type.to_string()),
        video_id.map(|value| value.to_string()),
    );
}

pub fn sync_local_search(
    ui: &MainWindow,
    local_search: &LocalSearch,
    ui_weak: &slint::Weak<MainWindow>,
) {
    let _span = tracing::info_span!("sync_local_search_suggestions").entered();
    let mut seen_queries = HashSet::with_capacity(local_search.search_results.len());
    let unique_results = local_search
        .search_results
        .iter()
        // Autocomplete records have no genres; full search results do.
        .filter(|_| !crate::config::with_config(|config| config.children_recommendations))
        .filter(|item| crate::models::named_item_is_visible(&item.r#type, &item.name))
        .filter(|item| seen_queries.insert(item.name.as_str()))
        .collect::<Vec<_>>();

    let mut fingerprint = Fingerprint::new();
    fingerprint.bool(crate::config::with_config(|config| config.children_recommendations));
    for item in &unique_results {
        fingerprint.str(&item.id);
        fingerprint.str(&item.r#type);
        fingerprint.str(&item.name);
        fingerprint.optional_str(item.release_info.as_deref());
        fingerprint.optional_str(item.poster.as_ref().map(url::Url::as_str));
    }
    if !sync_fingerprint_changed(&LAST_LOCAL_SYNC_STATE, fingerprint.finish()) {
        return;
    }

    let suggestions = unique_results
        .iter()
        .map(|item| SearchSuggestion {
            id: item.id.as_str().into(),
            media_type: item.r#type.as_str().into(),
            title: crate::localized_titles::display(&item.id, &item.name).into(),
            release_info: item.release_info.as_deref().unwrap_or_default().into(),
            poster_url: item
                .poster
                .as_ref()
                .map(url::Url::as_str)
                .unwrap_or_default()
                .into(),
            poster: crate::image_cache::get_poster_image(&item.poster, ui_weak),
        })
        .collect::<Vec<_>>();
    ui.set_search_suggestions(ModelRc::new(VecModel::from(suggestions)));
}

pub fn sync_results(
    ui: &MainWindow,
    search: &CatalogsWithExtra,
    addons: &[Descriptor],
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
) {
    let Some(query) = selected_query(search) else {
        return;
    };
    if !runtime.model().is_ok_and(|model| selected_query(&model.search) == Some(query)) {
        return;
    }
    let catalog_count = search.catalogs.len();
    let loading = search.catalogs.iter().any(|catalog| {
        catalog.first().is_some_and(|page| matches!(&page.content, Some(Loadable::Loading)))
    });
    let mut cached = cached_cards(runtime, query);

    let mut fingerprint = Fingerprint::new();
    fingerprint.bool(crate::config::with_config(|config| config.children_recommendations));
    fingerprint.usize(catalog_count);
    fingerprint.bool(loading);
    fingerprint.str(query);
    for card in &cached {
        fingerprint.str(card.id.as_str());
        fingerprint.str(card.title.as_str());
    }
    for addon in addons {
        fingerprint.str(addon.transport_url.as_str());
        for catalog in &addon.manifest.catalogs {
            fingerprint.str(&catalog.id);
            fingerprint.str(&catalog.r#type);
            fingerprint.optional_str(catalog.name.as_deref());
        }
    }
    fingerprint_catalog_projection(&mut fingerprint, search);
    if !sync_fingerprint_changed(&LAST_RESULTS_SYNC_STATE, fingerprint.finish()) {
        crate::localized_titles::hydrate_visible(ui, addons);
        return;
    }

    ui.set_search_catalog_count(i32::try_from(catalog_count).unwrap_or(i32::MAX));
    ui.set_search_loading(loading);

    let mut sections = Vec::with_capacity(search.catalogs.len());
    {
        let _span = tracing::info_span!("map_search_sections").entered();
        let catalog_names = catalog_name_index(addons);
        for (catalog_index, catalog) in search.catalogs.iter().enumerate() {
            let Some(page) = catalog.first() else {
                continue;
            };
            let catalog_name = catalog_names
                .get(&(
                    page.request.base.as_str(),
                    page.request.path.id.as_str(),
                    page.request.path.r#type.as_str(),
                ))
                .copied()
                .unwrap_or(page.request.path.id.as_str());
            if let Some(section) = project_catalog_section(catalog_index, catalog, catalog_name) {
                sections.push(section);
            }
        }
    }

    // Show cards that are ready ahead of provider placeholders and errors.
    sections.sort_by_key(|section| match (section.items.row_count() > 0, section.loading) {
        (true, _) => 0,
        (false, true) => 1,
        (false, false) => 2,
    });
    let online_ids = sections.iter().flat_map(|section| section.items.iter())
        .map(|item| item.id).collect::<HashSet<_>>();
    cached.retain(|item| !online_ids.contains(&item.id));
    if !cached.is_empty() {
        sections.insert(0, BoardSection {
            title: "Wyniki z pamięci".into(),
            catalog_index: -1,
            poster_shape: "poster".into(),
            items: ModelRc::new(VecModel::from(cached)),
            ..Default::default()
        });
    }

    // Update rows in-place when the section count is stable so the ListView
    // keeps its current viewport-y. A full model replacement resets scroll
    // position, which causes a visible snap-back during lazy catalog loading.
    let existing = ui.get_search_sections();
    if existing.row_count() == sections.len() {
        for (index, section) in sections.into_iter().enumerate() {
            existing.set_row_data(index, section);
        }
    } else {
        ui.set_search_sections(ModelRc::new(VecModel::from(sections)));
    }
    crate::localized_titles::hydrate_visible(ui, addons);
}
