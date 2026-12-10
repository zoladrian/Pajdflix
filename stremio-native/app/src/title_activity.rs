use crate::models::details::open_episode_details;
use crate::profiles::{self, ProfileId};
use crate::{AppModel, MainWindow, NavigationController};
use chrono::{DateTime, Utc};
use core_env::DesktopEnv;
use futures::StreamExt;
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use std::collections::{BTreeMap, btree_map::Entry};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use stremio_core::{
    runtime::{Env, Runtime},
    types::{
        addon::{AggrRequest, ResourcePath, ResourceResponse},
        resource::Video,
    },
};
use tokio::sync::mpsc;

const STORAGE_KEY: &str = "title-activity-v1";
const CHECK_INTERVAL: Duration = Duration::from_secs(15 * 60);

#[derive(Clone, Default, Serialize, Deserialize)]
struct Activity {
    reactions: BTreeMap<String, i32>,
    followed: BTreeMap<String, FollowedSeries>,
}

#[derive(Clone, Serialize, Deserialize)]
struct FollowedSeries {
    title: String,
    since: DateTime<Utc>,
    episodes: BTreeMap<String, NewEpisode>,
}

#[derive(Clone, Serialize, Deserialize)]
struct NewEpisode {
    video_id: String,
    season: u32,
    number: u32,
    released: DateTime<Utc>,
    unread: bool,
}

#[derive(Default)]
struct Projection {
    profile: Option<ProfileId>,
    activity: Activity,
}

enum Command {
    Profile(ProfileId),
    React(ProfileId, String, i32),
    Follow(ProfileId, String, String, bool),
    Read(ProfileId, String, String),
}

impl Activity {
    fn next_alert(&self) -> Option<(&str, &str, String)> {
        let (id, series, episode) = self
            .followed
            .iter()
            .flat_map(|(id, series)| {
                series
                    .episodes
                    .values()
                    .filter(|episode| episode.unread)
                    .map(move |episode| (id, series, episode))
            })
            .min_by_key(|(_, _, episode)| (episode.released, episode.season, episode.number))?;
        let text = if episode.number == 1 {
            format!("{} · Premiera sezonu {}", series.title, episode.season)
        } else {
            format!(
                "{} · Nowy odcinek S{:02}E{:02}",
                series.title, episode.season, episode.number
            )
        };
        Some((id, &episode.video_id, text))
    }
}

fn project(ui: &MainWindow, projection: &Projection) {
    let active = projection
        .profile
        .as_ref()
        .is_some_and(|profile| profile.as_str() == ui.get_title_activity_profile().as_str());
    let id = ui.get_detail_action_id();
    let kind = ui.get_detail_action_type();
    let activity = &projection.activity;
    ui.set_title_activity_ready(active && !id.is_empty());
    ui.set_detail_following(
        active && kind == "series" && activity.followed.contains_key(id.as_str()),
    );
    ui.set_detail_reaction(if active {
        activity
            .reactions
            .get(&format!("{kind}:{id}"))
            .copied()
            .unwrap_or_default()
    } else {
        0
    });
    let alert = active.then(|| activity.next_alert()).flatten();
    if let Some((id, video_id, text)) = alert {
        ui.set_episode_alert_id(id.into());
        ui.set_episode_alert_video_id(video_id.into());
        ui.set_episode_alert_text(text.into());
    } else {
        ui.set_episode_alert_text("".into());
        ui.set_episode_alert_id("".into());
        ui.set_episode_alert_video_id("".into());
    }
}

pub fn setup(
    ui: &MainWindow,
    runtime: Arc<Runtime<DesktopEnv, AppModel>>,
    navigation: NavigationController,
    profile: &ProfileId,
    tray: Option<crate::tray::TrayView>,
) {
    let (tx, rx) = mpsc::unbounded_channel();
    let projection = Arc::new(Mutex::new(Projection::default()));
    let weak = ui.as_weak();
    ui.on_title_activity_project({
        let projection = projection.clone();
        let weak = weak.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                project(
                    &ui,
                    &projection.lock().unwrap_or_else(|error| error.into_inner()),
                );
            }
        }
    });
    ui.on_title_activity_profile_changed({
        let (tx, weak) = (tx.clone(), weak.clone());
        move |id| {
            if let Some(ui) = weak.upgrade() {
                ui.set_title_activity_error("".into());
                ui.invoke_title_activity_project();
            }
            if let Ok(profile) = ProfileId::parse(id.to_string()) {
                let _ = tx.send(Command::Profile(profile));
            }
        }
    });
    ui.on_title_reaction_requested({
        let (tx, weak) = (tx.clone(), weak.clone());
        move |reaction| {
            if let Some(ui) = weak.upgrade()
                && let Ok(profile) = ProfileId::parse(ui.get_title_activity_profile().to_string())
                && !ui.get_detail_action_id().is_empty()
                && matches!(reaction, -1 | 1)
            {
                let key = format!(
                    "{}:{}",
                    ui.get_detail_action_type(),
                    ui.get_detail_action_id()
                );
                let _ = tx.send(Command::React(profile, key, reaction));
            }
        }
    });
    ui.on_title_follow_requested({
        let (tx, weak) = (tx.clone(), weak.clone());
        move |follow| {
            if let Some(ui) = weak.upgrade()
                && let Ok(profile) = ProfileId::parse(ui.get_title_activity_profile().to_string())
                && ui.get_detail_action_type() == "series"
                && !ui.get_detail_action_id().is_empty()
            {
                let _ = tx.send(Command::Follow(
                    profile,
                    ui.get_detail_action_id().to_string(),
                    ui.get_detail_title().to_string(),
                    follow,
                ));
            }
        }
    });
    ui.on_episode_alert_action({
        let weak = weak.clone();
        move |open| {
            if let Some(ui) = weak.upgrade()
                && let Ok(profile) = ProfileId::parse(ui.get_title_activity_profile().to_string())
                && !ui.get_episode_alert_id().is_empty()
            {
                let id = ui.get_episode_alert_id().to_string();
                let video = ui.get_episode_alert_video_id().to_string();
                if open {
                    open_episode_details(&ui, &runtime, &navigation, &id, &video);
                }
                let _ = tx.send(Command::Read(profile, id, video));
            }
        }
    });
    tokio::spawn(run(weak, projection, tray, rx));
    ui.set_title_activity_profile(profile.as_str().into());
    ui.invoke_title_activity_profile_changed(profile.as_str().into());
}

async fn run(
    ui: slint::Weak<MainWindow>,
    projection: Arc<Mutex<Projection>>,
    tray: Option<crate::tray::TrayView>,
    mut commands: mpsc::UnboundedReceiver<Command>,
) {
    let mut current = None;
    let mut activity = Activity::default();
    let mut ticker = tokio::time::interval(CHECK_INTERVAL);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut checks = tokio::task::JoinSet::new();
    loop {
        let mut notify = false;
        let mut changed_by_user = false;
        let mut next = activity.clone();
        tokio::select! {
            command = commands.recv() => match command {
                None => break,
                Some(Command::Profile(profile)) => {
                    if current.as_ref() == Some(&profile) {
                        continue;
                    }
                    checks = tokio::task::JoinSet::new();
                    current = None;
                    activity = Activity::default();
                    match load(&profile).await {
                        Ok(loaded) => {
                            current = Some(profile);
                            activity = loaded;
                            publish(&ui, &projection, current.as_ref(), &activity, &tray, false);
                            ticker.reset_immediately();
                        }
                        Err(error) => {
                            tracing::warn!(%error, "could not load title activity");
                            report_error(&ui, &profile, "Nie udało się wczytać ocen i obserwowanych seriali.");
                        }
                    }
                    continue;
                }
                Some(Command::React(profile, key, reaction)) if current.as_ref() == Some(&profile) => {
                    if next.reactions.get(&key) == Some(&reaction) { next.reactions.remove(&key); }
                    else { next.reactions.insert(key, reaction); }
                    changed_by_user = true;
                }
                Some(Command::Follow(profile, id, title, follow)) if current.as_ref() == Some(&profile) => {
                    if follow {
                        next.followed.entry(id).or_insert_with(|| FollowedSeries {
                            title,
                            since: Utc::now(),
                            episodes: BTreeMap::new(),
                        });
                    } else {
                        next.followed.remove(&id);
                    }
                    changed_by_user = true;
                }
                Some(Command::Read(profile, id, video)) if current.as_ref() == Some(&profile) => {
                    if let Some(series) = next.followed.get_mut(&id)
                        && let Some(episode) = series.episodes.values_mut().find(|episode| episode.video_id == video)
                    {
                        episode.unread = false;
                    }
                    changed_by_user = true;
                }
                _ => continue,
            },
            _ = ticker.tick() => {
                if checks.is_empty() && !activity.followed.is_empty()
                    && let Some(profile) = current.clone()
                {
                    checks.spawn(check_episodes(profile, activity.followed.clone()));
                }
                continue;
            }
            result = checks.join_next(), if !checks.is_empty() => {
                let Some(Ok(found)) = result else { continue; };
                for (id, since, episodes) in found {
                    if let Some(series) = next.followed.get_mut(&id).filter(|series| series.since == since) {
                        for (video, episode) in episodes {
                            if let Entry::Vacant(entry) = series.episodes.entry(video) {
                                entry.insert(episode);
                                notify = true;
                            }
                        }
                    }
                }
                if !notify { continue; }
            }
        }
        let Some(profile) = current.as_ref() else {
            continue;
        };
        match save(profile, &next).await {
            Ok(()) => {
                activity = next;
                publish(&ui, &projection, Some(profile), &activity, &tray, notify);
            }
            Err(error) => {
                tracing::warn!(%error, "could not save title activity");
                if changed_by_user {
                    report_error(
                        &ui,
                        profile,
                        "Nie udało się zapisać zmiany. Spróbuj ponownie.",
                    );
                }
            }
        }
    }
}

async fn load(profile: &ProfileId) -> anyhow::Result<Activity> {
    match profiles::setting(profile, STORAGE_KEY).await? {
        Some(value) => Ok(serde_json::from_str(&value)?),
        None => Ok(Activity::default()),
    }
}

async fn save(profile: &ProfileId, activity: &Activity) -> anyhow::Result<()> {
    let value = serde_json::to_string(activity)?;
    profiles::set_setting(profile, STORAGE_KEY, &value).await?;
    Ok(())
}

fn publish(
    ui: &slint::Weak<MainWindow>,
    projection: &Mutex<Projection>,
    profile: Option<&ProfileId>,
    activity: &Activity,
    tray: &Option<crate::tray::TrayView>,
    notify: bool,
) {
    *projection.lock().unwrap_or_else(|error| error.into_inner()) = Projection {
        profile: profile.cloned(),
        activity: activity.clone(),
    };
    let profile = profile.cloned();
    let tray = tray.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        ui.invoke_title_activity_project();
        if profile
            .as_ref()
            .is_some_and(|profile| profile.as_str() == ui.get_title_activity_profile().as_str())
        {
            ui.set_title_activity_error("".into());
            if notify && let Some(tray) = tray {
                tray.show_episode_alert("Nowe odcinki obserwowanych seriali");
            }
        }
    });
}

fn report_error(ui: &slint::Weak<MainWindow>, profile: &ProfileId, message: &'static str) {
    let profile = profile.clone();
    let _ = ui.upgrade_in_event_loop(move |ui| {
        if ui.get_title_activity_profile().as_str() == profile.as_str() {
            ui.invoke_title_activity_project();
            ui.set_title_activity_error(message.into());
        }
    });
}

async fn check_episodes(
    profile: ProfileId,
    followed: BTreeMap<String, FollowedSeries>,
) -> Vec<(String, DateTime<Utc>, BTreeMap<String, NewEpisode>)> {
    let addons = match core_env::load_profile_scope(profile.as_str()).await {
        Ok(profile) => profile.unwrap_or_default().addons,
        Err(error) => {
            tracing::warn!(%error, "could not load profile catalogs for episode notifications");
            return Vec::new();
        }
    };
    let addons = &addons;
    futures::stream::iter(followed.into_iter().map(|(id, series)| async move {
        let now = Utc::now();
        let path = ResourcePath {
            resource: "meta".into(),
            r#type: "series".into(),
            id: id.clone(),
            extra: vec![],
        };
        let mut found = BTreeMap::new();
        for (_, request) in AggrRequest::AllOfResource(path).plan(addons) {
            let pending = DesktopEnv::addon_transport(&request.base).resource(&request.path);
            let Ok(Ok(ResourceResponse::Meta { meta })) =
                tokio::time::timeout(Duration::from_secs(12), pending).await
            else {
                continue;
            };
            if meta.preview.id != id {
                continue;
            }
            collect_releases(&series, meta.videos, now, &mut found);
        }
        (id, series.since, found)
    }))
    .buffer_unordered(4)
    .collect()
    .await
}

fn collect_releases(
    series: &FollowedSeries,
    videos: Vec<Video>,
    now: DateTime<Utc>,
    found: &mut BTreeMap<String, NewEpisode>,
) {
    for video in videos {
        let (Some(released), Some(info)) = (video.released, video.series_info) else {
            continue;
        };
        if info.season == 0 || info.episode == 0 || released <= series.since || released > now {
            continue;
        }
        let key = format!("{}:{}", info.season, info.episode);
        if !series.episodes.contains_key(&key) {
            found.entry(key).or_insert(NewEpisode {
                video_id: video.id,
                season: info.season,
                number: info.episode,
                released,
                unread: true,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_a_new_season_once_and_waits_for_scheduled_episodes() {
        let since = DateTime::parse_from_rfc3339("2026-03-10T00:00:00Z")
            .unwrap()
            .to_utc();
        let now = since + chrono::Days::new(2);
        let mut series = FollowedSeries {
            title: "Serial".into(),
            since,
            episodes: BTreeMap::new(),
        };
        let video = |id: &str, season: u32, episode: u32, released: DateTime<Utc>| {
            serde_json::from_value(serde_json::json!({
                "id": id, "season": season, "episode": episode, "released": released
            }))
            .unwrap()
        };
        let mut found = BTreeMap::new();
        collect_releases(
            &series,
            vec![
                video("old", 1, 3, since),
                video("premiere", 2, 1, now),
                video("same-premiere-from-other-addon", 2, 1, now),
                video("scheduled", 2, 2, now + chrono::Days::new(1)),
                video("special", 0, 1, now),
            ],
            now,
            &mut found,
        );
        assert_eq!(found.len(), 1);
        assert_eq!(found["2:1"].video_id, "premiere");
        series.episodes = std::mem::take(&mut found);
        collect_releases(&series, vec![video("premiere", 2, 1, now)], now, &mut found);
        assert!(found.is_empty());
        let mut activity = Activity {
            followed: BTreeMap::from([("series".into(), series)]),
            ..Default::default()
        };
        assert_eq!(
            activity
                .next_alert()
                .as_ref()
                .map(|alert| (alert.1, alert.2.as_str())),
            Some(("premiere", "Serial · Premiera sezonu 2"))
        );
        activity
            .followed
            .get_mut("series")
            .unwrap()
            .episodes
            .get_mut("2:1")
            .unwrap()
            .unread = false;
        let stored = serde_json::to_string(&activity).unwrap();
        assert!(
            serde_json::from_str::<Activity>(&stored)
                .unwrap()
                .next_alert()
                .is_none()
        );
    }
}
