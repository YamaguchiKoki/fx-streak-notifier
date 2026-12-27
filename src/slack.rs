use std::future::Future;
use std::time::Duration;

use chrono::{DateTime, Utc};
use chrono_tz::Asia::Tokyo;
use futures_util::future::{Either, select};
use worker::{Delay, Fetch, Headers, Method, Request, RequestInit};

use crate::candle::Timeframe;
use crate::config::ConfigError;
use crate::pair::Pair;
use crate::report::{PairError, Report};
use crate::streak::{Direction, Streak};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum SlackError {
    #[error("Slackへの通信に失敗（{0}）")]
    Network(String),
    #[error("Slackがエラーを返しました（{0}）")]
    Status(u16),
}

fn timeframe_name(timeframe: Timeframe) -> &'static str {
    match timeframe {
        Timeframe::H1 => "1H足",
        Timeframe::H4 => "4H足",
        Timeframe::D1 => "日足",
    }
}

fn chart_link(pair: &Pair, timeframe: Timeframe) -> String {
    let symbol = pair.symbol.replace('/', "");
    let interval = match timeframe {
        Timeframe::H1 => "60",
        Timeframe::H4 => "240",
        Timeframe::D1 => "D",
    };
    format!(
        "<https://jp.tradingview.com/chart/?symbol=FX_IDC:{symbol}&interval={interval}|{}>",
        pair.name
    )
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn jst(now: DateTime<Utc>) -> String {
    now.with_timezone(&Tokyo)
        .format("%-m/%-d %H:%M")
        .to_string()
}

fn hit_lines(report: &Report, direction: Direction) -> Vec<String> {
    report
        .hits
        .iter()
        .filter(|(_, streak)| streak.direction == direction)
        .map(
            |(
                pair,
                Streak {
                    count, at_least, ..
                },
            )| {
                let suffix = if *at_least { "本以上" } else { "本" };
                format!("・{}  {count}{suffix}", chart_link(pair, report.timeframe))
            },
        )
        .collect()
}

pub fn format_report(report: &Report) -> String {
    let min_move = if report.min_move > 0.0 {
        format!("・値幅{}本分以上", report.min_move)
    } else {
        String::new()
    };
    let mut sections = vec![format!(
        "📊 {} {}本以上連続{min_move}（{}時点）",
        timeframe_name(report.timeframe),
        report.min_streak,
        jst(report.now)
    )];

    let all_stale = report
        .failures
        .iter()
        .all(|(_, error)| matches!(error, PairError::Stale(_)));
    if report.evaluated == 0 && all_stale {
        sections.push("休場またはデータ未更新のため判定なし".to_owned());
        return sections.join("\n\n");
    }

    if report.evaluated == 0 {
        sections.push("⚠️ 判定できたペアがありません".to_owned());
    } else if report.hits.is_empty() {
        sections.push("該当なし".to_owned());
    }
    for (title, direction) in [("🔵 陽線", Direction::Up), ("🔴 陰線", Direction::Down)] {
        let lines = hit_lines(report, direction);
        if !lines.is_empty() {
            sections.push(format!("{title}\n{}", lines.join("\n")));
        }
    }

    if report.failures.is_empty() {
        sections.push("取得失敗：なし".to_owned());
    } else {
        let lines: Vec<_> = report
            .failures
            .iter()
            .map(|(pair, error)| format!("・{}：{}", pair.name, escape(&error.to_string())))
            .collect();
        sections.push(format!("取得失敗：\n{}", lines.join("\n")));
    }
    sections.join("\n\n")
}

pub fn format_config_error(error: &ConfigError) -> String {
    format!(
        "⚠️ 設定エラーのため判定できません\n{}",
        escape(&error.to_string())
    )
}

/// 失敗したら1度だけ再送する。
pub async fn send_with_retry<F, Fut>(attempt: F) -> Result<(), SlackError>
where
    F: Fn() -> Fut,
    Fut: Future<Output = Result<(), SlackError>>,
{
    match attempt().await {
        Ok(()) => Ok(()),
        Err(_) => attempt().await,
    }
}

pub async fn post(webhook_url: &str, text: &str) -> Result<(), SlackError> {
    let request = Box::pin(request(webhook_url, text));
    match select(request, Delay::from(REQUEST_TIMEOUT)).await {
        Either::Left((Ok(200), _)) => Ok(()),
        Either::Left((Ok(status), _)) => Err(SlackError::Status(status)),
        Either::Left((Err(error), _)) => Err(SlackError::Network(error.to_string())),
        Either::Right(_) => Err(SlackError::Network("タイムアウト".to_owned())),
    }
}

async fn request(webhook_url: &str, text: &str) -> worker::Result<u16> {
    let headers = Headers::new();
    headers.set("Content-Type", "application/json")?;
    let body = serde_json::json!({ "text": text, "unfurl_links": false }).to_string();
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(body.into()));
    let response = Fetch::Request(Request::new_with_init(webhook_url, &init)?)
        .send()
        .await?;
    Ok(response.status_code())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::candle::StaleData;
    use crate::pair;
    use crate::twelve_data::FetchError;
    use futures_executor::block_on;
    use std::cell::Cell;

    fn report() -> Report {
        Report {
            now: "2026-12-25T01:05:00Z".parse().unwrap(),
            timeframe: Timeframe::H4,
            min_streak: 3,
            min_move: 3.0,
            evaluated: 32,
            hits: vec![],
            failures: vec![],
        }
    }

    fn hit(symbol: &str, direction: Direction, count: usize) -> (&'static Pair, Streak) {
        let streak = Streak {
            direction,
            count,
            at_least: count >= 30,
        };
        (pair::find(symbol).unwrap(), streak)
    }

    #[test]
    fn formats_hits_by_direction() {
        let report = Report {
            hits: vec![
                hit("USD/CHF", Direction::Down, 30),
                hit("USD/JPY", Direction::Up, 4),
                hit("AUD/NZD", Direction::Down, 3),
            ],
            ..report()
        };
        assert_eq!(
            format_report(&report),
            "📊 4H足 3本以上連続・値幅3本分以上（12/25 10:05時点）\n\n\
             🔵 陽線\n\
             ・<https://jp.tradingview.com/chart/?symbol=FX_IDC:USDJPY&interval=240|米ドル/円>  4本\n\n\
             🔴 陰線\n\
             ・<https://jp.tradingview.com/chart/?symbol=FX_IDC:USDCHF&interval=240|米ドル/スイス>  30本以上\n\
             ・<https://jp.tradingview.com/chart/?symbol=FX_IDC:AUDNZD&interval=240|豪ドル/NZドル>  3本\n\n\
             取得失敗：なし"
        );
    }

    #[test]
    fn formats_no_hits() {
        assert_eq!(
            format_report(&report()),
            "📊 4H足 3本以上連続・値幅3本分以上（12/25 10:05時点）\n\n該当なし\n\n取得失敗：なし"
        );
    }

    #[test]
    fn omits_move_condition_when_disabled() {
        let report = Report {
            min_move: 0.0,
            ..report()
        };
        assert!(format_report(&report).starts_with("📊 4H足 3本以上連続（12/25 10:05時点）"));
    }

    #[test]
    fn lists_failures_with_reason() {
        let report = Report {
            evaluated: 30,
            failures: vec![
                (pair::find("HUF/JPY").unwrap(), StaleData.into()),
                (
                    pair::find("USD/JPY").unwrap(),
                    FetchError::Parse("<html>".into()).into(),
                ),
            ],
            ..report()
        };
        assert!(format_report(&report).ends_with(
            "該当なし\n\n取得失敗：\n\
             ・ハンガリー/円：データ未更新\n\
             ・米ドル/円：応答を解析できません（&lt;html&gt;）"
        ));
    }

    #[test]
    fn all_stale_is_reported_as_closed_or_delayed() {
        let report = Report {
            evaluated: 0,
            failures: vec![(pair::find("USD/JPY").unwrap(), StaleData.into())],
            ..report()
        };
        assert!(format_report(&report).ends_with("\n\n休場またはデータ未更新のため判定なし"));
    }

    #[test]
    fn all_failed_is_not_reported_as_no_hits() {
        let report = Report {
            evaluated: 0,
            failures: vec![(
                pair::find("USD/JPY").unwrap(),
                FetchError::RateLimited.into(),
            )],
            ..report()
        };
        let text = format_report(&report);
        assert!(text.contains("判定できたペアがありません"));
        assert!(text.contains("・米ドル/円：件数制限を超過"));
        assert!(!text.contains("該当なし"));
    }

    #[test]
    fn retries_slack_once() {
        let run = |failures: usize| {
            let calls = Cell::new(0);
            let result = block_on(send_with_retry(|| {
                calls.set(calls.get() + 1);
                std::future::ready(if calls.get() <= failures {
                    Err(SlackError::Status(500))
                } else {
                    Ok(())
                })
            }));
            (result, calls.get())
        };
        assert_eq!(run(0), (Ok(()), 1));
        assert_eq!(run(1), (Ok(()), 2));
        assert_eq!(run(2), (Err(SlackError::Status(500)), 2));
    }
}
