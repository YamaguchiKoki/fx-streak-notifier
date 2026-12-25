use std::collections::BTreeMap;

use chrono::{DateTime, Datelike, Duration, Timelike, Utc, Weekday};
use chrono_tz::America::New_York;

const SESSION_HOUR: u32 = 17;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Candle {
    pub start: DateTime<Utc>,
    pub open: f64,
    pub close: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Timeframe {
    H1,
    H4,
    D1,
}

impl Timeframe {
    pub fn hours(self) -> u32 {
        match self {
            Self::H1 => 1,
            Self::H4 => 4,
            Self::D1 => 24,
        }
    }

    fn duration(self) -> Duration {
        Duration::hours(i64::from(self.hours()))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("データ未更新")]
pub struct StaleData;

/// `t`を含む足の開始時刻。ニューヨーク時間17:00を起点に区切る。
pub fn bar_start(t: DateTime<Utc>, timeframe: Timeframe) -> DateTime<Utc> {
    let local = t.with_timezone(&New_York);
    let since_session = (local.hour() + 24 - SESSION_HOUR) % 24;
    let into_bar = Duration::hours(i64::from(since_session % timeframe.hours()))
        + Duration::minutes(i64::from(local.minute()))
        + Duration::seconds(i64::from(local.second()))
        + Duration::nanoseconds(i64::from(local.nanosecond()));
    t - into_bar
}

fn is_trading(t: DateTime<Utc>) -> bool {
    let local = t.with_timezone(&New_York);
    match local.weekday() {
        Weekday::Sat => false,
        Weekday::Sun => local.hour() >= SESSION_HOUR,
        Weekday::Fri => local.hour() < SESSION_HOUR,
        _ => true,
    }
}

/// `now`の時点で確定しているはずの、最新の足の開始時刻。
pub fn expected_latest(now: DateTime<Utc>, timeframe: Timeframe) -> DateTime<Utc> {
    let previous = |start| bar_start(start - Duration::hours(1), timeframe);
    let mut start = previous(bar_start(now, timeframe));
    while !is_trading(start) {
        start = previous(start);
    }
    start
}

/// 1H足を確定済みの足へ集約し、古い順に返す。
pub fn aggregate(
    hourly: &[Candle],
    timeframe: Timeframe,
    now: DateTime<Utc>,
) -> Result<Vec<Candle>, StaleData> {
    let expected = expected_latest(now, timeframe);
    let end = expected + timeframe.duration();

    let sorted: BTreeMap<_, _> = hourly
        .iter()
        .filter(|c| c.start < end && is_trading(c.start))
        .map(|c| (c.start, c))
        .collect();

    // 最新の足の最後の1時間がなければ、終値が確定していない。
    if !sorted.contains_key(&(end - Duration::hours(1))) {
        return Err(StaleData);
    }

    let mut bars: Vec<Candle> = Vec::new();
    for candle in sorted.into_values() {
        let start = bar_start(candle.start, timeframe);
        match bars.last_mut() {
            Some(bar) if bar.start == start => bar.close = candle.close,
            // 取得範囲の先頭にある、途中から始まる足は始値が分からないので捨てる。
            None if candle.start != start => {}
            _ => bars.push(Candle { start, ..*candle }),
        }
    }
    Ok(bars)
}

/// 時刻が一致する足どうしを割り算し、合成ペアの足を作る。
pub fn divide(numerator: &[Candle], denominator: &[Candle]) -> Vec<Candle> {
    let by_start: BTreeMap<_, _> = denominator.iter().map(|c| (c.start, c)).collect();
    numerator
        .iter()
        .filter_map(|n| {
            by_start.get(&n.start).map(|d| Candle {
                start: n.start,
                open: n.open / d.open,
                close: n.close / d.close,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(text: &str) -> DateTime<Utc> {
        format!("{text}:00Z").parse().unwrap()
    }

    /// `from`から`hours`本の1H足。値は1時間ごとに1ずつ上がる。
    fn rising(from: &str, hours: i64) -> Vec<Candle> {
        (0..hours)
            .map(|i| Candle {
                start: utc(from) + Duration::hours(i),
                open: 100.0 + i as f64,
                close: 101.0 + i as f64,
            })
            .collect()
    }

    #[test]
    fn winter_bars_start_at_19_jst() {
        // 日本時間 12/24 22:59 → 19:00開始
        assert_eq!(
            bar_start(utc("2026-12-24T13:59"), Timeframe::H4),
            utc("2026-12-24T10:00")
        );
    }

    #[test]
    fn summer_bars_start_at_18_jst() {
        // 日本時間 7/1 21:59 → 18:00開始
        assert_eq!(
            bar_start(utc("2026-07-01T12:59"), Timeframe::H4),
            utc("2026-07-01T09:00")
        );
    }

    #[test]
    fn daily_bar_starts_at_17_new_york() {
        assert_eq!(
            bar_start(utc("2026-12-24T13:00"), Timeframe::D1),
            utc("2026-12-23T22:00")
        );
    }

    #[test]
    fn expected_latest_for_each_run() {
        let cases = [
            // 冬の朝: 日本時間3時開始、7時確定
            ("2026-12-24T01:05", "2026-12-23T18:00"),
            // 冬の夜: 日本時間15時開始、19時確定
            ("2026-12-24T11:05", "2026-12-24T06:00"),
            // 夏の朝: 日本時間6時開始、10時確定
            ("2026-07-01T01:05", "2026-06-30T21:00"),
            // 夏の夜: 日本時間14時開始、18時確定
            ("2026-07-01T11:05", "2026-07-01T05:00"),
            // 冬の月曜朝: 金曜の最終足
            ("2026-12-21T01:05", "2026-12-18T18:00"),
            // 夏の月曜朝: 週明け最初の足
            ("2026-07-06T01:05", "2026-07-05T21:00"),
            // 終了時刻と同時刻なら確定済み
            ("2026-07-01T01:00", "2026-06-30T21:00"),
            // 夏時間へ切り替わった直後の月曜朝
            ("2026-03-09T01:05", "2026-03-08T21:00"),
            // 冬時間へ切り替わった直後の月曜朝
            ("2026-11-02T01:05", "2026-10-30T17:00"),
        ];
        for (now, expected) in cases {
            assert_eq!(
                expected_latest(utc(now), Timeframe::H4),
                utc(expected),
                "now = {now}"
            );
        }
    }

    #[test]
    fn aggregates_open_and_close_and_drops_forming_bar() {
        // 日本時間 12/24 11:00〜20:00台。19時開始の足は形成中。
        let bars = aggregate(
            &rising("2026-12-24T02:00", 10),
            Timeframe::H4,
            utc("2026-12-24T11:05"),
        )
        .unwrap();
        assert_eq!(
            bars,
            vec![
                Candle {
                    start: utc("2026-12-24T02:00"),
                    open: 100.0,
                    close: 104.0
                },
                Candle {
                    start: utc("2026-12-24T06:00"),
                    open: 104.0,
                    close: 108.0
                },
            ]
        );
    }

    #[test]
    fn accepts_newest_first_input() {
        let mut hourly = rising("2026-12-24T02:00", 10);
        let now = utc("2026-12-24T11:05");
        let expected = aggregate(&hourly, Timeframe::H4, now);
        hourly.reverse();
        assert_eq!(aggregate(&hourly, Timeframe::H4, now), expected);
    }

    #[test]
    fn missing_last_hour_is_stale() {
        // 日本時間18時台の足がない。
        assert_eq!(
            aggregate(
                &rising("2026-12-24T02:00", 7),
                Timeframe::H4,
                utc("2026-12-24T11:05")
            ),
            Err(StaleData)
        );
    }

    #[test]
    fn empty_input_is_stale() {
        assert_eq!(
            aggregate(&[], Timeframe::H4, utc("2026-12-24T11:05")),
            Err(StaleData)
        );
    }

    #[test]
    fn older_gap_is_tolerated() {
        let mut hourly = rising("2026-12-24T02:00", 8);
        hourly.remove(2);
        let bars = aggregate(&hourly, Timeframe::H4, utc("2026-12-24T11:05")).unwrap();
        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].close, 104.0);
    }

    #[test]
    fn partial_first_bar_is_dropped() {
        let bars = aggregate(
            &rising("2026-12-24T03:00", 7),
            Timeframe::H4,
            utc("2026-12-24T11:05"),
        )
        .unwrap();
        assert_eq!(bars.len(), 1);
        assert_eq!(bars[0].start, utc("2026-12-24T06:00"));
    }

    #[test]
    fn weekend_candles_are_ignored() {
        // 金曜 18:00 UTC〜月曜 2:00 UTC。土日の足も混ざっている。
        let bars = aggregate(
            &rising("2026-12-18T18:00", 56),
            Timeframe::H4,
            utc("2026-12-21T02:05"),
        )
        .unwrap();
        let starts: Vec<_> = bars.iter().map(|b| b.start).collect();
        assert_eq!(starts, [utc("2026-12-18T18:00"), utc("2026-12-20T22:00")]);
    }

    #[test]
    fn divide_uses_only_matching_hours() {
        let candle = |start, open, close| Candle {
            start: utc(start),
            open,
            close,
        };
        let usdjpy = [
            candle("2026-12-24T01:00", 160.0, 162.0),
            candle("2026-12-24T02:00", 162.0, 161.0),
        ];
        let usdcnh = [candle("2026-12-24T01:00", 8.0, 7.5)];
        assert_eq!(
            divide(&usdjpy, &usdcnh),
            vec![candle("2026-12-24T01:00", 20.0, 21.6)]
        );
    }
}
