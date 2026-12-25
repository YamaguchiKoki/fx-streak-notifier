use crate::candle::Timeframe;
use crate::pair::{self, Pair};

/// 1ペアあたり、判定する足の約30本分を確保するための係数。
const BARS_TO_FETCH: u32 = 32;
const TRADING_HOURS_PER_WEEK: u32 = 120;
const WEEKEND_HOURS: u32 = 48;

#[derive(Debug, PartialEq)]
pub struct Config {
    pub timeframe: Timeframe,
    pub min_streak: usize,
    pub pairs: Vec<&'static Pair>,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfigError {
    #[error("TIMEFRAME_HOURSは1, 4, 24のいずれかにしてください: {0}")]
    Timeframe(String),
    #[error("MIN_STREAKは2以上29以下にしてください: {0}")]
    MinStreak(String),
    #[error("PAIRSに対応していないペアがあります: {0}")]
    UnknownPair(String),
    #[error("PAIRSに同じペアが2回あります: {0}")]
    DuplicatePair(String),
    #[error("{0}が設定されていません")]
    Missing(&'static str),
}

impl Config {
    pub fn parse(timeframe: &str, min_streak: &str, pairs: &str) -> Result<Self, ConfigError> {
        let timeframe = match timeframe.trim() {
            "1" => Timeframe::H1,
            "4" => Timeframe::H4,
            "24" => Timeframe::D1,
            other => return Err(ConfigError::Timeframe(other.to_owned())),
        };
        let min_streak = min_streak
            .trim()
            .parse()
            .ok()
            .filter(|n| (2..=29).contains(n))
            .ok_or_else(|| ConfigError::MinStreak(min_streak.to_owned()))?;
        Ok(Self {
            timeframe,
            min_streak,
            pairs: parse_pairs(pairs)?,
        })
    }

    /// 取得する1H足の行数。Twelve Dataは土日の行も返すため、その分を上乗せする。
    pub fn output_size(&self) -> u32 {
        let trading_hours = self.timeframe.hours() * BARS_TO_FETCH;
        let weekends = trading_hours / TRADING_HOURS_PER_WEEK + 1;
        trading_hours + weekends * WEEKEND_HOURS
    }
}

fn parse_pairs(text: &str) -> Result<Vec<&'static Pair>, ConfigError> {
    if text.trim().is_empty() {
        return Err(ConfigError::Missing("PAIRS"));
    }
    let mut pairs = Vec::new();
    for symbol in text.split(',').map(str::trim) {
        let found =
            pair::find(symbol).ok_or_else(|| ConfigError::UnknownPair(symbol.to_owned()))?;
        if pairs.contains(&found) {
            return Err(ConfigError::DuplicatePair(symbol.to_owned()));
        }
        pairs.push(found);
    }
    Ok(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deployed_settings_cover_all_pairs() {
        let wrangler = include_str!("../wrangler.toml");
        let pairs = wrangler
            .lines()
            .find_map(|line| line.strip_prefix("PAIRS = "))
            .unwrap()
            .trim_matches('"');
        let config = Config::parse("4", "3", pairs).unwrap();
        assert_eq!(config.pairs, pair::PAIRS.iter().collect::<Vec<_>>());
    }

    #[test]
    fn output_size_leaves_room_for_weekend_rows() {
        let size = |timeframe| {
            Config::parse(timeframe, "3", "USD/JPY")
                .unwrap()
                .output_size()
        };
        // 週末の48行を除いても、32本分の1H足が残る。
        assert_eq!(size("1"), 32 + 48);
        assert_eq!(size("4"), 128 + 2 * 48);
        assert_eq!(size("24"), 768 + 7 * 48);
    }

    #[test]
    fn accepts_spaces_between_pairs() {
        let config = Config::parse("24", "2", "USD/JPY, EUR/USD").unwrap();
        assert_eq!(config.timeframe, Timeframe::D1);
        assert_eq!(config.pairs.len(), 2);
    }

    #[test]
    fn rejects_invalid_values() {
        let error = |timeframe, streak, pairs| Config::parse(timeframe, streak, pairs).unwrap_err();
        assert_eq!(
            error("2", "3", "USD/JPY"),
            ConfigError::Timeframe("2".into())
        );
        assert_eq!(
            error("4", "1", "USD/JPY"),
            ConfigError::MinStreak("1".into())
        );
        assert_eq!(
            error("4", "30", "USD/JPY"),
            ConfigError::MinStreak("30".into())
        );
        assert_eq!(
            error("4", "x", "USD/JPY"),
            ConfigError::MinStreak("x".into())
        );
        assert_eq!(
            error("4", "3", "BTC/USD"),
            ConfigError::UnknownPair("BTC/USD".into())
        );
        assert_eq!(
            error("4", "3", "USD/JPY,USD/JPY"),
            ConfigError::DuplicatePair("USD/JPY".into())
        );
        assert_eq!(error("4", "3", " "), ConfigError::Missing("PAIRS"));
    }
}
