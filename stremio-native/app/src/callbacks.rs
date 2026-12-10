use crate::{
    MainWindow, NavigationController, NavigationIntent,
    app_model::{AppModel, AppModelField},
    config::AppConfig,
    models,
    mpv_integration::NativePlaybackBridge,
    playback::PlaybackSelections,
};
use core_env::DesktopEnv;
use slint::{ComponentHandle, Model};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};
use stremio_core::{
    models::{
        installed_addons_with_filters::InstalledAddonsRequest,
        library_with_filters::LibraryRequest, library_with_filters::Sort,
    },
    runtime::{
        Runtime, RuntimeAction,
        msg::{Action, ActionLoad},
    },
};

/// Leaving full screen maximizes the window: the 1280x720 preferred size is far
/// too small on the large displays this app runs on.
pub fn set_app_fullscreen(ui: &MainWindow, fullscreen: bool) {
    ui.window().set_fullscreen(fullscreen);
    if !fullscreen {
        ui.window().set_maximized(true);
    }
    ui.set_is_fullscreen(fullscreen);
}

pub fn setup_ui_callbacks(
    ui: &MainWindow,
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
    playback_selections: &Arc<PlaybackSelections>,
    native_playback_bridge: &Option<NativePlaybackBridge>,
    config: &AppConfig,
    navigation: NavigationController,
    download_manager: Arc<crate::downloads::DownloadManager>,
) {
    let ui_weak = ui.as_weak();
    ui.set_detail_quality_range_levels(slint::ModelRc::new(slint::VecModel::from(
        stream_ranking::KNOWN_QUALITY_TABS.iter().map(|&quality| {
            slint::SharedString::from(if quality == "1440p" { "2K" } else { quality })
        }).collect::<Vec<_>>(),
    )));
    // Hook up submodel setup functions
    models::auth::setup(ui, runtime);
    models::board::setup(ui, runtime, &navigation);
    models::calendar::setup(ui, runtime, &navigation);
    models::discover::setup(ui, runtime, &navigation);
    models::events::setup(ui, runtime);
    models::library::setup(ui, runtime, &navigation);
    models::search::setup(ui, runtime, &navigation);
    models::addons::setup(ui, runtime, &navigation);
    crate::community_addons::setup(ui);
    models::details::setup(ui, runtime, &navigation);
    models::settings::setup(ui, runtime, config, native_playback_bridge.as_ref());
    models::onboarding::setup(ui, config);

    ui.on_details_ranking_mode_changed({
        let runtime = runtime.clone();
        let playback_selections = playback_selections.clone();
        let ui_weak = ui_weak.clone();
        move |mode| {
            let mode = match mode.as_str() {
                "Quality" => stream_ranking::RankingMode::Quality,
                "Smallest" => stream_ranking::RankingMode::Smallest,
                "Seeders" => stream_ranking::RankingMode::Seeders,
                "Original" => stream_ranking::RankingMode::Original,
                _ => stream_ranking::RankingMode::Smart,
            };
            playback_selections.set_ranking_mode(mode);
            project_current_streams(&runtime, &playback_selections, &ui_weak);
            persist_profile_setting("stream-ranking-mode", ranking_mode_name(mode));
        }
    });

    ui.on_details_show_filtered_changed({
        let runtime = runtime.clone();
        let playback_selections = playback_selections.clone();
        let ui_weak = ui_weak.clone();
        move |show| {
            playback_selections.set_show_filtered(show);
            project_current_streams(&runtime, &playback_selections, &ui_weak);
            persist_profile_setting("stream-show-filtered", if show { "true" } else { "false" });
        }
    });

    ui.on_details_stream_version_changed({
        let runtime = runtime.clone(); let selections = playback_selections.clone(); let weak = ui_weak.clone();
        move |version| {
            if let Some(ui) = weak.upgrade() {
                selections.set_picker_request(version.as_str(), ui.get_detail_active_stream_quality().as_str());
                project_current_streams(&runtime, &selections, &weak);
            }
        }
    });
    ui.on_details_stream_quality_changed({
        let runtime = runtime.clone(); let selections = playback_selections.clone(); let weak = ui_weak.clone();
        move |quality| {
            if let Some(ui) = weak.upgrade() {
                let quality = if quality == crate::playback::QUALITY_RANGE_LABEL {
                    selections.quality_range().unwrap_or_else(|| {
                        stream_ranking::QualityRange::new(0, stream_ranking::KNOWN_QUALITY_TABS.len() - 1).unwrap()
                    }).to_string()
                } else {
                    quality.to_string()
                };
                selections.set_picker_request(ui.get_detail_active_stream_version().as_str(), &quality);
                project_current_streams(&runtime, &selections, &weak);
            }
        }
    });

    ui.on_details_quality_range_changed({
        let runtime = runtime.clone(); let selections = playback_selections.clone(); let weak = ui_weak.clone();
        move |minimum, maximum| {
            let Some(range) = stream_ranking::QualityRange::new(minimum as usize, maximum as usize) else { return; };
            if let Some(ui) = weak.upgrade() {
                selections.set_picker_request(ui.get_detail_active_stream_version().as_str(), &range.to_string());
                project_current_streams(&runtime, &selections, &weak);
            }
        }
    });
    ui.on_details_stream_provider_changed({
        let runtime = runtime.clone(); let selections = playback_selections.clone(); let weak = ui_weak.clone();
        move || { project_current_streams(&runtime, &selections, &weak); }
    });
    ui.on_play_best_stream({
        let ui_weak = ui_weak.clone();
        let playback_selections = playback_selections.clone();
        move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let quality = ui.get_detail_active_stream_quality().to_string();
            let provider = ui.get_detail_active_stream_provider().to_string();
            let Some(id) = playback_selections.best_stream_id(&quality, &provider) else {
                let message = if stream_ranking::QualityRange::parse(&quality).is_some() {
                    "Brak źródeł w tym zakresie dla wybranej wersji.".to_owned()
                } else {
                    format!("Brak źródła filmu dla jakości {quality}. Klipy i zwiastuny wymagają ręcznego wyboru.")
                };
                ui.set_error_message(message.into());
                return;
            };
            tracing::info!(selection_id = %id, quality, provider, "automatic_movie_source_selected");
            playback_selections.log_ranked_play(&id, "play_ranked_first", None);
            ui.invoke_play_stream(id.into());
        }
    });

    // Play stream action
    let play_stream = Arc::new({
        let ui_weak = ui_weak.clone();
        let runtime = runtime.clone();
        let playback_selections = playback_selections.clone();
        let native_playback_bridge = native_playback_bridge.clone();
        let navigation = navigation.clone();
        let selection_generation = Arc::new(std::sync::atomic::AtomicU64::new(0));
        move |selection_id: slint::SharedString, test_mode: Option<crate::startup_diagnostics::StartupMode>, wait_without_limit: bool| {
            let clicked_at = std::time::Instant::now();
            let request_generation = selection_generation.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
            let switching_in_player = navigation.is_player_visible();
            let guarded_failover = native_playback_bridge.as_ref()
                .and_then(|bridge| bridge.guarded_failover_for(selection_id.as_str()));
            if !switching_in_player {
                playback_selections.refresh_source_preference();
            }
            let requested_revision = navigation.snapshot().revision;
            tracing::info!(
                selection_id = %selection_id,
                native_playback_available = native_playback_bridge.is_some(),
                "playback selection requested"
            );
            let Some((selected, stream_name)) = playback_selections.resolve(selection_id.as_str())
            else {
                tracing::warn!(selection_id = %selection_id, "playback selection expired");
                if let (Some(bridge), Some(pending)) = (native_playback_bridge.as_ref(), guarded_failover.as_ref()) {
                    bridge.abandon_guarded_failover(pending, "source_selection_expired");
                    return;
                }
                if switching_in_player && let Some(bridge) = native_playback_bridge.as_ref() {
                    bridge.cancel_pending_failover(&ui_weak, "source_selection_expired");
                }
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_error_message(
                        "To źródło nie jest już dostępne. Wybierz je ponownie.".into(),
                    );
                }
                return;
            };
            if !switching_in_player && !details_selection_matches_episode(&selected) {
                return;
            }
            if crate::preferred_source::release_rejected(&selected) {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_error_message("To źródło zostało odrzucone.".into());
                }
                if switching_in_player && let Some(bridge) = native_playback_bridge.as_ref() {
                    bridge.cancel_pending_failover(&ui_weak, "user_rejected_source");
                }
                return;
            }
            if guarded_failover.is_none() && let Some(bridge) = native_playback_bridge.as_ref() {
                bridge.invalidate_pending_autoplay();
            }
            let comparison = if let Some(mode) = test_mode {
                let Some(request) = selected.stream_request.as_ref().filter(|_| native_playback_bridge.is_some()) else {
                    if let Some(ui) = ui_weak.upgrade() {
                        ui.set_error_message("Test wymaga źródła z karty filmu i odtwarzacza Pajdflixa.".into());
                    }
                    return;
                };
                let fingerprint = serde_json::json!([request, selected.stream.source]);
                Some(crate::mpv_integration::StartupComparison {
                    id: blake3::hash(fingerprint.to_string().as_bytes()).to_hex().to_string(),
                    mode,
                    clicked_at,
                })
            } else {
                None
            };
            let ui_weak = ui_weak.clone();
            let runtime = runtime.clone();
            let navigation = navigation.clone();
            let selection_generation = selection_generation.clone();
            let native_playback_bridge = native_playback_bridge.clone();
            let playback_selections = playback_selections.clone();
            tokio::spawn(async move {
                let resolving_at = std::time::Instant::now();
                // Debrid unrestriction only happens after this explicit click.
                // Any provider failure leaves the original source untouched.
                let selected = crate::integrations::resolve_explicit_selection(selected).await;
                let resolve_ms = resolving_at.elapsed().as_millis() as u64;
                if navigation.snapshot().revision != requested_revision
                    || selection_generation.load(std::sync::atomic::Ordering::Acquire) != request_generation
                {
                    tracing::debug!("discarded playback selection after navigation changed");
                    if let (Some(bridge), Some(pending)) = (native_playback_bridge.as_ref(), guarded_failover.as_ref()) {
                        bridge.abandon_guarded_failover(pending, "navigation_changed");
                    }
                    return;
                }
                let stopping_at = std::time::Instant::now();
                if guarded_failover.is_none() {
                    crate::vpn::stop_previous(&runtime, Some(&selected));
                    crate::vpn::register_selection(&selected);
                }
                let stop_dispatch_ms = stopping_at.elapsed().as_millis() as u64;
                let ui_queued_at = std::time::Instant::now();
                let runtime_handle = tokio::runtime::Handle::current();
                let _ = slint::invoke_from_event_loop(move || {
                    let _work = crate::ui_watchdog::Work::begin(crate::ui_watchdog::Phase::SourceSwitch);
                    if navigation.snapshot().revision != requested_revision
                        || selection_generation.load(std::sync::atomic::Ordering::Acquire) != request_generation
                    {
                        return;
                    }
                    if let Some(ui) = ui_weak.upgrade() {
                        if !switching_in_player && !details_selection_matches_episode(&selected) {
                            return;
                        }
                        let Some((candidate, _)) = playback_selections.resolve(selection_id.as_str()) else {
                            if let (Some(bridge), Some(pending)) = (native_playback_bridge.as_ref(), guarded_failover.as_ref()) {
                                bridge.abandon_guarded_failover(pending, "source_selection_expired");
                                return;
                            }
                            if switching_in_player && let Some(bridge) = native_playback_bridge.as_ref() {
                                bridge.cancel_pending_failover(&ui_weak, "source_selection_expired");
                            }
                            ui.set_error_message("To źródło nie jest już dostępne. Wybierz je ponownie.".into());
                            return;
                        };
                        if crate::preferred_source::release_rejected(&candidate)
                            || crate::preferred_source::release_rejected(&selected)
                        {
                            if switching_in_player && let Some(bridge) = native_playback_bridge.as_ref() {
                                if let Some(pending) = guarded_failover.as_ref() {
                                    bridge.abandon_guarded_failover(pending, "user_rejected_source");
                                } else {
                                    bridge.cancel_pending_failover(&ui_weak, "user_rejected_source");
                                }
                            }
                            ui.set_error_message("To źródło zostało odrzucone.".into());
                            return;
                        }
                        if let Some(pending) = guarded_failover.as_ref() {
                            if !native_playback_bridge.as_ref().is_some_and(|bridge| bridge.commit_guarded_failover(pending, &selected)) {
                                return;
                            }
                            let _runtime = runtime_handle.enter();
                            crate::vpn::stop_previous(&runtime, Some(&selected));
                            crate::vpn::register_selection(&selected);
                        }
                        playback_selections.remember_play(selection_id.as_str(), clicked_at);
                        playback_selections.log_ranked_play(selection_id.as_str(), "play_selection", None);
                        let preparing_at = std::time::Instant::now();
                        if switching_in_player && let Some(bridge) = native_playback_bridge.as_ref() {
                            bridge.prepare_stream_switch();
                            tracing::info!(%selection_id, resolve_ms, stop_dispatch_ms,
                                ui_queue_ms = preparing_at.duration_since(ui_queued_at).as_millis() as u64,
                                prepare_ms = preparing_at.elapsed().as_millis() as u64, "playback_switch_prepared");
                        }
                        if let Some(bridge) = native_playback_bridge.as_ref() {
                            bridge.set_startup_comparison(comparison.map(|test| (selected.clone(), test)));
                            bridge.set_startup_wait(wait_without_limit.then(|| selected.clone()));
                        }
                        let detail_title = ui.get_detail_title().to_string();
                        let is_series = ui.get_detail_is_series();
                        let mut player_title = if is_series {
                            let active_ep = ui.get_detail_active_episode_idx();
                            let episodes = ui.get_detail_episodes();
                            if let Some(ep) = episodes.iter().nth(active_ep as usize) {
                                let ep_title = ep.title.to_string();
                                let season = ui.get_detail_active_season();
                                let ep_num = ep.episode_num;
                                if !ep_title.is_empty() && ep_title != detail_title {
                                    if ep_num > 0 && season > 0 {
                                        format!("{detail_title} - {ep_title} ({season}x{ep_num})")
                                    } else {
                                        format!("{detail_title} - {ep_title}")
                                    }
                                } else if ep_num > 0 && season > 0 {
                                    format!("{detail_title} ({season}x{ep_num})")
                                } else {
                                    detail_title.clone()
                                }
                            } else {
                                detail_title.clone()
                            }
                        } else {
                            detail_title.clone()
                        };
                        if player_title.trim().is_empty() && !stream_name.trim().is_empty() {
                            player_title = stream_name.clone();
                        }

                        ui.set_player_title(player_title.into());
                        ui.set_player_stream_name(stream_name.into());
                        let reason = playback_selections.take_selection_reason(selection_id.as_str());
                        tracing::info!(reason, "playback_selection_reason");
                        ui.set_player_torrent_decision(reason.into());
                        ui.set_player_torrent_metrics(if matches!(&selected.stream.source,
                            stremio_core::types::resource::StreamSource::Torrent { .. })
                        {
                            "Pełne źródła — nieznane · Transfer — nieznany · ETA — nieznane".into()
                        } else {
                            "".into()
                        });
                        ui.set_player_torrent_warning(matches!(
                            selected.stream.source,
                            stremio_core::types::resource::StreamSource::Torrent { .. }
                        ));
                        ui.set_player_vpn_notice(crate::vpn::selected_recommends_vpn(&selected));
                        ui.set_player_poster_image(ui.get_detail_poster());
                        ui.set_player_video_frame(slint::Image::default());
                        ui.set_player_has_video_frame(false);
                        ui.set_player_manual_subdl_available(false);
                        ui.set_player_error("".into());
                        ui.set_player_loading(true);
                        ui.set_player_buffering(false);
                        ui.set_player_buffering_percent(0.0);
                        ui.set_player_startup_download(Default::default());
                        ui.set_player_controls_visible(true);
                        ui.set_player_is_series(is_series);
                        if is_series {
                            ui.set_player_seasons(ui.get_detail_seasons());
                            ui.set_player_active_season(ui.get_detail_active_season());
                            ui.set_player_episodes(ui.get_detail_episodes());
                            ui.set_player_active_episode_idx(ui.get_detail_active_episode_idx());
                            ui.set_player_active_video_id(
                                selected
                                    .stream_request
                                    .as_ref()
                                    .map(|request| request.path.id.as_str())
                                    .unwrap_or_default()
                                    .into(),
                            );
                        } else {
                            ui.set_player_seasons(Default::default());
                            ui.set_player_episodes(Default::default());
                            ui.set_player_active_video_id("".into());
                            ui.set_player_active_episode_idx(0);
                        }
                        ui.set_player_has_next_episode(false);
                        ui.invoke_close_player_menus();
                        ui.invoke_focus_app_shortcuts();
                        navigation.dispatch_and_project(&ui, NavigationIntent::OpenPlayer);
                    }
                    let _dispatch = crate::ui_watchdog::Work::begin(crate::ui_watchdog::Phase::PlayerModelDispatch);
                    runtime.dispatch(RuntimeAction {
                        field: None,
                        action: Action::Load(ActionLoad::Player(Box::new(selected))),
                    });
                });
            });
        }
    });
    ui.on_play_stream({
        let play_stream = play_stream.clone();
        move |id| play_stream(id, None, false)
    });
    ui.on_play_stream_without_limit({
        let play_stream = play_stream.clone();
        move |id| play_stream(id, None, true)
    });
    ui.on_test_stream(move |id, longer| {
        let mode = if longer { crate::startup_diagnostics::StartupMode::SingleSource }
            else { crate::startup_diagnostics::StartupMode::Fast };
        play_stream(id, Some(mode), false);
    });

    let clipboard = Arc::new(Mutex::new(arboard::Clipboard::new().ok()));

    ui.on_play_url_magnet_from_clipboard({
        let ui_weak = ui.as_weak();
        let runtime = runtime.clone();
        let navigation = navigation.clone();
        let clipboard = clipboard.clone();
        move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let text = clipboard
                .lock()
                .ok()
                .and_then(|mut cb| cb.as_mut()?.get_text().ok())
                .unwrap_or_default();
            let trimmed = text.trim();
            if !trimmed.is_empty()
                && (trimmed.starts_with("magnet:")
                    || trimmed.starts_with("stremio:")
                    || trimmed.starts_with("http://")
                    || trimmed.starts_with("https://"))
            {
                crate::deep_link::handle(
                    crate::single_instance::AppCommand::Open(trimmed.to_owned()),
                    &ui,
                    &runtime,
                    &navigation,
                );
            } else {
                ui.set_error_message(
                    "Schowek nie zawiera poprawnego adresu URL ani linku magnet.".into(),
                );
            }
        }
    });

    ui.on_details_copy_stream_link({
        let runtime = runtime.clone();
        let playback_selections = playback_selections.clone();
        let clipboard = clipboard.clone();
        move |selection_id| {
            let rt = runtime.clone();
            let playback_selections = playback_selections.clone();
            let clipboard = clipboard.clone();
            let selection_id = selection_id.to_string();
            tokio::spawn(async move {
                let model = rt.model().expect("model read failed");
                let settings = model.ctx.profile.settings.clone();
                let streaming_server_url = model.streaming_server.base_url.clone();
                drop(model);

                if let Some((selected, _)) = playback_selections.resolve(&selection_id) {
                    let sdl = stremio_core::deep_links::StreamDeepLinks::from((
                        &selected.stream,
                        streaming_server_url.as_ref(),
                        &settings,
                    ));
                    let link = sdl
                        .external_player
                        .streaming
                        .map(crate::local_media::media_url_for_player)
                        .unwrap_or_else(|| {
                        match &selected.stream.source {
                            stremio_core::types::resource::StreamSource::Url { url } => {
                                url.to_string()
                            }
                            stremio_core::types::resource::StreamSource::YouTube { yt_id } => {
                                format!("https://youtube.com/watch?v={}", yt_id)
                            }
                            stremio_core::types::resource::StreamSource::Torrent {
                                info_hash,
                                ..
                            } => format!("magnet:?xt=urn:btih:{}", hex::encode(info_hash)),
                            _ => String::new(),
                        }
                    });
                    if !link.is_empty()
                        && let Ok(mut cb) = clipboard.lock()
                        && let Some(cb) = cb.as_mut()
                    {
                        let _ = cb.set_text(link);
                    }
                }
            });
        }
    });

    ui.on_details_copy_magnet_link({
        let runtime = runtime.clone();
        let playback_selections = playback_selections.clone();
        let clipboard = clipboard.clone();
        let ui_weak = ui_weak.clone();
        move |selection_id| {
            let rt = runtime.clone();
            let playback_selections = playback_selections.clone();
            let clipboard = clipboard.clone();
            let ui_weak = ui_weak.clone();
            let selection_id = selection_id.to_string();
            tokio::spawn(async move {
                let model = rt.model().expect("model read failed");
                let settings = model.ctx.profile.settings.clone();
                let streaming_server_url = model.streaming_server.base_url.clone();
                drop(model);

                if let Some((selected, _)) = playback_selections.resolve(&selection_id) {
                    let sdl = stremio_core::deep_links::StreamDeepLinks::from((
                        &selected.stream,
                        streaming_server_url.as_ref(),
                        &settings,
                    ));
                    let link =
                        sdl.external_player.magnet.clone().unwrap_or_else(|| {
                            match &selected.stream.source {
                                stremio_core::types::resource::StreamSource::Torrent {
                                    info_hash,
                                    ..
                                } => format!("magnet:?xt=urn:btih:{}", hex::encode(info_hash)),
                                _ => String::new(),
                            }
                        });
                    if !link.is_empty() {
                        if let Ok(mut cb) = clipboard.lock()
                            && let Some(cb) = cb.as_mut()
                        {
                            let _ = cb.set_text(link);
                        }
                    } else {
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = ui_weak.upgrade() {
                                ui.set_error_message(
                                    "Dla tego źródła nie ma linku magnet.".into(),
                                );
                            }
                        });
                    }
                }
            });
        }
    });

    ui.on_details_copy_download_link({
        let runtime = runtime.clone();
        let playback_selections = playback_selections.clone();
        let download_manager = download_manager.clone();
        let ui_weak = ui_weak.clone();
        move |selection_id| {
            let rt = runtime.clone();
            let playback_selections = playback_selections.clone();
            let download_manager = download_manager.clone();
            let ui_weak = ui_weak.clone();
            let selection_id = selection_id.to_string();
            tokio::spawn(async move {
                let (settings, streaming_server_url, title) = {
                    let model = rt.model().expect("model read failed");
                    (
                        model.ctx.profile.settings.clone(),
                        model.streaming_server.base_url.clone(),
                        model
                            .meta_details
                            .selected
                            .as_ref()
                            .map(|selected| selected.meta_path.id.clone())
                            .unwrap_or_else(|| "Pajdflix download".to_owned()),
                    )
                };

                if let Some((selected, stream_name)) = playback_selections.resolve(&selection_id) {
                    let sdl = stremio_core::deep_links::StreamDeepLinks::from((
                        &selected.stream,
                        streaming_server_url.as_ref(),
                        &settings,
                    ));
                    if let Some(link) =
                        sdl.external_player
                            .download
                            .map(crate::local_media::media_url_for_player)
                    {
                        let profile_id = match crate::profiles::active_profile_id().await {
                            Ok(profile_id) => profile_id,
                            Err(error) => {
                                show_download_error(&ui_weak, error.to_string());
                                return;
                            }
                        };
                        let filename = download_filename(&title, &link);
                        let source = crate::downloads::DownloadSource {
                            url: link,
                            headers: Vec::new(),
                            kind: crate::downloads::DownloadSourceKind::DirectHttp,
                        };
                        match download_manager
                            .enqueue(
                                profile_id.as_str(),
                                &stream_name,
                                &filename,
                                crate::paths::get().downloads(),
                                source,
                            )
                            .await
                        {
                            Ok(_) => {
                                crate::downloads::project_active_profile(ui_weak.clone()).await;
                            }
                            Err(error) => show_download_error(&ui_weak, error.to_string()),
                        }
                    } else {
                        show_download_error(
                            &ui_weak,
                            "No download link is available for this stream.".to_owned(),
                        );
                    }
                }
            });
        }
    });

    ui.on_open_external_url(|url| {
        let url = url.to_string();
        if let Err(error) = open::that(&url) {
            tracing::error!(%error, %url, "failed to open external url");
        }
    });

    ui.on_navigation_back({
        let ui_weak = ui_weak.clone();
        let navigation = navigation.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                navigation.dispatch_and_project(&ui, NavigationIntent::Back);
                ui.set_details_loading(false);
            }
        }
    });

    ui.on_navigation_forward({
        let ui_weak = ui_weak.clone();
        let navigation = navigation.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                navigation.dispatch_and_project(&ui, NavigationIntent::Forward);
                ui.set_details_loading(false);
            }
        }
    });

    ui.on_toggle_fullscreen({
        let ui_weak = ui_weak.clone();
        move || {
            if let Some(ui) = ui_weak.upgrade() {
                set_app_fullscreen(&ui, !ui.window().is_fullscreen());
            }
        }
    });
}

pub(crate) fn project_current_streams(
    runtime: &Arc<Runtime<DesktopEnv, AppModel>>,
    playback_selections: &PlaybackSelections,
    ui_weak: &slint::Weak<MainWindow>,
) {
    let (views, polish_production) = {
        let model = runtime.model().expect("model read failed");
        (
            playback_selections.rebuild(&model.meta_details, &model.ctx.profile.addons),
            model.meta_details.selected.as_ref().is_some_and(|selected| {
                core_env::vpn_policy::production_of(
                    &selected.meta_path.r#type,
                    &selected.meta_path.id,
                ) == core_env::vpn_policy::Production::Polish
            }),
        )
    };
    if let Some(ui) = ui_weak.upgrade() {
        crate::event_loop::project_stream_selection_views(&ui, ui_weak, views, polish_production, playback_selections);
    }
}

fn details_selection_matches_episode(selected: &stremio_core::models::player::Selected) -> bool {
    selected.stream_request.as_ref().is_none_or(|request| {
        let episode = (request.path.r#type == "series").then_some(request.path.id.as_str());
        crate::models::details::matches_requested_episode(episode)
    })
}

fn ranking_mode_name(mode: stream_ranking::RankingMode) -> &'static str {
    match mode {
        stream_ranking::RankingMode::Smart => "Smart",
        stream_ranking::RankingMode::Quality => "Quality",
        stream_ranking::RankingMode::Smallest => "Smallest",
        stream_ranking::RankingMode::Seeders => "Seeders",
        stream_ranking::RankingMode::Original => "Original",
    }
}

fn persist_profile_setting(key: &'static str, value: &'static str) {
    tokio::spawn(async move {
        match crate::profiles::active_profile_id().await {
            Ok(profile_id) => {
                if let Err(error) = crate::profiles::set_setting(&profile_id, key, value).await {
                    tracing::warn!(%error, setting = key, "failed to save profile setting");
                }
            }
            Err(error) => {
                tracing::warn!(%error, setting = key, "active profile is unavailable");
            }
        }
    });
}

fn show_download_error(ui_weak: &slint::Weak<MainWindow>, message: String) {
    let ui_weak = ui_weak.clone();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(ui) = ui_weak.upgrade() {
            ui.set_error_message(message.into());
        }
    });
}

fn download_filename(title: &str, link: &str) -> String {
    let extension = url::Url::parse(link)
        .ok()
        .and_then(|url| {
            Path::new(url.path())
                .extension()
                .and_then(|extension| extension.to_str())
                .map(ToOwned::to_owned)
        })
        .filter(|extension| extension.len() <= 8)
        .unwrap_or_else(|| "mp4".to_owned());
    format!("{title}.{extension}")
}

pub fn trigger_initial_load(runtime: &Arc<Runtime<DesktopEnv, AppModel>>) {
    let rt = runtime.clone();
    tokio::spawn(async move {
        rt.dispatch(RuntimeAction {
            field: None,
            action: Action::Load(ActionLoad::CatalogWithFilters(None)),
        });
        rt.dispatch(RuntimeAction {
            field: Some(AppModelField::Board),
            action: Action::Load(ActionLoad::CatalogsWithExtra(
                stremio_core::models::catalogs_with_extra::Selected {
                    r#type: None,
                    extra: vec![],
                },
            )),
        });
        rt.dispatch(RuntimeAction {
            field: Some(AppModelField::LocalSearch),
            action: Action::Load(ActionLoad::LocalSearch),
        });
        rt.dispatch(RuntimeAction {
            field: None,
            action: Action::Load(ActionLoad::LibraryWithFilters(
                stremio_core::models::library_with_filters::Selected {
                    request: LibraryRequest {
                        r#type: None,
                        sort: Sort::LastWatched,
                        page: Default::default(),
                    },
                },
            )),
        });
        rt.dispatch(RuntimeAction {
            field: None,
            action: Action::Load(ActionLoad::InstalledAddonsWithFilters(
                stremio_core::models::installed_addons_with_filters::Selected {
                    request: InstalledAddonsRequest { r#type: None },
                },
            )),
        });
    });
}
