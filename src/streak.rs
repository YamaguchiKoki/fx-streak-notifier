use crate::candle::Candle;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Streak {
    pub direction: Direction,
    pub count: usize,
    /// 取得範囲の全足が同じ向き。実際の本数はこれより多い可能性がある。
    pub at_least: bool,
}

fn direction(candle: &Candle) -> Option<Direction> {
    if candle.close > candle.open {
        Some(Direction::Up)
    } else if candle.close < candle.open {
        Some(Direction::Down)
    } else {
        None
    }
}

/// 古い順に並んだ確定足から、最新の足まで続く連続を求める。
pub fn detect(bars: &[Candle]) -> Option<Streak> {
    let latest = direction(bars.last()?)?;
    let count = bars
        .iter()
        .rev()
        .take_while(|bar| direction(bar) == Some(latest))
        .count();
    Some(Streak {
        direction: latest,
        count,
        at_least: count == bars.len(),
    })
}

/// 直近`count`本の合計の値幅が、`bars`全体の平均的な足（実体）の何本分にあたるか。
pub fn move_ratio(bars: &[Candle], count: usize) -> f64 {
    let streak = &bars[bars.len().saturating_sub(count)..];
    let (Some(first), Some(last)) = (streak.first(), streak.last()) else {
        return 0.0;
    };
    let total: f64 = bars.iter().map(|bar| (bar.close - bar.open).abs()).sum();
    let average = total / bars.len() as f64;
    if average == 0.0 {
        return 0.0;
    }
    (last.close - first.open).abs() / average
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{DateTime, Duration, Utc};

    /// 値動きの列から足を作る。正なら陽線、負なら陰線、0なら同値。
    fn bars(moves: &[f64]) -> Vec<Candle> {
        let first: DateTime<Utc> = "2026-12-21T22:00:00Z".parse().unwrap();
        moves
            .iter()
            .enumerate()
            .map(|(i, change)| Candle {
                start: first + Duration::hours(4 * i as i64),
                open: 100.0,
                close: 100.0 + change,
            })
            .collect()
    }

    fn streak(direction: Direction, count: usize, at_least: bool) -> Option<Streak> {
        Some(Streak {
            direction,
            count,
            at_least,
        })
    }

    #[test]
    fn counts_up_until_opposite() {
        assert_eq!(
            detect(&bars(&[1.0, -1.0, 1.0, 1.0, 1.0])),
            streak(Direction::Up, 3, false)
        );
    }

    #[test]
    fn counts_down_until_opposite() {
        assert_eq!(
            detect(&bars(&[1.0, -1.0, -1.0])),
            streak(Direction::Down, 2, false)
        );
    }

    #[test]
    fn unchanged_bar_stops_the_count() {
        assert_eq!(
            detect(&bars(&[1.0, 0.0, 1.0, 1.0])),
            streak(Direction::Up, 2, false)
        );
    }

    #[test]
    fn unchanged_latest_bar_has_no_streak() {
        assert_eq!(detect(&bars(&[1.0, 1.0, 0.0])), None);
    }

    #[test]
    fn whole_window_is_marked_at_least() {
        assert_eq!(
            detect(&bars(&[1.0, 1.0, 1.0])),
            streak(Direction::Up, 3, true)
        );
    }

    #[test]
    fn empty_has_no_streak() {
        assert_eq!(detect(&[]), None);
    }

    #[test]
    fn move_ratio_compares_net_move_with_average_body() {
        // 最初の始値100から最後の終値104まで4動いた。実体の平均は(6+2+4)/3 = 4。
        let ratio = move_ratio(&bars(&[-6.0, 2.0, 4.0]), 2);
        assert!((ratio - 1.0).abs() < 1e-9, "{ratio}");
        // 下落でも正の値になる。
        let ratio = move_ratio(&bars(&[2.0, -1.0, -3.0]), 2);
        assert!((ratio - 1.5).abs() < 1e-9, "{ratio}");
    }

    #[test]
    fn move_ratio_is_zero_without_movement() {
        assert_eq!(move_ratio(&[], 0), 0.0);
        assert_eq!(move_ratio(&bars(&[0.0, 0.0]), 1), 0.0);
    }
}
