mod ipc;

use discord_rich_presence::activity;
use ipc::{Connection, Error};
use std::time::Duration;
use tokio::{sync::mpsc, time::Instant};

const DISCORD_APP_ID: &str = "1452620752263319665";
const INITIAL_RETRY_DELAY: Duration = Duration::from_secs(2);
const MAX_RETRY_DELAY: Duration = Duration::from_secs(30);
const ACTIVITY_REFRESH_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Clone)]
struct ActivityState {
    state: String,
    details: String,
    large_image: Option<String>,
    start_timestamp: Option<i64>,
    end_timestamp: Option<i64>,
}

impl ActivityState {
    fn payload(&self, include_artwork: bool) -> activity::Activity<'_> {
        let details = self.details.trim();
        let details = &details[..details.floor_char_boundary(128)];
        let mut payload = activity::Activity::new()
            .activity_type(activity::ActivityType::Watching)
            .status_display_type(activity::StatusDisplayType::Details)
            .state(&self.state)
            .details(details);
        if let Some(image) = self.large_image.as_deref().filter(|_| include_artwork) {
            payload = payload.assets(
                activity::Assets::new()
                    .large_image(image)
                    .large_text("Pajdflix"),
            );
        }
        let timestamps = match (self.start_timestamp, self.end_timestamp) {
            (Some(start), Some(end)) => Some(activity::Timestamps::new().start(start).end(end)),
            (Some(start), None) => Some(activity::Timestamps::new().start(start)),
            (None, Some(end)) => Some(activity::Timestamps::new().end(end)),
            (None, None) => None,
        };
        if let Some(timestamps) = timestamps {
            payload = payload.timestamps(timestamps);
        }
        payload
    }
}

enum DiscordCommand {
    Connect,
    Disconnect,
    SetActivity(ActivityState),
    ClearActivity,
}

struct DiscordWorker {
    client: Option<Connection>,
    enabled: bool,
    desired_activity: Option<ActivityState>,
    next_retry_at: Instant,
    retry_delay: Duration,
    next_refresh_at: Instant,
    artwork_accepted: bool,
    activity_confirmed: bool,
}

impl DiscordWorker {
    fn new() -> Self {
        Self {
            client: None,
            enabled: false,
            desired_activity: None,
            next_retry_at: Instant::now(),
            retry_delay: INITIAL_RETRY_DELAY,
            next_refresh_at: Instant::now(),
            artwork_accepted: true,
            activity_confirmed: false,
        }
    }

    async fn handle(&mut self, command: DiscordCommand) {
        match command {
            DiscordCommand::Connect => {
                let was_enabled = self.enabled;
                self.enabled = true;
                if !was_enabled {
                    self.next_retry_at = Instant::now();
                }
                self.connect_if_due().await;
            }
            DiscordCommand::Disconnect => self.disconnect(),
            DiscordCommand::SetActivity(activity) if self.enabled => {
                self.desired_activity = Some(activity.clone());
                if self.client.is_some() {
                    self.publish_activity(&activity).await;
                } else {
                    self.connect_if_due().await;
                }
            }
            DiscordCommand::SetActivity(_) => {}
            DiscordCommand::ClearActivity => {
                self.desired_activity = None;
                self.activity_confirmed = false;
                let Some(current_client) = self.client.as_mut() else {
                    return;
                };
                if let Err(error) = current_client.set_activity(None).await {
                    tracing::warn!(%error, "Discord RPC clear activity failed");
                    self.mark_connection_lost();
                }
            }
        }
    }

    fn deadline(&self) -> Option<Instant> {
        if !self.enabled {
            None
        } else if self.client.is_none() {
            Some(self.next_retry_at)
        } else {
            self.desired_activity.as_ref().map(|_| self.next_refresh_at)
        }
    }

    async fn connect_if_due(&mut self) {
        if !self.enabled || self.client.is_some() || Instant::now() < self.next_retry_at {
            return;
        }

        match Connection::open(DISCORD_APP_ID).await {
            Ok(client) => {
                tracing::info!("Discord RPC connected successfully");
                self.client = Some(client);
                self.retry_delay = INITIAL_RETRY_DELAY;
                self.artwork_accepted = true;
                if let Some(activity) = self.desired_activity.clone() {
                    self.publish_activity(&activity).await;
                }
            }
            Err(error) => {
                let retry_delay = self.schedule_retry();
                tracing::warn!(
                    %error,
                    retry_in_seconds = retry_delay.as_secs(),
                    "Discord RPC connection unavailable; retry scheduled"
                );
            }
        }
    }

    async fn publish_activity(&mut self, activity_state: &ActivityState) {
        let Some(current_client) = self.client.as_mut() else {
            return;
        };

        let with_artwork = self.artwork_accepted && activity_state.large_image.is_some();
        let mut result = current_client
            .set_activity(Some(&activity_state.payload(with_artwork)))
            .await;
        if with_artwork && matches!(result, Err(Error::Rejected(_))) {
            result = current_client
                .set_activity(Some(&activity_state.payload(false)))
                .await;
            if result.is_ok() {
                self.artwork_accepted = false;
            }
        }
        self.next_refresh_at = Instant::now() + ACTIVITY_REFRESH_INTERVAL;
        match result {
            Ok(()) => {
                if !self.activity_confirmed {
                    tracing::info!("Discord RPC activity acknowledged");
                    self.activity_confirmed = true;
                }
            }
            Err(error @ Error::Rejected(_)) => {
                tracing::warn!(%error, "Discord RPC activity was rejected")
            }
            Err(error) => {
                tracing::warn!(%error, "Discord RPC set activity failed");
                self.mark_connection_lost();
            }
        }
    }

    fn mark_connection_lost(&mut self) {
        self.activity_confirmed = false;
        self.client = None;
        self.schedule_retry();
    }

    fn schedule_retry(&mut self) -> Duration {
        let delay = self.retry_delay;
        self.next_retry_at = Instant::now() + delay;
        self.retry_delay = self.retry_delay.saturating_mul(2).min(MAX_RETRY_DELAY);
        delay
    }

    fn disconnect(&mut self) {
        self.enabled = false;
        self.activity_confirmed = false;
        self.desired_activity = None;
        self.retry_delay = INITIAL_RETRY_DELAY;
        self.next_retry_at = Instant::now();
        if self.client.take().is_some() {
            tracing::info!("Discord RPC disconnecting");
        }
    }
}

pub struct DiscordRpc {
    commands: mpsc::UnboundedSender<DiscordCommand>,
}

impl Default for DiscordRpc {
    fn default() -> Self {
        Self::new()
    }
}

impl DiscordRpc {
    pub fn new() -> Self {
        let (commands, mut receiver) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut worker = DiscordWorker::new();
            loop {
                let deadline = worker.deadline();
                tokio::select! {
                    biased;
                    command = receiver.recv() => match command {
                        Some(command) => worker.handle(command).await,
                        None => break,
                    },
                    () = wait_until(deadline) => {
                        if worker.client.is_none() {
                            worker.connect_if_due().await;
                        } else if let Some(activity) = worker.desired_activity.clone() {
                            worker.publish_activity(&activity).await;
                        }
                    }
                }
            }
            worker.disconnect();
        });

        Self { commands }
    }

    pub fn connect(&self) -> Result<(), String> {
        self.send(DiscordCommand::Connect)
    }

    pub fn disconnect(&self) -> Result<(), String> {
        self.send(DiscordCommand::Disconnect)
    }

    pub fn set_activity(
        &self,
        state: &str,
        details: &str,
        large_image: Option<&str>,
        start_timestamp: Option<i64>,
        end_timestamp: Option<i64>,
    ) -> Result<(), String> {
        self.send(DiscordCommand::SetActivity(ActivityState {
            state: state.to_string(),
            details: details.to_string(),
            large_image: large_image.map(ToString::to_string),
            start_timestamp,
            end_timestamp,
        }))
    }

    pub fn clear_activity(&self) -> Result<(), String> {
        self.send(DiscordCommand::ClearActivity)
    }

    fn send(&self, command: DiscordCommand) -> Result<(), String> {
        self.commands
            .send(command)
            .map_err(|e| format!("Failed to send Discord command: {e}"))
    }
}

async fn wait_until(deadline: Option<Instant>) {
    if let Some(deadline) = deadline {
        tokio::time::sleep_until(deadline).await;
    } else {
        std::future::pending().await
    }
}
