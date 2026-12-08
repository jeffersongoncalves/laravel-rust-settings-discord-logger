use std::time::Duration;

use laravel::config::Env;
use laravel::testing::prelude::*;
use laravel_rust_discord_logger::{DiscordLoggerConfig, Grouping};
use laravel_rust_settings::{Setting, SettingsServiceProvider, save};
use laravel_rust_settings_discord_logger::{
    DiscordLoggerSettings, SettingsDiscordLoggerServiceProvider, active_config, apply, level,
};
use tracing::Level;

#[test]
fn settings_layer_over_the_env_config() {
    let base = DiscordLoggerConfig {
        webhook_url: Some("https://env".into()),
        ..DiscordLoggerConfig::default()
    };
    let mut settings = DiscordLoggerSettings {
        level: "warning".into(),
        grouping_strategy: "level_message".into(),
        from_name: Some("Shop".into()),
        ..DiscordLoggerSettings::default()
    };
    settings
        .level_webhooks
        .insert("CRITICAL".into(), "https://critical".into());
    settings.level_webhooks.insert("DEBUG".into(), "  ".into());
    settings.mentions.insert("ERROR".into(), "@here".into());

    let config = settings.to_logger_config(base.clone());
    assert_eq!(
        config.webhook_url.as_deref(),
        Some("https://env"),
        "empty keeps env"
    );
    assert_eq!(config.level, Level::WARN);
    assert_eq!(config.grouping, Grouping::LevelMessage);
    assert_eq!(config.name.as_deref(), Some("Shop"));
    assert_eq!(config.dedup_window, Duration::from_secs(300));
    assert_eq!(config.rate_limit_global, 30);
    assert_eq!(
        config.rate_limit_per_fingerprint, 1,
        "1 per 300s, at least 1/min"
    );
    assert_eq!(config.webhooks.len(), 1, "blank webhooks dropped");
    assert_eq!(config.webhook_for(Level::ERROR), Some("https://critical"));
    assert_eq!(config.mentions[&Level::ERROR], "@here");
    assert_eq!(config.redact, base.redact, "code-level options kept");

    settings.webhook_url = " https://db ".into();
    settings.rate_limit_enabled = false;
    settings.deduplication_enabled = false;
    let config = settings.to_logger_config(base);
    assert_eq!(config.webhook_url.as_deref(), Some("https://db"));
    assert_eq!(config.rate_limit_global, 0);
    assert_eq!(config.dedup_window, Duration::ZERO);
    assert_eq!(level("emergency"), Some(Level::ERROR));
    assert_eq!(level("nope"), None);
}

#[tokio::test]
async fn apply_reads_the_stored_settings() -> laravel::Result<()> {
    Application::configure()
        .replace_env(Env::from_iter([
            ("APP_ENV", "testing".to_owned()),
            ("APP_NAME", "Shop".to_owned()),
            (
                "APP_KEY",
                "base64:YWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWFhYWE=".to_owned(),
            ),
            ("DB_CONNECTION", "primary".to_owned()),
            ("DATABASE_URL", "sqlite::memory:".to_owned()),
        ]))
        .with_providers(|providers| {
            providers.add(SettingsServiceProvider);
            providers.add(SettingsDiscordLoggerServiceProvider);
        })
        .refresh_database()
        .create()
        .scope(async || {
            apply().await?;
            assert!(active_config().is_none(), "no webhook anywhere: off");

            save(&DiscordLoggerSettings {
                webhook_url: "https://discord.com/api/webhooks/1/x".into(),
                level: "info".into(),
                ..DiscordLoggerSettings::default()
            })
            .await?;
            let row = Setting::query()
                .filter(Setting::name.eq("webhook_url"))
                .first()
                .await?
                .unwrap();
            assert!(
                !row.payload.0.to_string().contains("discord.com"),
                "encrypted"
            );

            apply().await?;
            let config = active_config().expect("on");
            assert_eq!(
                config.webhook_url.as_deref(),
                Some("https://discord.com/api/webhooks/1/x")
            );
            assert_eq!(config.level, Level::INFO);
            assert_eq!(config.name.as_deref(), Some("Shop"));

            save(&DiscordLoggerSettings {
                enabled: false,
                ..DiscordLoggerSettings::default()
            })
            .await?;
            apply().await?;
            assert!(active_config().is_none(), "disabled");
            Ok::<(), laravel::Error>(())
        })
        .await
}
