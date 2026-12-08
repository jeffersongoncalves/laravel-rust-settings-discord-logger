//! Manage [laravel-rust-discord-logger](https://github.com/jeffersongoncalves/laravel-rust-discord-logger)
//! from the database instead of the environment.
//!
//! The webhook, minimum level, mentions, per-level webhooks, deduplication and rate limits are a
//! [`DiscordLoggerSettings`] group stored with
//! [laravel-rust-settings](https://github.com/jeffersongoncalves/laravel-rust-settings), in the
//! same rows the PHP package uses. [`apply`] (run on boot, and by you after saving) rebuilds the
//! Discord layer from them.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock, RwLock};
use std::time::{Duration, Instant};

use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;
use laravel_rust_discord_logger::{
    DiscordLayer, DiscordLoggerConfig, DiscordLoggerServiceProvider, Gate, Grouping, Redactor,
    payload,
};
use laravel_rust_settings::Settings;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::mpsc;
use tracing::{Event, Level, Subscriber};
use tracing_subscriber::Layer;
use tracing_subscriber::layer::Context;

/// The `discord-logger` settings group, same properties as the PHP package. Defaults are the
/// PHP settings migration's defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscordLoggerSettings {
    pub enabled: bool,
    /// Default webhook. Empty = keep `LOG_DISCORD_WEBHOOK_URL`.
    pub webhook_url: String,
    /// Lowest Monolog level sent (`debug` ... `emergency`).
    pub level: String,
    pub from_name: Option<String>,
    pub from_avatar_url: Option<String>,
    /// UPPERCASE Monolog level => webhook URL.
    pub level_webhooks: BTreeMap<String, String>,
    /// UPPERCASE Monolog level => mention (`@here`, `<@&role>`, `<@user>`).
    pub mentions: BTreeMap<String, String>,
    /// Kept for the PHP app; the Rust logger has no runtime context.
    pub runtime_context: bool,
    /// Kept for the PHP app; Rust events carry no stack trace.
    pub stacktrace: String,
    /// Kept for the PHP app.
    pub attach_stacktrace: bool,
    /// `message` | `level_message` | `exception` (call site in Rust).
    pub grouping_strategy: String,
    pub grouping_normalize: bool,
    pub deduplication_enabled: bool,
    pub deduplication_window: u64,
    pub deduplication_summary: bool,
    pub rate_limit_enabled: bool,
    pub rate_limit_global_max: u32,
    pub rate_limit_global_per_seconds: u32,
    pub rate_limit_fingerprint_max: u32,
    pub rate_limit_fingerprint_per_seconds: u32,
    /// Kept for the PHP app; Rust always sends in the background.
    pub queue_enabled: bool,
}

impl Default for DiscordLoggerSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            webhook_url: String::new(),
            level: "error".into(),
            from_name: None,
            from_avatar_url: None,
            level_webhooks: BTreeMap::new(),
            mentions: BTreeMap::new(),
            runtime_context: true,
            stacktrace: "smart".into(),
            attach_stacktrace: true,
            grouping_strategy: "exception".into(),
            grouping_normalize: true,
            deduplication_enabled: true,
            deduplication_window: 300,
            deduplication_summary: true,
            rate_limit_enabled: true,
            rate_limit_global_max: 30,
            rate_limit_global_per_seconds: 60,
            rate_limit_fingerprint_max: 1,
            rate_limit_fingerprint_per_seconds: 300,
            queue_enabled: true,
        }
    }
}

impl Settings for DiscordLoggerSettings {
    const GROUP: &'static str = "discord-logger";
    const ENCRYPTED: &'static [&'static str] = &["webhook_url", "level_webhooks"];
}

/// A Monolog level name as the closest `tracing` level.
#[must_use]
pub fn level(name: &str) -> Option<Level> {
    match name.trim().to_lowercase().as_str() {
        "debug" => Some(Level::DEBUG),
        "info" | "notice" => Some(Level::INFO),
        "warning" => Some(Level::WARN),
        "error" | "critical" | "alert" | "emergency" => Some(Level::ERROR),
        _ => None,
    }
}

fn by_level(map: &BTreeMap<String, String>) -> HashMap<Level, String> {
    // BTreeMap order: ERROR comes after ALERT/CRITICAL/EMERGENCY, so it wins for Level::ERROR.
    map.iter()
        .filter(|(_, value)| !value.trim().is_empty())
        .filter_map(|(key, value)| Some((level(key)?, value.trim().to_owned())))
        .collect()
}

/// "max per N seconds" as the Rust logger's "per minute" (0 = unlimited).
fn per_minute(enabled: bool, max: u32, seconds: u32) -> u32 {
    if !enabled {
        return 0;
    }
    let rate = (u64::from(max) * 60).div_ceil(u64::from(seconds.max(1)));
    u32::try_from(rate).unwrap_or(u32::MAX).max(1)
}

impl DiscordLoggerSettings {
    /// The stored values layered over `base` (the env config), like the PHP `toLoggerConfig()`
    /// merge. Code-level options (redaction, ignored targets) stay from `base`.
    #[must_use]
    pub fn to_logger_config(&self, base: DiscordLoggerConfig) -> DiscordLoggerConfig {
        let url = self.webhook_url.trim();
        DiscordLoggerConfig {
            webhook_url: if url.is_empty() {
                base.webhook_url.clone()
            } else {
                Some(url.to_owned())
            },
            level: level(&self.level).unwrap_or(base.level),
            name: self
                .from_name
                .clone()
                .filter(|name| !name.is_empty())
                .or(base.name.clone()),
            grouping: match self.grouping_strategy.as_str() {
                "message" => Grouping::Message,
                "level_message" => Grouping::LevelMessage,
                _ => Grouping::Callsite,
            },
            normalize: self.grouping_normalize,
            dedup_window: if self.deduplication_enabled {
                Duration::from_secs(self.deduplication_window)
            } else {
                Duration::ZERO
            },
            dedup_summary: self.deduplication_summary,
            rate_limit_global: per_minute(
                self.rate_limit_enabled,
                self.rate_limit_global_max,
                self.rate_limit_global_per_seconds,
            ),
            rate_limit_per_fingerprint: per_minute(
                self.rate_limit_enabled,
                self.rate_limit_fingerprint_max,
                self.rate_limit_fingerprint_per_seconds,
            ),
            webhooks: by_level(&self.level_webhooks),
            mentions: by_level(&self.mentions),
            ..base
        }
    }
}

struct Active {
    config: DiscordLoggerConfig,
    layer: DiscordLayer,
}

// ponytail: one Discord logger per process, swapped by `apply`.
static ACTIVE: LazyLock<RwLock<Option<Active>>> = LazyLock::new(RwLock::default);

/// The config the Discord layer currently sends with, `None` when it is off.
///
/// # Panics
///
/// When the lock is poisoned.
#[must_use]
pub fn active_config() -> Option<DiscordLoggerConfig> {
    ACTIVE
        .read()
        .expect("discord logger lock")
        .as_ref()
        .map(|active| active.config.clone())
}

fn has_webhook(config: &DiscordLoggerConfig) -> bool {
    config
        .webhook_url
        .as_deref()
        .is_some_and(|url| !url.is_empty())
        || config.webhooks.values().any(|url| !url.is_empty())
}

fn install(config: Option<DiscordLoggerConfig>, avatar: Option<String>) {
    let active = config.filter(has_webhook).map(|mut config| {
        if config.name.is_none() {
            config.name = Some(laravel::config::config().app.name.clone());
        }
        // ponytail: bounded queue, events past 256 pending are dropped (rate limit keeps it far below).
        let (sender, receiver) = mpsc::channel(256);
        let gate = Arc::new(Gate::new(&config));
        tokio::spawn(deliver(receiver, Arc::clone(&gate), config.clone(), avatar));
        Active {
            layer: DiscordLayer::new(config.clone(), gate, sender),
            config,
        }
    });
    // Replacing the layer drops its sender, which stops the previous delivery task.
    *ACTIVE.write().expect("discord logger lock") = active;
}

/// Rebuild the Discord layer from the stored settings. Runs on boot; call it after saving
/// [`DiscordLoggerSettings`] so the change applies without a restart.
///
/// # Errors
///
/// When the settings can't be read (the layer is left unchanged).
pub async fn apply() -> laravel::Result<()> {
    let settings = laravel_rust_settings::get::<DiscordLoggerSettings>().await?;
    let base = laravel::config::config()
        .section::<DiscordLoggerConfig>()
        .clone();
    let avatar = settings
        .from_avatar_url
        .clone()
        .filter(|url| !url.is_empty());
    install(
        settings.enabled.then(|| settings.to_logger_config(base)),
        avatar,
    );
    Ok(())
}

/// Background task: send queued records and close dedup windows every second.
async fn deliver(
    mut receiver: mpsc::Receiver<laravel_rust_discord_logger::Outgoing>,
    gate: Arc<Gate>,
    config: DiscordLoggerConfig,
    avatar: Option<String>,
) {
    use laravel_rust_discord_logger::Outgoing;

    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default();
    let redactor = Redactor::new(&config);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    loop {
        let outgoing: Vec<_> = tokio::select! {
            message = receiver.recv() => match message {
                Some(Outgoing::Record(record)) => vec![(record, 0)],
                Some(Outgoing::Summary { record, repeats }) => vec![(record, repeats)],
                None => return,
            },
            _ = tick.tick() => gate.expired(Instant::now()),
        };
        for (record, repeats) in outgoing {
            let Some(url) = config.webhook_for(record.level) else {
                continue;
            };
            let mut body = payload(&record, repeats, &config, &redactor);
            if let Some(avatar) = &avatar {
                body["avatar_url"] = json!(avatar);
            }
            // ponytail: one attempt; add 429/5xx retries if messages get lost.
            let sent = client
                .post(url)
                .header("content-type", "application/json")
                .body(body.to_string())
                .send()
                .await
                .and_then(reqwest::Response::error_for_status);
            if let Err(error) = sent {
                eprintln!(
                    "[settings-discord-logger] {}",
                    redactor.text(&error.to_string())
                );
            }
        }
    }
}

/// Forwards events to the Discord layer that [`apply`] installed.
pub struct SettingsDiscordLayer;

impl<S: Subscriber> Layer<S> for SettingsDiscordLayer {
    fn on_event(&self, event: &Event<'_>, ctx: Context<'_, S>) {
        if let Ok(active) = ACTIVE.read()
            && let Some(active) = active.as_ref()
        {
            active.layer.on_event(event, ctx);
        }
    }
}

/// Use instead of `DiscordLoggerServiceProvider` (same env vars), together with
/// `SettingsServiceProvider` for the `settings` table.
pub struct SettingsDiscordLoggerServiceProvider;

impl ServiceProvider for SettingsDiscordLoggerServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        DiscordLoggerServiceProvider.config(config, env);
    }

    fn register(&self, app: &mut Registrar) {
        app.logging().layer(SettingsDiscordLayer);
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        // Settings unreadable (table not migrated, database down): plain env config, like PHP.
        if apply().await.is_err() {
            install(
                Some(app.config().section::<DiscordLoggerConfig>().clone()),
                None,
            );
        }
        Ok(())
    }
}
