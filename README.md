![Laravel Rust Settings Discord Logger](banners/laravel-rust-settings-discord-logger.png)

# Laravel Rust Settings Discord Logger

[![Release](https://img.shields.io/github/v/release/jeffersongoncalves/laravel-rust-settings-discord-logger?style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-settings-discord-logger/releases)
[![Tests](https://img.shields.io/github/actions/workflow/status/jeffersongoncalves/laravel-rust-settings-discord-logger/tests.yml?branch=main&label=tests&style=flat-square)](https://github.com/jeffersongoncalves/laravel-rust-settings-discord-logger/actions/workflows/tests.yml)
[![License](https://img.shields.io/github/license/jeffersongoncalves/laravel-rust-settings-discord-logger?style=flat-square)](LICENSE.md)

Manage [laravel-rust-discord-logger](https://github.com/jeffersongoncalves/laravel-rust-discord-logger) from the database instead of the environment, for [Laravel for Rust](https://laravel.com/rust). The webhook URL, minimum level, mentions, per-level webhooks, deduplication and rate limits are stored with [laravel-rust-settings](https://github.com/jeffersongoncalves/laravel-rust-settings) and applied at runtime: change them without a deploy.

Rust port of [jeffersongoncalves/laravel-settings-discord-logger](https://github.com/jeffersongoncalves/laravel-settings-discord-logger). It uses the same `settings` rows (group `discord-logger`, encrypted `webhook_url` and `level_webhooks`), so a PHP app and a Rust app with the same `APP_KEY` share them.

> Laravel for Rust is in beta (0.x). This crate follows it and may break with it until 1.0.

## Installation

```toml
[dependencies]
jeffersongoncalves-laravel-rust-settings-discord-logger = "0.1"
jeffersongoncalves-laravel-rust-settings = "0.1"
```

Register it **instead of** `DiscordLoggerServiceProvider`, together with the settings provider (it creates the `settings` table):

```rust
use laravel_rust_settings::SettingsServiceProvider;
use laravel_rust_settings_discord_logger::SettingsDiscordLoggerServiceProvider;

Application::configure()
    .with_providers(|providers| {
        providers.add(SettingsServiceProvider);
        providers.add(SettingsDiscordLoggerServiceProvider);
    })
```

`APP_KEY` is required: the webhooks are stored encrypted.

## How it works

- On boot the stored settings are layered over the env config of laravel-rust-discord-logger (`LOG_DISCORD_WEBHOOK_URL`, ...).
- An empty stored webhook keeps `LOG_DISCORD_WEBHOOK_URL`, so secrets can stay in the environment.
- Properties without a row use the PHP migration defaults (`level` `error`, 5-minute deduplication, ...). Those win over `LOG_DISCORD_LEVEL`, `DISCORD_LOGGER_DEDUP_WINDOW` and `DISCORD_LOGGER_RATE_LIMIT`.
- If the settings can't be read (table not migrated yet, database down), the plain env config is used. Logging never breaks the app.
- `enabled = false` turns the Discord layer off.
- After saving, call `apply()` so the running process picks up the change.

## Usage

```rust
use laravel_rust_settings::{get, save};
use laravel_rust_settings_discord_logger::{DiscordLoggerSettings, apply};

let mut settings = get::<DiscordLoggerSettings>().await?;
settings.webhook_url = "https://discord.com/api/webhooks/...".into();
settings.level = "warning".into();
settings.mentions.insert("CRITICAL".into(), "@here".into());
save(&settings).await?;
apply().await?;
```

| Setting | Rust logger |
|---|---|
| `enabled` | layer on/off |
| `webhook_url` *(encrypted)* | `webhook_url` (empty = keep env) |
| `level` | `level`: Monolog names mapped to `tracing` (`notice` = INFO, `critical`/`alert`/`emergency` = ERROR) |
| `from_name`, `from_avatar_url` | webhook username and avatar |
| `level_webhooks` *(encrypted)*, `mentions` | `webhooks`, `mentions`, keyed by UPPERCASE Monolog level |
| `grouping_strategy`, `grouping_normalize` | `grouping` (`exception` = call site), `normalize` |
| `deduplication_*` | `dedup_window` (0 when disabled), `dedup_summary` |
| `rate_limit_*` | per-minute limits: `max` per `per_seconds` converted to per minute, rounded up, at least 1 (0 = unlimited when disabled) |
| `runtime_context`, `stacktrace`, `attach_stacktrace`, `queue_enabled` | stored for the PHP app; no Rust equivalent |

Redaction and ignored targets stay in code (`DiscordLoggerConfig`).

## Differences from laravel-rust-discord-logger

Each message is sent once: unlike laravel-rust-discord-logger, 429/5xx responses are not retried. Failures are printed to stderr.

## Testing

```bash
cargo test
```

The tests use `refresh_database` with SQLite. On Windows, sqlx can't rebuild the per-test database URL from a drive-letter path. Run the tests in CI or in Linux/WSL instead.

## License

The MIT License (MIT). See [LICENSE](LICENSE.md).
