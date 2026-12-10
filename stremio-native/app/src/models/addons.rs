use crate::models::pagination::{PaginationIdentity, PaginationScope, gate as pagination_gate};
use crate::models::{Fingerprint, SyncFingerprint, sync_fingerprint_changed};
use crate::{
    AddonItem, AppModel, AppModelField, MainWindow, NavigationController, NavigationIntent,
};
use core_env::DesktopEnv;
use slint::ComponentHandle;
use std::{
    collections::HashSet,
    sync::{Arc, Mutex, OnceLock},
};
use stremio_core::{
    constants::PROFILE_STORAGE_KEY,
    models::{
        addon_details::{AddonDetails, Selected as AddonDetailsSelected},
        catalog_with_filters::CatalogWithFilters,
        common::Loadable,
    },
    runtime::{
        Env, Runtime, RuntimeAction,
        msg::{Action, ActionCatalogWithFilters, ActionCtx, ActionLoad},
    },
    types::{
        addon::Descriptor,
        api::{APIRequest, APIResult, SuccessResponse, fetch_api},
    },
};
use url::Url;

static LAST_SYNC_STATE: OnceLock<Mutex<Option<SyncFingerprint>>> = OnceLock::new();
static PENDING_ADDON_ORDER: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
static ADDON_REORDER_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
const ADDON_ORDER_STORAGE_KEY: &str = "stremio-native-addon-order";
// Verified with a real Polish subtitle download for tt0078748. No account/key.
const POLISH_ENGLISH_SUBTITLES: &str = "https://subsense.nepiraw.com/%7B%22languages%22%3A%5B%22pol%22%2C%22eng%22%5D%2C%22maxSubtitles%22%3A3%7D/manifest.json";

/// Defaults for new and existing profiles; configured installations are preserved.
const ADDITIONAL_STREAM_ADDONS: &[(&str, &str)] = &[
    ("https://torrentsdb.com/manifest.json", "com.torrentsdb.addon"),
    ("https://comet.feels.legal/manifest.json", "stremio.comet.fast"),
    ("https://peerflix.mov/manifest.json", "com.keopps.peerflix"),
    ("https://mediafusion.elfhosted.com/manifest.json", "stremio.addons.mediafusion|elfhosted"),
    ("https://magnetio.peterdsp.dev/manifest.json", "com.magnetio.addon"),
    ("https://torrentclaw.com/api/stremio/manifest.json", "com.torrentclaw.addon"),
    // Public P2P configuration, without any service token.
    ("https://stremthru.elfhosted.com/stremio/torz/eyJzdG9yZXMiOlt7ImMiOiJwMnAiLCJ0IjoiIn1dfQ/manifest.json", "com.elfhosted.stremthru.torz"),
];
const DEFAULT_ADDONS: &[&str] = &[
    "https://torrentio.strem.fun/manifest.json",
    "https://cinema.debrid.in/manifest.json",
    POLISH_ENGLISH_SUBTITLES,
];

pub fn install_default_addons(runtime: Arc<Runtime<DesktopEnv, AppModel>>) {
    let installed = runtime.model().ok().map(|model| {
        model
            .ctx
            .profile
            .addons
            .iter()
            .flat_map(|addon| {
                [
                    addon.transport_url.as_str().to_owned(),
                    addon.manifest.id.clone(),
                ]
            })
            .collect::<HashSet<_>>()
    });
    let Some(installed) = installed else {
        return;
    };
    let missing = DEFAULT_ADDONS
        .iter()
        .copied()
        .chain(ADDITIONAL_STREAM_ADDONS.iter()
            .filter(|(_, id)| !installed.iter().any(|existing| crate::addon_policy::same_addon_family(existing, id)))
            .map(|(url, _)| *url))
        .filter(|url| !installed.contains(*url))
        .filter(|url| {
            *url != POLISH_ENGLISH_SUBTITLES || !installed.contains("com.subsense.nepiraw")
        })
        .map(str::to_owned)
        .collect::<Vec<_>>();
    if missing.is_empty() {
        return;
    }
    tokio::spawn(async move {
        for manifest_url in missing {
            let Ok(url) = Url::parse(&manifest_url) else {
                continue;
            };
            let request = http::Request::get(url.as_str())
                .body(())
                .expect("request builder failed");
            let response = tokio::time::timeout(
                std::time::Duration::from_secs(8),
                DesktopEnv::fetch::<(), stremio_core::types::addon::Manifest>(request),
            )
            .await;
            let manifest = match response {
                Ok(Ok(manifest)) => Some(manifest),
                error => {
                    tracing::warn!(?error, %manifest_url, "default addon was not installed");
                    None
                }
            };
            match manifest {
                Some(manifest) => {
                    if manifest.behavior_hints.configuration_required {
                        tracing::warn!(addon_id = %manifest.id, "default addon requires configuration");
                        continue;
                    }
                    if runtime.model().ok().is_some_and(|model| {
                        model.ctx.profile.addons.iter().any(|addon| {
                            crate::addon_policy::same_addon_family(&addon.manifest.id, &manifest.id)
                                || addon.transport_url == url
                        })
                    }) {
                        continue;
                    }
                    if let Some((_, expected_id)) = ADDITIONAL_STREAM_ADDONS
                        .iter()
                        .find(|(url, _)| *url == manifest_url)
                        && manifest.id != *expected_id
                    {
                        tracing::warn!(%manifest_url, "unexpected stream addon identity");
                        continue;
                    }
                    if manifest_url == POLISH_ENGLISH_SUBTITLES {
                        if manifest.id != "com.subsense.nepiraw" {
                            tracing::warn!(
                                "unexpected subtitle addon identity; skipping default installation"
                            );
                            continue;
                        }
                        if let Err(error) = verify_polish_subtitles().await {
                            tracing::warn!(%error, "Polish subtitle provider failed playback preflight; not installing");
                            continue;
                        }
                    }
                    runtime.dispatch(RuntimeAction {
                        field: None,
                        action: Action::Ctx(ActionCtx::InstallAddon(Descriptor {
                            manifest,
                            transport_url: url,
                            flags: Default::default(),
                        })),
                    });
                }
                None => {}
            }
        }
    });
}

/// Install only after a real Polish subtitle can be fetched, not just a manifest.
async fn verify_polish_subtitles() -> anyhow::Result<()> {
    let base = POLISH_ENGLISH_SUBTITLES
        .strip_suffix("manifest.json")
        .unwrap();
    let request = http::Request::get(format!("{base}subtitles/movie/tt0078748.json")).body(())?;
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        DesktopEnv::fetch::<(), serde_json::Value>(request),
    )
    .await
    .map_err(|_| anyhow::anyhow!("subtitle provider preflight timed out"))?
    .map_err(|_| anyhow::anyhow!("subtitle provider search failed"))?;
    let url = response
        .get("subtitles")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .find(|subtitle| {
            subtitle
                .get("lang")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|lang| crate::subtitle_policy::language_key(lang) == "pol")
        })
        .and_then(|subtitle| subtitle.get("url"))
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| {
            anyhow::anyhow!("provider returned no Polish subtitle for validation title")
        })?;
    let sample = crate::subtitle_download::local_source(
        url,
        &crate::paths::get().root().join("cache/subtitles"),
    )
    .await?;
    anyhow::ensure!(sample.replacements == 0, "provider returned damaged Polish subtitles");
    Ok(())
}

fn move_item<T>(items: &mut Vec<T>, from: i32, to: i32) -> bool {
    let (Ok(from), Ok(to)) = (usize::try_from(from), usize::try_from(to)) else {
        return false;
    };
    if from == to || from >= items.len() || to >= items.len() {
        return false;
    }
    let item = items.remove(from);
    items.insert(to, item);
    true
}

fn apply_transport_order(addons: &mut [Descriptor], order: &[String]) -> bool {
    if addons.len() != order.len() {
        return false;
    }
    let ranks = order
        .iter()
        .enumerate()
        .map(|(index, transport_url)| (transport_url.as_str(), index))
        .collect::<std::collections::HashMap<_, _>>();
    if addons
        .iter()
        .any(|addon| !ranks.contains_key(addon.transport_url.as_str()))
    {
        return false;
    }
    addons.sort_by_key(|addon| ranks[addon.transport_url.as_str()]);
    true
}

fn ordered_installed(addons: &[Descriptor]) -> Vec<Descriptor> {
    let mut ordered = addons.to_vec();
    let pending = PENDING_ADDON_ORDER
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    apply_transport_order(&mut ordered, &pending);
    ordered
}

fn hash_addon(fingerprint: &mut Fingerprint, descriptor: &Descriptor, installed: bool) {
    fingerprint.bool(installed);
    fingerprint.str(&descriptor.manifest.id);
    fingerprint.str(&descriptor.manifest.name);
    fingerprint.u64(descriptor.manifest.version.major);
    fingerprint.u64(descriptor.manifest.version.minor);
    fingerprint.u64(descriptor.manifest.version.patch);
    fingerprint.str(descriptor.manifest.version.pre.as_str());
    fingerprint.str(descriptor.manifest.version.build.as_str());
    fingerprint.optional_str(descriptor.manifest.description.as_deref());
    fingerprint.optional_str(descriptor.manifest.logo.as_ref().map(Url::as_str));
    fingerprint.optional_str(descriptor.manifest.background.as_ref().map(Url::as_str));
    fingerprint.str(descriptor.transport_url.as_str());
    for addon_type in &descriptor.manifest.types {
        fingerprint.str(addon_type);
    }
    fingerprint.bool(descriptor.manifest.behavior_hints.configurable);
    fingerprint.bool(descriptor.manifest.behavior_hints.configuration_required);
    fingerprint.bool(descriptor.manifest.behavior_hints.adult);
    fingerprint.bool(descriptor.manifest.behavior_hints.p2p);
}

fn addon_types_label(descriptor: &Descriptor) -> String {
    let types = &descriptor.manifest.types;
    match types.as_slice() {
        [] => "Other".to_owned(),
        [only] => title_case_type(only),
        many => {
            let labels = many
                .iter()
                .map(|value| title_case_type(value))
                .collect::<Vec<_>>();
            format!(
                "{} i {}",
                labels[..labels.len() - 1].join(", "),
                labels.last().unwrap()
            )
        }
    }
}

fn title_case_type(value: &str) -> String {
    match value {
        "movie" => "Film".to_owned(),
        "series" => "Serial".to_owned(),
        "channel" | "tv" => "Kanał TV".to_owned(),
        "anime" => "Anime".to_owned(),
        "other" => "Inne".to_owned(),
        other => {
            let mut result = other.to_owned();
            if let Some(first) = result.get_mut(0..1) {
                first.make_ascii_uppercase();
            }
            result
        }
    }
}

fn project_addon(
    descriptor: &Descriptor,
    installed: bool,
    ui_weak: &slint::Weak<MainWindow>,
) -> AddonItem {
    let supports = |kind: &str| {
        descriptor
            .manifest
            .types
            .iter()
            .any(|value| value.eq_ignore_ascii_case(kind))
    };
    AddonItem {
        id: descriptor.manifest.id.as_str().into(),
        name: descriptor.manifest.name.as_str().into(),
        version: format!("v.{}", descriptor.manifest.version).into(),
        description: descriptor
            .manifest
            .description
            .clone()
            .unwrap_or_default()
            .into(),
        logo_url: descriptor
            .manifest
            .logo
            .as_ref()
            .map(Url::as_str)
            .unwrap_or_default()
            .into(),
        logo: crate::image_cache::get_poster_image(&descriptor.manifest.logo, ui_weak),
        is_installed: installed,
        transport_url: descriptor.transport_url.as_str().into(),
        configuration_url: descriptor
            .transport_url
            .as_str()
            .replace("manifest.json", "configure")
            .into(),
        types_label: addon_types_label(descriptor).into(),
        configurable: descriptor.manifest.behavior_hints.configurable,
        configuration_required: descriptor.manifest.behavior_hints.configuration_required,
        supports_movie: supports("movie"),
        supports_series: supports("series"),
        supports_anime: supports("anime"),
        supports_tv: supports("channel") || supports("tv"),
        background_url: descriptor
            .manifest
            .background
            .as_ref()
            .map(Url::as_str)
            .unwrap_or_default()
            .into(),
        background_image: crate::image_cache::get_poster_image(
            &descriptor.manifest.background,
            ui_weak,
        ),
        adult: descriptor.manifest.behavior_hints.adult,
        p2p: descriptor.manifest.behavior_hints.p2p,
    }
}

pub fn setup(
    ui: &MainWindow,
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
    navigation: &NavigationController,
) {
    let ui_weak = ui.as_weak();

    {
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        tokio::spawn(async move {
            let Ok(Some(order)) =
                DesktopEnv::get_storage::<Vec<String>>(ADDON_ORDER_STORAGE_KEY).await
            else {
                return;
            };
            *PENDING_ADDON_ORDER
                .get_or_init(|| Mutex::new(Vec::new()))
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = order;

            let Some((remote_addons, installed)) = runtime.model().ok().map(|model| {
                (
                    model.remote_addons.clone(),
                    model.ctx.profile.addons.clone(),
                )
            }) else {
                return;
            };
            let ui_weak_for_sync = ui_weak.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = ui_weak.upgrade() {
                    sync(&ui, &remote_addons, &installed, &ui_weak_for_sync, &runtime);
                }
            });
        });
    }

    ui.on_addons_load_next_page({
        let runtime = runtime.clone();
        move || {
            let identity = runtime.model().ok().and_then(|model| {
                model
                    .remote_addons
                    .selectable
                    .next_page
                    .as_ref()
                    .and_then(|next_page| {
                        PaginationIdentity::new(
                            PaginationScope::Addons,
                            model
                                .remote_addons
                                .selected
                                .as_ref()
                                .map(|selected| &selected.request),
                            &next_page.request,
                        )
                    })
            });
            if pagination_gate().try_begin(identity) {
                runtime.dispatch(RuntimeAction {
                    field: Some(AppModelField::RemoteAddons),
                    action: Action::CatalogWithFilters(ActionCatalogWithFilters::LoadNextPage),
                });
            }
        }
    });

    // Install addon callback
    ui.on_install_addon({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move |manifest_url| {
            let trimmed = manifest_url.as_str().trim();
            let normalized = crate::addon_policy::normalize_manifest_address(trimmed);
            let Ok(url) = Url::parse(&normalized) else {
                tracing::error!("addon_install_invalid_url");
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_error_message("Nieprawidłowy adres URL dodatku.".into());
                }
                return;
            };
            let host = url.host_str().unwrap_or_default().to_owned();
            tracing::info!(%host, "addon_install_requested");
            if url.scheme() != "https" && !(url.scheme() == "http" && host == "localhost") {
                tracing::warn!(%host, "addon_install_refused_untrusted_url");
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_error_message("Dodatek można zainstalować tylko z HTTPS.".into());
                }
                return;
            }
            // Prefer the already-loaded catalog descriptor to avoid a second hang-prone fetch.
            if let Ok(model) = runtime.model() {
                let cached = model
                    .remote_addons
                    .catalog
                    .iter()
                    .find_map(|resource| match resource.content.as_ref() {
                        Some(Loadable::Ready(addons)) => {
                            addons.iter().find(|addon| addon.transport_url == url).cloned()
                        }
                        _ => None,
                    })
                    .or_else(|| {
                        model
                            .addon_details
                            .remote_addon
                            .as_ref()
                            .and_then(|remote| match &remote.content {
                                Loadable::Ready(descriptor) if descriptor.transport_url == url => {
                                    Some(descriptor.clone())
                                }
                                _ => None,
                            })
                    });
                if let Some(descriptor) = cached {
                    // Dispatch takes the write lock on the same model.
                    drop(model);
                    if descriptor.manifest.behavior_hints.configuration_required {
                        tracing::warn!(%host, "addon_install_requires_configuration");
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_error_message(
                                "Ten dodatek wymaga najpierw konfiguracji (Configure), potem instalacji z nowego adresu manifestu.".into(),
                            );
                        }
                        return;
                    }
                    tracing::info!(
                        %host,
                        addon_id = %descriptor.manifest.id,
                        "addon_install_from_catalog_cache"
                    );
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_error_message("".into());
                        ui.set_loading(true);
                    }
                    runtime.dispatch(RuntimeAction {
                        field: None,
                        action: Action::Ctx(ActionCtx::InstallAddon(descriptor)),
                    });
                    let ui_weak = ui_weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_loading(false);
                        }
                    });
                    return;
                }
            }
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_error_message("".into());
                ui.set_loading(true);
            }
            let rt = runtime.clone();
            let ui_weak = ui_weak.clone();
            tokio::spawn(async move {
                let request = http::Request::get(url.as_str())
                    .body(())
                    .expect("request builder failed");
                let fetched = tokio::time::timeout(
                    std::time::Duration::from_secs(12),
                    DesktopEnv::fetch::<(), stremio_core::types::addon::Manifest>(request),
                )
                .await;
                let finish = |ui_weak: slint::Weak<MainWindow>, ok: bool, message: String| {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_loading(false);
                            if !ok {
                                ui.set_error_message(message.into());
                            }
                        }
                    });
                };
                match fetched {
                    Ok(Ok(manifest)) => {
                        if manifest.behavior_hints.configuration_required {
                            tracing::warn!(%host, "addon_install_requires_configuration");
                            finish(
                                ui_weak,
                                false,
                                "Ten dodatek wymaga najpierw konfiguracji (Configure), potem instalacji z nowego adresu manifestu.".to_owned(),
                            );
                            return;
                        }
                        tracing::info!(
                            %host,
                            addon_id = %manifest.id,
                            "addon_install_manifest_fetched"
                        );
                        let descriptor = Descriptor {
                            manifest,
                            transport_url: url,
                            flags: Default::default(),
                        };
                        rt.dispatch(RuntimeAction {
                            field: None,
                            action: Action::Ctx(ActionCtx::InstallAddon(descriptor)),
                        });
                        finish(ui_weak, true, String::new());
                    }
                    Ok(Err(error)) => {
                        tracing::error!(%host, "addon_install_manifest_fetch_failed");
                        finish(
                            ui_weak,
                            false,
                            format!("Nie udało się pobrać manifestu dodatku: {error}"),
                        );
                    }
                    Err(_) => {
                        tracing::error!(%host, "addon_install_manifest_timeout");
                        finish(
                            ui_weak,
                            false,
                            "Pobieranie manifestu dodatku przekroczyło 12 s. Sprawdź adres i sieć.".to_owned(),
                        );
                    }
                }
            });
        }
    });

    // Uninstall addon callback
    ui.on_uninstall_addon({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move |transport_url| {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_loading(true);
            }
            let rt = runtime.clone();
            let transport_url = transport_url.to_string();
            tokio::spawn(async move {
                let model = rt.model().expect("model read failed");
                if let Ok(url) = Url::parse(&transport_url)
                    && let Some(descriptor) = model
                        .ctx
                        .profile
                        .addons
                        .iter()
                        .find(|a| a.transport_url == url)
                {
                    let descriptor = descriptor.clone();
                    drop(model);
                    rt.dispatch(RuntimeAction {
                        field: None,
                        action: Action::Ctx(ActionCtx::UninstallAddon(descriptor)),
                    });
                }
            });
        }
    });

    ui.on_reorder_addon({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move |from, to| {
            let Some((mut profile, remote_addons)) = runtime
                .model()
                .ok()
                .map(|model| (model.ctx.profile.clone(), model.remote_addons.clone()))
            else {
                return;
            };

            {
                let mut pending = PENDING_ADDON_ORDER
                    .get_or_init(|| Mutex::new(Vec::new()))
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                apply_transport_order(&mut profile.addons, &pending);
                if !move_item(&mut profile.addons, from, to) {
                    return;
                }
                *pending = profile
                    .addons
                    .iter()
                    .map(|addon| addon.transport_url.to_string())
                    .collect();
            }

            if let Some(ui) = ui_weak.upgrade() {
                sync(&ui, &remote_addons, &profile.addons, &ui_weak, &runtime);
            }

            let runtime = runtime.clone();
            let ui_weak = ui_weak.clone();
            tokio::spawn(async move {
                let _reorder_guard = ADDON_REORDER_LOCK
                    .get_or_init(|| tokio::sync::Mutex::new(()))
                    .lock()
                    .await;

                let order = profile
                    .addons
                    .iter()
                    .map(|addon| addon.transport_url.to_string())
                    .collect::<Vec<_>>();
                if let Err(error) =
                    DesktopEnv::set_storage(ADDON_ORDER_STORAGE_KEY, Some(&order)).await
                {
                    tracing::error!(%error, "failed to persist addon order");
                }

                let Some(auth_key) = profile.auth_key().cloned() else {
                    let stored_profile = DesktopEnv::get_storage::<
                        stremio_core::types::profile::Profile,
                    >(PROFILE_STORAGE_KEY)
                    .await;
                    let mut stored_profile = match stored_profile {
                        Ok(Some(stored_profile)) => stored_profile,
                        Ok(None) => profile,
                        Err(error) => {
                            tracing::error!(%error, "failed to read the local addon profile");
                            return;
                        }
                    };
                    apply_transport_order(&mut stored_profile.addons, &order);
                    if let Err(error) =
                        DesktopEnv::set_storage(PROFILE_STORAGE_KEY, Some(&stored_profile)).await
                    {
                        tracing::error!(%error, "failed to persist the local addon profile");
                    }
                    return;
                };
                let request = APIRequest::AddonCollectionSet {
                    auth_key,
                    addons: profile.addons,
                };
                match fetch_api::<DesktopEnv, _, _, SuccessResponse>(&request).await {
                    Ok(APIResult::Ok(_)) => {
                        runtime.dispatch(RuntimeAction {
                            field: None,
                            action: Action::Ctx(ActionCtx::PullAddonsFromAPI),
                        });
                    }
                    Ok(APIResult::Err(error)) => {
                        tracing::error!(?error, "addon order was rejected by the API");
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_weak.upgrade() {
                                ui.set_error_message(
                                    "Could not sync the new addon order to your account.".into(),
                                );
                            }
                        });
                    }
                    Err(error) => {
                        tracing::error!(%error, "failed to sync addon order");
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_weak.upgrade() {
                                ui.set_error_message(
                                    "Could not sync the new addon order to your account.".into(),
                                );
                            }
                        });
                    }
                }
            });
        }
    });

    ui.on_open_addon_details({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        let navigation = navigation.clone();
        move |transport_url| {
            let Some(transport_url) = Url::parse(transport_url.as_str()).ok() else {
                return;
            };
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_addon_details_loading(true);
                ui.set_addon_details_error("".into());
                navigation.dispatch_and_project(
                    &ui,
                    NavigationIntent::OpenAddonDetails {
                        transport_url: transport_url.to_string(),
                    },
                );
            }
            runtime.dispatch(RuntimeAction {
                field: Some(AppModelField::AddonDetails),
                action: Action::Load(ActionLoad::AddonDetails(AddonDetailsSelected {
                    transport_url,
                })),
            });
        }
    });

    ui.on_close_addon_details({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        let navigation = navigation.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                navigation.dispatch_and_project(&ui, NavigationIntent::Back);
            }
            runtime.dispatch(RuntimeAction {
                field: Some(AppModelField::AddonDetails),
                action: Action::Unload,
            });
        }
    });

    ui.on_configure_addon({
        let ui_weak = ui_weak.clone();
        move |configuration_url| {
            tracing::info!(%configuration_url, "addon_configure_requested");
            let Ok(configuration_url) = Url::parse(configuration_url.as_str()) else {
                tracing::warn!(%configuration_url, "refused invalid addon configuration URL");
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_error_message("Nieprawidłowy adres konfiguracji dodatku.".into());
                }
                return;
            };
            if configuration_url.scheme() != "https"
                && configuration_url.host_str() != Some("localhost")
            {
                tracing::warn!(%configuration_url, "refused untrusted addon configuration URL");
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_error_message("Konfiguracja dodatku tylko przez HTTPS.".into());
                }
                return;
            }
            if let Err(error) = open::that(configuration_url.as_str()) {
                tracing::error!(%error, %configuration_url, "failed to open addon configuration");
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_error_message(
                        format!("Nie udało się otworzyć konfiguracji dodatku: {error}").into(),
                    );
                }
            }
        }
    });

    ui.on_share_addon(|transport_url| {
        match arboard::Clipboard::new()
            .and_then(|mut clipboard| clipboard.set_text(transport_url.to_string()))
        {
            Ok(()) => tracing::info!(%transport_url, "addon link copied to clipboard"),
            Err(error) => tracing::error!(%error, "failed to copy addon link"),
        }
    });

    ui.on_addon_share_social(|platform, transport_url| {
        let base = match platform.as_str() {
            "facebook" => "https://www.facebook.com/sharer/sharer.php",
            "x" => "https://twitter.com/intent/tweet",
            "reddit" => "https://www.reddit.com/submit",
            _ => return,
        };
        let Ok(mut share_url) = Url::parse(base) else {
            return;
        };
        share_url
            .query_pairs_mut()
            .append_pair("url", transport_url.as_str());
        if let Err(error) = open::that(share_url.as_str()) {
            tracing::warn!(%error, %platform, "failed to open addon share URL");
        }
    });

    ui.on_addons_search_changed({
        let runtime = runtime.clone();
        let ui_weak = ui_weak.clone();
        move |_| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let Ok(model) = runtime.model() else {
                return;
            };
            sync(
                &ui,
                &model.remote_addons,
                &model.ctx.profile.addons,
                &ui_weak,
                &runtime,
            );
        }
    });
}

#[tracing::instrument(skip_all)]
pub fn sync_details(ui: &MainWindow, details: &AddonDetails, ui_weak: &slint::Weak<MainWindow>) {
    let _span = tracing::info_span!("addon_details_mapping").entered();
    let mut loading = details.selected.is_some();
    let mut error = String::new();
    let mut descriptor = details.local_addon.as_ref();

    if let Some(remote) = details.remote_addon.as_ref() {
        match &remote.content {
            Loadable::Loading => loading = true,
            Loadable::Ready(remote_descriptor) => {
                loading = false;
                descriptor = Some(remote_descriptor);
            }
            Loadable::Err(load_error) => {
                loading = false;
                if descriptor.is_none() {
                    error = format!("Failed to load addon manifest: {load_error:?}");
                }
            }
        }
    }

    ui.set_addon_details_loading(loading);
    ui.set_addon_details_error(error.into());

    if let Some(descriptor) = descriptor {
        let installed = details.local_addon.is_some();
        ui.set_addon_details_addon(project_addon(descriptor, installed, ui_weak));
        ui.set_addon_details_configurable(descriptor.manifest.behavior_hints.configurable);
        ui.set_addon_details_configuration_required(
            descriptor.manifest.behavior_hints.configuration_required,
        );
    }
}

#[tracing::instrument(skip_all)]
pub fn sync(
    ui: &MainWindow,
    remote_addons: &CatalogWithFilters<Descriptor>,
    installed: &[Descriptor],
    ui_weak: &slint::Weak<MainWindow>,
    _runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
) {
    let installed = ordered_installed(installed);
    let pagination_identity = remote_addons
        .selectable
        .next_page
        .as_ref()
        .and_then(|next_page| {
            PaginationIdentity::new(
                PaginationScope::Addons,
                remote_addons
                    .selected
                    .as_ref()
                    .map(|selected| &selected.request),
                &next_page.request,
            )
        });
    pagination_gate().observe(PaginationScope::Addons, pagination_identity);
    ui.set_addons_has_next_page(pagination_identity.is_some());

    let query = ui.get_addons_search_query().trim().to_lowercase();
    let mut fingerprint = Fingerprint::new();
    fingerprint.str(&query);
    for addon in &installed {
        hash_addon(&mut fingerprint, addon, true);
    }
    for page in &remote_addons.catalog {
        match &page.content {
            Some(Loadable::Ready(items)) => {
                fingerprint.u64(1);
                for addon in items {
                    hash_addon(&mut fingerprint, addon, false);
                }
            }
            _ => fingerprint.u64(0),
        }
    }
    if !sync_fingerprint_changed(&LAST_SYNC_STATE, fingerprint.finish()) {
        return;
    }

    let matches_query = |descriptor: &Descriptor| {
        query.is_empty()
            || descriptor.manifest.name.to_lowercase().contains(&query)
            || descriptor
                .manifest
                .description
                .as_deref()
                .unwrap_or_default()
                .to_lowercase()
                .contains(&query)
    };
    let estimated_count = {
        let _span = tracing::info_span!("filter_addon_catalogs").entered();
        installed.len()
            + remote_addons
                .catalog
                .iter()
                .filter_map(|page| {
                    if let Some(Loadable::Ready(items)) = &page.content {
                        Some(items.len())
                    } else {
                        None
                    }
                })
                .sum::<usize>()
    };

    let slint_addons = {
        let _span = tracing::info_span!("build_addon_items").entered();
        let mut slint_addons = Vec::with_capacity(estimated_count);
        let installed_urls = installed
            .iter()
            .map(|addon| addon.transport_url.as_str())
            .collect::<HashSet<_>>();

        // 1. Add all currently installed addons
        for addon in &installed {
            if matches_query(addon) {
                slint_addons.push(project_addon(addon, true, ui_weak));
            }
        }

        // 2. Add remote/discoverable addons that are not already installed
        for page in &remote_addons.catalog {
            if let Some(Loadable::Ready(items)) = &page.content {
                for addon in items {
                    // Avoid duplicating if already installed
                    if matches_query(addon)
                        && !installed_urls.contains(addon.transport_url.as_str())
                    {
                        slint_addons.push(project_addon(addon, false, ui_weak));
                    }
                }
            }
        }
        slint_addons
    };

    let addons_model = slint::VecModel::from(slint_addons);
    ui.set_addons_list(slint::ModelRc::new(addons_model));
}

#[cfg(test)]
mod tests {
    use super::move_item;

    #[test]
    fn move_item_places_the_source_at_the_requested_index() {
        let mut items = vec!["one", "two", "three", "four"];

        move_item(&mut items, 0, 2);

        assert_eq!(items, vec!["two", "three", "one", "four"]);
    }

    #[test]
    fn move_item_rejects_an_out_of_bounds_target() {
        let mut items = vec![1, 2, 3];

        assert!(!move_item(&mut items, 1, 3));
    }
}
