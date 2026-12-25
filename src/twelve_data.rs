use std::collections::HashMap;
use std::future::Future;
use std::time::Duration;

use chrono::NaiveDateTime;
use futures_util::StreamExt;
use futures_util::future::{Either, select};
use futures_util::stream;
use serde::Deserialize;
use worker::{Delay, Fetch, Headers, Method, Request, RequestInit};

use crate::candle::Candle;

const CREDITS_PER_MINUTE: usize = 8;
const MAX_CONNECTIONS: usize = 6;
const BATCH_INTERVAL: Duration = Duration::from_secs(61);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(20);

pub type FetchResult = Result<Vec<Candle>, FetchError>;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FetchError {
    #[error("件数制限を超過")]
    RateLimited,
    #[error("サーバーエラー（{0}）")]
    Server(u16),
    #[error("通信エラー（{0}）")]
    Network(String),
    #[error("APIエラー（{code}: {message}）")]
    Api { code: u16, message: String },
    #[error("応答を解析できません（{0}）")]
    Parse(String),
}

impl FetchError {
    fn is_retryable(&self) -> bool {
        matches!(self, Self::RateLimited | Self::Server(_) | Self::Network(_))
    }

    fn from_code(code: u16, message: String) -> Self {
        match code {
            429 => Self::RateLimited,
            500.. => Self::Server(code),
            _ => Self::Api { code, message },
        }
    }
}

#[derive(Deserialize)]
struct Body {
    code: Option<u16>,
    message: Option<String>,
    values: Option<Vec<Row>>,
}

#[derive(Deserialize)]
struct Row {
    datetime: String,
    open: String,
    close: String,
}

impl Row {
    fn into_candle(self) -> Result<Candle, FetchError> {
        let start = NaiveDateTime::parse_from_str(&self.datetime, "%Y-%m-%d %H:%M:%S")
            .map_err(|_| FetchError::Parse(format!("日時 {}", self.datetime)))?
            .and_utc();
        Ok(Candle {
            start,
            open: parse_price(&self.open)?,
            close: parse_price(&self.close)?,
        })
    }
}

fn parse_price(text: &str) -> Result<f64, FetchError> {
    text.parse()
        .ok()
        .filter(|price: &f64| price.is_finite() && *price > 0.0)
        .ok_or_else(|| FetchError::Parse(format!("価格 {text}")))
}

/// 応答を解析する。HTTP 200でも本文がエラーの場合がある。
pub fn parse_response(status: u16, body: &str) -> FetchResult {
    let parsed: Body = match serde_json::from_str(body) {
        Ok(parsed) => parsed,
        Err(_) if status != 200 => {
            return Err(FetchError::from_code(status, "本文なし".to_owned()));
        }
        Err(error) => return Err(FetchError::Parse(error.to_string())),
    };
    let code = parsed.code.unwrap_or(status);
    if code != 200 {
        let message = parsed.message.unwrap_or_default();
        return Err(FetchError::from_code(code, message));
    }
    parsed
        .values
        .ok_or_else(|| FetchError::Parse("valuesがない".to_owned()))?
        .into_iter()
        .map(Row::into_candle)
        .collect()
}

/// 件数制限を守って全銘柄を取得する。一時的な失敗は最大8件まで1度だけ再取得する。
pub async fn fetch_all<'a, F, Fut, S, SFut>(
    symbols: &[&'a str],
    fetch: F,
    sleep: S,
) -> HashMap<&'a str, FetchResult>
where
    F: Fn(&'a str) -> Fut,
    Fut: Future<Output = FetchResult>,
    S: Fn(Duration) -> SFut,
    SFut: Future<Output = ()>,
{
    let mut results = HashMap::new();
    for (index, batch) in symbols.chunks(CREDITS_PER_MINUTE).enumerate() {
        if index > 0 {
            sleep(BATCH_INTERVAL).await;
        }
        results.extend(fetch_batch(batch, &fetch).await);
    }

    let retry: Vec<&'a str> = symbols
        .iter()
        .copied()
        .filter(|symbol| matches!(&results[symbol], Err(error) if error.is_retryable()))
        .take(CREDITS_PER_MINUTE)
        .collect();
    if !retry.is_empty() {
        sleep(BATCH_INTERVAL).await;
        results.extend(fetch_batch(&retry, &fetch).await);
    }
    results
}

async fn fetch_batch<'a, F, Fut>(batch: &[&'a str], fetch: &F) -> Vec<(&'a str, FetchResult)>
where
    F: Fn(&'a str) -> Fut,
    Fut: Future<Output = FetchResult>,
{
    let requests: Vec<_> = batch
        .iter()
        .map(|&symbol| {
            let request = fetch(symbol);
            async move { (symbol, request.await) }
        })
        .collect();
    stream::iter(requests)
        .buffer_unordered(MAX_CONNECTIONS)
        .collect()
        .await
}

pub async fn sleep(duration: Duration) {
    Delay::from(duration).await;
}

pub async fn fetch_hourly(symbol: &str, output_size: u32, api_key: &str) -> FetchResult {
    let request = Box::pin(request(symbol, output_size, api_key));
    match select(request, Delay::from(REQUEST_TIMEOUT)).await {
        Either::Left((result, _)) => {
            let (status, body) = result.map_err(|e| FetchError::Network(e.to_string()))?;
            parse_response(status, &body)
        }
        Either::Right(_) => Err(FetchError::Network("タイムアウト".to_owned())),
    }
}

async fn request(symbol: &str, output_size: u32, api_key: &str) -> worker::Result<(u16, String)> {
    let symbol = symbol.replace('/', "%2F");
    let url = format!(
        "https://api.twelvedata.com/time_series?symbol={symbol}&interval=1h&timezone=UTC&outputsize={output_size}"
    );
    let headers = Headers::new();
    headers.set("Authorization", &format!("apikey {api_key}"))?;
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(headers);
    let mut response = Fetch::Request(Request::new_with_init(&url, &init)?)
        .send()
        .await?;
    Ok((response.status_code(), response.text().await?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_executor::block_on;
    use std::cell::RefCell;

    #[test]
    fn parses_recorded_response() {
        let body = include_str!("../tests/fixtures/usdjpy.json");
        assert_eq!(parse_response(200, body).unwrap().len(), 128);
    }

    #[test]
    fn parses_values() {
        let body = r#"{"meta":{"symbol":"USD/JPY"},"values":[
            {"datetime":"2026-12-24 02:00:00","open":"161.5","high":"162","low":"161","close":"161.7"}
        ],"status":"ok"}"#;
        assert_eq!(
            parse_response(200, body),
            Ok(vec![Candle {
                start: "2026-12-24T02:00:00Z".parse().unwrap(),
                open: 161.5,
                close: 161.7,
            }])
        );
    }

    #[test]
    fn detects_error_body_with_http_200() {
        let body = r#"{"code":400,"message":"bad symbol","status":"error"}"#;
        assert_eq!(
            parse_response(200, body),
            Err(FetchError::Api {
                code: 400,
                message: "bad symbol".into()
            })
        );
    }

    #[test]
    fn detects_rate_limit_in_either_place() {
        let body = r#"{"code":429,"message":"limit","status":"error"}"#;
        assert_eq!(parse_response(200, body), Err(FetchError::RateLimited));
        assert_eq!(parse_response(429, ""), Err(FetchError::RateLimited));
    }

    #[test]
    fn detects_server_error() {
        assert_eq!(parse_response(503, "<html>"), Err(FetchError::Server(503)));
    }

    #[test]
    fn rejects_broken_values() {
        let row = |datetime: &str, open: &str| {
            format!(r#"{{"values":[{{"datetime":"{datetime}","open":"{open}","close":"1.0"}}]}}"#)
        };
        for body in [
            row("2026-12-24 02:00:00", "abc"),
            row("2026-12-24 02:00:00", "NaN"),
            row("2026-12-24 02:00:00", "0"),
            row("2026-12-24", "1.0"),
            "{}".to_owned(),
            "not json".to_owned(),
        ] {
            assert!(
                matches!(parse_response(200, &body), Err(FetchError::Parse(_))),
                "{body}"
            );
        }
    }

    const SYMBOLS: [&str; 10] = ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J"];

    /// 取得と待機の順序を記録しながら`fetch_all`を動かす。
    fn run(
        respond: impl Fn(&str, usize) -> FetchResult,
    ) -> (HashMap<&'static str, FetchResult>, Vec<String>) {
        let log = RefCell::new(Vec::<String>::new());
        let results = block_on(fetch_all(
            &SYMBOLS,
            |symbol| {
                let attempt = log.borrow().iter().filter(|entry| *entry == symbol).count();
                log.borrow_mut().push(symbol.to_owned());
                std::future::ready(respond(symbol, attempt))
            },
            |duration| {
                log.borrow_mut().push(format!("{}s", duration.as_secs()));
                std::future::ready(())
            },
        ));
        (results, log.into_inner())
    }

    #[test]
    fn waits_between_batches_of_eight() {
        let (results, log) = run(|_, _| Ok(vec![]));
        assert_eq!(results.len(), 10);
        assert_eq!(
            log,
            ["A", "B", "C", "D", "E", "F", "G", "H", "61s", "I", "J"]
        );
    }

    #[test]
    fn retries_temporary_failure_once() {
        let (results, log) = run(|symbol, attempt| match (symbol, attempt) {
            ("B", 0) => Err(FetchError::RateLimited),
            ("C", _) => Err(FetchError::Server(500)),
            ("D", _) => Err(FetchError::Parse("x".into())),
            _ => Ok(vec![]),
        });
        assert_eq!(log[11..], ["61s", "B", "C"]);
        assert_eq!(results["B"], Ok(vec![]));
        assert_eq!(results["C"], Err(FetchError::Server(500)));
        assert_eq!(results["D"], Err(FetchError::Parse("x".into())));
    }

    #[test]
    fn retries_at_most_eight() {
        let (results, log) = run(|_, _| Err(FetchError::RateLimited));
        assert_eq!(log.len(), 11 + 1 + 8);
        assert!(results.values().all(Result::is_err));
    }
}
