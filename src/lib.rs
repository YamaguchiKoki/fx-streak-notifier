pub mod candle;
pub mod config;
pub mod pair;
pub mod report;
pub mod slack;
pub mod streak;
pub mod twelve_data;

use chrono::{DateTime, Utc};
use worker::{Env, ScheduleContext, ScheduledEvent, console_error, event};

use config::{Config, ConfigError};

#[event(scheduled)]
async fn scheduled(event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    if let Err(error) = run(&event, &env).await {
        console_error!("{error}");
        // Cloudflare側でも失敗として記録されるよう、異常終了させる。
        panic!("{error}");
    }
}

#[derive(Debug, thiserror::Error)]
enum AppError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Slack(#[from] slack::SlackError),
    #[error("起動時刻が不正です")]
    InvalidTime,
}

async fn run(event: &ScheduledEvent, env: &Env) -> Result<(), AppError> {
    let webhook_url = secret(env, "SLACK_WEBHOOK_URL")?;
    let now =
        DateTime::from_timestamp_millis(event.schedule() as i64).ok_or(AppError::InvalidTime)?;
    let text = match build_report(env, now).await {
        Ok(report) => slack::format_report(&report),
        Err(error) => slack::format_config_error(&error),
    };
    slack::send_with_retry(|| slack::post(&webhook_url, &text)).await?;
    Ok(())
}

async fn build_report(env: &Env, now: DateTime<Utc>) -> Result<report::Report, ConfigError> {
    let config = Config::parse(
        &var(env, "TIMEFRAME_HOURS")?,
        &var(env, "MIN_STREAK")?,
        &var(env, "MIN_MOVE")?,
        &var(env, "PAIRS")?,
    )?;
    let api_key = secret(env, "TWELVE_DATA_API_KEY")?;
    let output_size = config.output_size();
    let fetched = twelve_data::fetch_all(
        &report::required_symbols(&config.pairs),
        |symbol| twelve_data::fetch_hourly(symbol, output_size, &api_key),
        twelve_data::sleep,
    )
    .await;
    Ok(report::evaluate(&config, &fetched, now))
}

fn var(env: &Env, name: &'static str) -> Result<String, ConfigError> {
    env.var(name)
        .map(|value| value.to_string())
        .map_err(|_| ConfigError::Missing(name))
}

fn secret(env: &Env, name: &'static str) -> Result<String, ConfigError> {
    env.secret(name)
        .map(|value| value.to_string())
        .map_err(|_| ConfigError::Missing(name))
}
