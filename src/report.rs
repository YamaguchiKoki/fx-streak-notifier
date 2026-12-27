use std::cmp::Reverse;
use std::collections::HashMap;

use chrono::{DateTime, Utc};

use crate::candle::{Candle, StaleData, Timeframe, aggregate, divide};
use crate::config::Config;
use crate::pair::Pair;
use crate::streak::{Streak, detect, move_ratio};
use crate::twelve_data::{FetchError, FetchResult};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairError {
    #[error(transparent)]
    Stale(#[from] StaleData),
    #[error(transparent)]
    Fetch(#[from] FetchError),
}

#[derive(Debug, PartialEq)]
pub struct Report {
    pub now: DateTime<Utc>,
    pub timeframe: Timeframe,
    pub min_streak: usize,
    pub min_move: f64,
    /// 判定できたペアの数。
    pub evaluated: usize,
    /// 本数の多い順。同数なら設定の順。
    pub hits: Vec<(&'static Pair, Streak)>,
    pub failures: Vec<(&'static Pair, PairError)>,
}

/// Twelve Dataにないペアを、分子÷分母で合成するための対応表。
fn synthetic_legs(symbol: &str) -> Option<(&'static str, &'static str)> {
    (symbol == "CNH/JPY").then_some(("USD/JPY", "USD/CNH"))
}

/// 取得が必要な銘柄を、重複なく設定の順に並べる。
pub fn required_symbols(pairs: &[&'static Pair]) -> Vec<&'static str> {
    let mut symbols = Vec::new();
    for pair in pairs {
        let needed = match synthetic_legs(pair.symbol) {
            Some((numerator, denominator)) => vec![numerator, denominator],
            None => vec![pair.symbol],
        };
        for symbol in needed {
            if !symbols.contains(&symbol) {
                symbols.push(symbol);
            }
        }
    }
    symbols
}

pub fn evaluate(
    config: &Config,
    fetched: &HashMap<&str, FetchResult>,
    now: DateTime<Utc>,
) -> Report {
    let mut report = Report {
        now,
        timeframe: config.timeframe,
        min_streak: config.min_streak,
        min_move: config.min_move,
        evaluated: 0,
        hits: Vec::new(),
        failures: Vec::new(),
    };
    for &pair in &config.pairs {
        match evaluate_pair(pair, fetched, config, now) {
            Ok(streak) => {
                report.evaluated += 1;
                if let Some(streak) = streak {
                    report.hits.push((pair, streak));
                }
            }
            Err(error) => report.failures.push((pair, error)),
        }
    }
    report.hits.sort_by_key(|(_, streak)| Reverse(streak.count));
    report
}

/// 条件に合う連続があれば返す。
fn evaluate_pair(
    pair: &Pair,
    fetched: &HashMap<&str, FetchResult>,
    config: &Config,
    now: DateTime<Utc>,
) -> Result<Option<Streak>, PairError> {
    let bars = match synthetic_legs(pair.symbol) {
        Some((numerator, denominator)) => {
            let hourly = divide(hourly(fetched, numerator)?, hourly(fetched, denominator)?);
            aggregate(&hourly, config.timeframe, now)?
        }
        None => aggregate(hourly(fetched, pair.symbol)?, config.timeframe, now)?,
    };
    Ok(detect(&bars).filter(|streak| {
        streak.count >= config.min_streak && move_ratio(&bars, streak.count) >= config.min_move
    }))
}

fn hourly<'a>(
    fetched: &'a HashMap<&str, FetchResult>,
    symbol: &str,
) -> Result<&'a [Candle], FetchError> {
    match fetched.get(symbol) {
        Some(Ok(candles)) => Ok(candles),
        Some(Err(error)) => Err(error.clone()),
        None => Err(FetchError::Network("未取得".to_owned())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pair;
    use crate::streak::Direction;
    use chrono::Duration;

    fn now() -> DateTime<Utc> {
        "2026-12-24T11:05:00Z".parse().unwrap()
    }

    /// 最新の確定足まで続く、4H足`bars`本分の1H足。1時間ごとに`change`ずつ動く。
    fn trend(bars: i64, change: f64) -> FetchResult {
        let end: DateTime<Utc> = "2026-12-24T10:00:00Z".parse().unwrap();
        let hours = bars * 4;
        Ok((0..hours)
            .map(|i| Candle {
                start: end - Duration::hours(hours - i),
                open: 100.0 + change * i as f64,
                close: 100.0 + change * (i + 1) as f64,
            })
            .collect())
    }

    fn config(pairs: &str) -> Config {
        Config::parse("4", "3", "0", pairs).unwrap()
    }

    #[test]
    fn synthetic_pair_requires_both_legs_without_duplicates() {
        assert_eq!(
            required_symbols(&config("CNH/JPY").pairs),
            ["USD/JPY", "USD/CNH"]
        );
        let all: Vec<_> = pair::PAIRS.iter().collect();
        let symbols = required_symbols(&all);
        assert_eq!(symbols.len(), 32);
        assert!(!symbols.contains(&"CNH/JPY"));
    }

    #[test]
    fn sorts_hits_and_excludes_short_streaks() {
        let fetched = HashMap::from([
            ("USD/JPY", trend(3, 0.1)),
            ("EUR/JPY", trend(2, 0.1)),
            ("GBP/JPY", trend(4, -0.1)),
            ("EUR/USD", trend(3, -0.1)),
        ]);
        let report = evaluate(&config("USD/JPY,EUR/JPY,GBP/JPY,EUR/USD"), &fetched, now());
        let hits: Vec<_> = report
            .hits
            .iter()
            .map(|(pair, streak)| (pair.symbol, streak.direction, streak.count))
            .collect();
        assert_eq!(
            hits,
            [
                ("GBP/JPY", Direction::Down, 4),
                ("USD/JPY", Direction::Up, 3),
                ("EUR/USD", Direction::Down, 3),
            ]
        );
        assert_eq!(report.evaluated, 4);
        assert!(report.failures.is_empty());
    }

    #[test]
    fn excludes_streaks_with_small_moves() {
        // 大きく上がったあと、`change`ずつ3本下げる。
        let after_rally = |change: f64| {
            let mut candles = trend(6, 1.0).unwrap();
            for (i, candle) in candles.iter_mut().skip(12).enumerate() {
                candle.open = 112.0 + change * i as f64;
                candle.close = 112.0 + change * (i + 1) as f64;
            }
            Ok(candles)
        };
        let fetched = HashMap::from([
            ("USD/JPY", after_rally(-0.1)),
            ("EUR/JPY", after_rally(-1.5)),
        ]);
        let pairs = "USD/JPY,EUR/JPY";
        let symbols = |min_move| {
            let config = Config::parse("4", "3", min_move, pairs).unwrap();
            let report = evaluate(&config, &fetched, now());
            assert_eq!(report.evaluated, 2);
            report
                .hits
                .iter()
                .map(|(pair, _)| pair.symbol)
                .collect::<Vec<_>>()
        };
        assert_eq!(symbols("0"), ["USD/JPY", "EUR/JPY"]);
        assert_eq!(symbols("3"), ["EUR/JPY"]);
    }

    #[test]
    fn failure_of_one_pair_does_not_stop_others() {
        let fetched = HashMap::from([
            ("USD/JPY", trend(3, 0.1)),
            ("EUR/JPY", Err(FetchError::RateLimited)),
            ("GBP/JPY", Ok(vec![])),
        ]);
        let report = evaluate(&config("USD/JPY,EUR/JPY,GBP/JPY"), &fetched, now());
        assert_eq!(report.hits.len(), 1);
        assert_eq!(report.evaluated, 1);
        assert_eq!(
            report.failures,
            [
                (
                    pair::find("EUR/JPY").unwrap(),
                    PairError::Fetch(FetchError::RateLimited)
                ),
                (pair::find("GBP/JPY").unwrap(), PairError::Stale(StaleData)),
            ]
        );
    }

    #[test]
    fn synthesizes_cnh_jpy() {
        let fetched = HashMap::from([("USD/JPY", trend(3, 0.1)), ("USD/CNH", trend(3, -0.1))]);
        let report = evaluate(&config("CNH/JPY"), &fetched, now());
        assert_eq!(report.hits[0].1.direction, Direction::Up);
        assert_eq!(report.hits[0].1.count, 3);
    }

    #[test]
    fn synthetic_pair_fails_when_a_leg_fails() {
        let fetched = HashMap::from([
            ("USD/JPY", trend(3, 0.1)),
            ("USD/CNH", Err(FetchError::Server(500))),
        ]);
        let report = evaluate(&config("CNH/JPY"), &fetched, now());
        assert_eq!(
            report.failures[0].1,
            PairError::Fetch(FetchError::Server(500))
        );
    }
}
