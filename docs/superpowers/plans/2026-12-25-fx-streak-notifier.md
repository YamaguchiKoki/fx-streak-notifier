# FX連続足通知アプリ Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 松井証券FXの32ペアから4H足で3本以上の連続陽線・陰線を探し、平日10:05と20:05（日本時間）に起動してSlackへ通知する。

**Architecture:** Cloudflare WorkersのCronで動くRust製の単一クレート。足の集約、連続の判定、通知文の作成は純粋関数とし、通信を担う部分と分ける。失敗は`Result`で表し、1ペアの失敗で全体を止めない。

**Tech Stack:** Rust 2024 edition、workers-rs 0.9、chrono / chrono-tz、serde、thiserror、futures-util、Wrangler 4、Twelve Data API、Slack Incoming Webhook

設計書: `docs/superpowers/specs/2026-12-25-fx-streak-notifier-design.md`

---

## 実施時の変更（2026-12-25）

- 利用者の了承により、CPU時間が無料枠を超えたら有料プランに切り替える。そのため検証用Worker（Task 1のStep 2〜5、Task 9のStep 4）は作らず、CPU時間は本番で測る。
- Task 1のデータ検証は`scripts/`のスクリプトと、ローカルでの実行（Task 8のStep 3）で行う。
- 保存した応答を使うテスト（Task 5）は、APIキーの用意後に追加する。それまでのテストは40件。

## 前提

- 作業フォルダは`/Users/kokiyamaguchi/projects/git/personal/fx-streak-notifier`。コマンドはすべてここで実行する。
- **利用者が用意するもの:** Twelve Dataの無料APIキー、SlackのIncoming Webhook URL、Cloudflareアカウント。
- キーとURLは利用者自身が登録する。チャット、コミット、ログに出さない。
- デプロイとWorkerの削除は外部に影響するため、実行前に利用者の了承を得る。
- コードはmacOS上で`cargo test`とClippyを通してある。WebAssemblyへのビルドと実APIへの接続は未検証で、Task 1とTask 8で確かめる。

## ファイル構成

| ファイル | 責務 |
|---|---|
| `src/candle.rs` | 足の区切り、確定足の選別、4H足への集約、ペアの合成 |
| `src/streak.rs` | 連続本数の判定 |
| `src/pair.rs` | 32ペアの記号と日本語名 |
| `src/config.rs` | 設定の解析と検証 |
| `src/twelve_data.rs` | 価格の取得、応答の解析、件数制限、再取得 |
| `src/report.rs` | 全ペアの判定と結果の集計 |
| `src/slack.rs` | 通知文の作成と送信 |
| `src/lib.rs` | Cronの入口 |
| `wrangler.toml` | デプロイ設定、Cron、変数 |
| `spike/` | 使い捨ての検証用Worker（Task 9で削除） |

設計書の4モジュールに、`pair`・`config`・`report`を加えた。`lib.rs`から純粋な処理を切り離し、単体でテストするため。

### Task 1: 無料枠と実データの検証

本実装の前提を確かめる。市場が開いている平日に行う。2026-12-25は祝日の薄商いで翌日から週末のため、12-28（月）以降に実施する。1日のクレジットは800で、検証用Workerは1回32を使う。1日の実行は12回までにする。

**Step 6の判定を満たさなければ、Task 2へ進まず利用者に相談する。**

**Files:**
- Create: `spike/Cargo.toml`, `spike/wrangler.toml`, `spike/src/lib.rs`, `spike/measure-lag.sh`, `spike/check-gaps.sh`, `spike/gaps.jq`
- Create: `tests/fixtures/usdjpy.json`
- Create: `docs/superpowers/specs/2026-12-25-spike-results.md`

- [ ] **Step 1: ブランチとツールを用意する**

````bash
git switch -c feat/notifier
rustup target add wasm32-unknown-unknown
cargo install "worker-build@^0.9" --locked
pnpm dlx wrangler@4.177.0 --version
````

Expected: 最後に`4.177.0`と表示される。

- [ ] **Step 2: 検証用Workerを作る**

`spike/Cargo.toml`:

````toml
[package]
name = "fx-streak-spike"
version = "0.1.0"
edition = "2024"
publish = false

[lib]
crate-type = ["cdylib"]

[workspace]

[dependencies]
futures-util = { version = "0.3", default-features = false, features = ["std", "async-await"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
worker = "0.9.0"

[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
strip = true
````

`spike/wrangler.toml`:

````toml
name = "fx-streak-spike"
main = "build/index.js"
compatibility_date = "2026-12-01"
workers_dev = false
preview_urls = false

[build]
command = "worker-build --release"

[triggers]
crons = ["*/10 * * * *"]

[observability]
enabled = true

[vars]
OUTPUT_SIZE = "128"
SYMBOLS = "USD/JPY,EUR/JPY,AUD/JPY,CAD/JPY,CHF/JPY,GBP/JPY,NZD/JPY,ZAR/JPY,TRY/JPY,MXN/JPY,HUF/JPY,PLN/JPY,NOK/JPY,SEK/JPY,USD/CNH,EUR/USD,AUD/USD,GBP/USD,NZD/USD,EUR/AUD,GBP/AUD,USD/CHF,EUR/CHF,GBP/CHF,USD/CAD,AUD/CAD,NZD/CAD,EUR/GBP,EUR/NZD,AUD/NZD,GBP/NZD,NOK/SEK"
````

`spike/src/lib.rs`:

````rust
//! 使い捨ての検証用Worker。無料枠で完走できるかと、各銘柄の取得状況を調べる。
use std::time::Duration;

use futures_util::{StreamExt, stream};
use serde::Deserialize;
use worker::{
    Delay, Env, Fetch, Headers, Method, Request, RequestInit, Result, ScheduleContext,
    ScheduledEvent, console_log, event,
};

#[derive(Deserialize)]
struct Body {
    code: Option<u16>,
    message: Option<String>,
    #[serde(default)]
    values: Vec<Row>,
}

#[derive(Deserialize)]
struct Row {
    datetime: String,
    open: String,
    close: String,
}

#[event(scheduled)]
async fn scheduled(event: ScheduledEvent, env: Env, _ctx: ScheduleContext) {
    console_log!("spike start: {}", event.schedule());
    match run(&env).await {
        Ok(summary) => console_log!("spike done: {summary}"),
        Err(error) => console_log!("spike failed: {error}"),
    }
}

async fn run(env: &Env) -> Result<String> {
    let key = env.secret("TWELVE_DATA_API_KEY")?.to_string();
    let webhook = env.secret("SLACK_WEBHOOK_URL")?.to_string();
    let size = env.var("OUTPUT_SIZE")?.to_string();
    let symbols = env.var("SYMBOLS")?.to_string();
    let symbols: Vec<&str> = symbols.split(',').collect();

    let mut ok = 0;
    for (index, batch) in symbols.chunks(8).enumerate() {
        if index > 0 {
            Delay::from(Duration::from_secs(61)).await;
        }
        let requests: Vec<_> = batch.iter().map(|s| check(s, &size, &key)).collect();
        let lines: Vec<(bool, String)> = stream::iter(requests).buffer_unordered(6).collect().await;
        ok += lines.iter().filter(|(success, _)| *success).count();
        let text: Vec<_> = lines.into_iter().map(|(_, line)| line).collect();
        console_log!("{}", text.join("\n"));
    }

    let summary = format!("{ok}/{} symbols, outputsize={size}", symbols.len());
    let status = post(&webhook, &format!("fx-streak-spike: {summary}")).await?;
    Ok(format!("{summary}, slack={status}"))
}

async fn check(symbol: &str, size: &str, key: &str) -> (bool, String) {
    match fetch(symbol, size, key).await {
        Ok((status, text)) => match serde_json::from_str::<Body>(&text) {
            Ok(body) => {
                let prices = body
                    .values
                    .iter()
                    .filter(|r| r.open.parse::<f64>().is_ok() && r.close.parse::<f64>().is_ok())
                    .count();
                let latest = body.values.first().map_or("-", |r| r.datetime.as_str());
                let line = format!(
                    "{symbol} http={status} code={:?} rows={prices} latest={latest} {}",
                    body.code,
                    body.message.unwrap_or_default()
                );
                (prices > 0, line)
            }
            Err(error) => (
                false,
                format!("{symbol} http={status} parse error: {error}"),
            ),
        },
        Err(error) => (false, format!("{symbol} network error: {error}")),
    }
}

async fn fetch(symbol: &str, size: &str, key: &str) -> Result<(u16, String)> {
    let symbol = symbol.replace('/', "%2F");
    let url = format!(
        "https://api.twelvedata.com/time_series?symbol={symbol}&interval=1h&timezone=UTC&outputsize={size}"
    );
    let headers = Headers::new();
    headers.set("Authorization", &format!("apikey {key}"))?;
    let mut init = RequestInit::new();
    init.with_method(Method::Get).with_headers(headers);
    let mut response = Fetch::Request(Request::new_with_init(&url, &init)?)
        .send()
        .await?;
    Ok((response.status_code(), response.text().await?))
}

async fn post(webhook: &str, text: &str) -> Result<u16> {
    let headers = Headers::new();
    headers.set("Content-Type", "application/json")?;
    let mut init = RequestInit::new();
    init.with_method(Method::Post)
        .with_headers(headers)
        .with_body(Some(serde_json::json!({ "text": text }).to_string().into()));
    let response = Fetch::Request(Request::new_with_init(webhook, &init)?)
        .send()
        .await?;
    Ok(response.status_code())
}
````

`spike/measure-lag.sh`:

````bash
#!/bin/bash
# 正時の直前に起動し、直前の1時間の足がいつ現れ、いつまで変わるかを6分間記録する。
# 使い方: ./measure-lag.sh USD/JPY   （同じフォルダーの.dev.varsからAPIキーを読む。約24クレジット使う）
set -euo pipefail
cd "$(dirname "$0")"
key=$(sed -n 's/^TWELVE_DATA_API_KEY=//p' .dev.vars | tr -d '"')
symbol=${1:-USD/JPY}
now=$(/bin/date +%s)
hour=$(((now + 3599) / 3600 * 3600))
[ $((hour - now)) -le 120 ] || { echo "正時の2分前以降に起動してください"; exit 1; }
sleep $((hour - now))
expected=$(/bin/date -u -r $((hour - 3600)) '+%Y-%m-%d %H:%M:%S')
previous="[]"
changed="なし"
while elapsed=$(($(/bin/date +%s) - hour)) && [ "$elapsed" -lt 360 ]; do
  row=$(curl -s --max-time 10 -G https://api.twelvedata.com/time_series \
    -H @<(printf 'Authorization: apikey %s\n' "$key") \
    --data-urlencode "symbol=$symbol" -d interval=1h -d timezone=UTC -d outputsize=3 |
    jq -c --arg t "$expected" '[.values[]? | select(.datetime == $t) | .open, .close]') || row="取得失敗"
  echo "+${elapsed}s $expected $row"
  if [ "$row" != "取得失敗" ] && [ "$row" != "$previous" ]; then
    changed="+${elapsed}s"
    previous=$row
  fi
  sleep 15
done
echo "最後に変わった時点: $changed  値: $previous"
````

`spike/check-gaps.sh`:

````bash
#!/bin/bash
# 1H足の欠けを調べる。取引時間の判定は冬時間専用（日曜22:00〜金曜22:00 UTC）。
# 使い方: ./check-gaps.sh   （同じフォルダーの.dev.varsからAPIキーを読む。4クレジット使う）
set -euo pipefail
cd "$(dirname "$0")"
key=$(sed -n 's/^TWELVE_DATA_API_KEY=//p' .dev.vars | tr -d '"')
mkdir -p .wrangler
for symbol in USD/JPY HUF/JPY TRY/JPY NOK/SEK; do
  file=".wrangler/gaps-${symbol/\//}.json"
  curl -s --max-time 20 -G https://api.twelvedata.com/time_series \
    -H @<(printf 'Authorization: apikey %s\n' "$key") \
    --data-urlencode "symbol=$symbol" -d interval=1h -d timezone=UTC -d outputsize=300 > "$file"
  jq -c --arg symbol "$symbol" -f gaps.jq "$file"
done
````

`spike/gaps.jq`:

````jq
def open_hour:
  gmtime as $t | $t[6] as $day | $t[3] as $hour
  | if $day == 6 then false
    elif $day == 0 then $hour >= 22
    elif $day == 5 then $hour < 22
    else true end;
[.values[].datetime | strptime("%Y-%m-%d %H:%M:%S") | mktime] as $have
| ($have | map({key: tostring, value: true}) | from_entries) as $set
| {
    symbol: $symbol,
    rows: ($have | length),
    latest: ($have | max | todate),
    closed_market_rows: ([$have[] | select(open_hour | not)] | length),
    missing: [range($have | min; $have | max; 3600) | select(open_hour and ($set[tostring] | not)) | todate]
  }
````

- [ ] **Step 3: ビルドを確認する**

````bash
chmod +x spike/*.sh
(cd spike && worker-build --release && ls build)
````

Expected: エラーなく終わり、`index.js`がある。

- [ ] **Step 4: 利用者がログインとシークレットの登録をする**

利用者に、プロンプトの先頭に`!`を付けるか、別のターミナルで次を実行してもらう。`spike/.dev.vars`は`.gitignore`の対象で、コミットされない。

````bash
cd /Users/kokiyamaguchi/projects/git/personal/fx-streak-notifier/spike
pnpm dlx wrangler@4.177.0 login
# エディターで spike/.dev.vars を作り、次の2行を書く
#   TWELVE_DATA_API_KEY=...
#   SLACK_WEBHOOK_URL=...
pnpm dlx wrangler@4.177.0 deploy --secrets-file .dev.vars
````

`--secrets-file`が使えない場合は、`deploy`の後に`wrangler secret put TWELVE_DATA_API_KEY`と`wrangler secret put SLACK_WEBHOOK_URL`を実行する。

- [ ] **Step 5: 実行結果を集める**

````bash
mkdir -p spike/.wrangler
(cd spike && pnpm dlx wrangler@4.177.0 tail fx-streak-spike --format json) > spike/.wrangler/tail.json
````

バックグラウンドで実行する。Cronは10分ごとに動くが、デプロイ直後は反映に時間がかかることがある。3回分の`spike done`が記録されたら止め、次で確認する。

````bash
jq '{outcome, cpuTime, wallTime, logs: [.logs[].message[]]}' spike/.wrangler/tail.json
````

`cpuTime`がなければ、CloudflareダッシュボードのWorkers → fx-streak-spike → Metricsで確認する。

次に`spike/wrangler.toml`の`OUTPUT_SIZE`を`"40"`に変え、利用者の了承を得て再デプロイし、同じように3回分を記録する。検証が済んだら、クレジットを使い続けないように`crons = []`にして再デプロイする。

- [ ] **Step 6: 足の欠けを調べ、結果を判定する**

````bash
spike/check-gaps.sh
````

銘柄ごとに、欠けている取引時間が`missing`に並ぶ。先頭の`latest`は形成中の足の場合があるので、合否には使わない。


| 確認項目 | 合格 | 不合格のとき |
|---|---|---|
| 完走 | 3回とも`outcome`が`ok`で、Slackに届く | 原因を調べ、利用者に相談 |
| CPU時間（128本） | 3回とも5ミリ秒以下。本番では時刻の変換と判定が加わるため余裕をみる | 40本の結果を添え、取得本数の削減か有料プランかを相談 |
| 32銘柄 | すべて`rows`が1以上 | 取れない銘柄を挙げて相談 |
| 金曜の最終足 | 4銘柄とも、祝日でない金曜（12-18など）の21:00 UTCが`missing`にない。冬の月曜朝の判定に必要 | 確定足の規則を見直し、設計書を直す |
| 足の最後の1時間 | 4銘柄とも、1・5・9・13・17・21時（UTC）が`missing`にない。祝日は除く | 同上 |
| 休場中の足 | `closed_market_rows`が0 | 取得本数を増やす必要があるか計算する |

ログに`code=Some(429)`があれば、そのときの`http`の値も記録する。

- [ ] **Step 7: 足が反映されるまでの時間を測る**

Step 5でCronを止めた後、市場が開いている時間帯に、正時の2分前から直前までの間に起動する。

````bash
spike/measure-lag.sh USD/JPY
````

6分間、15秒おきに値を記録する。Expected: `最後に変わった時点`が240秒以内で、値が空でない。別の正時に`HUF/JPY`でも測る。240秒を超えたら、Cronの起動時刻を遅らせる案を利用者に示す。

- [ ] **Step 8: テスト用の応答を保存する**

````bash
mkdir -p tests/fixtures
key=$(sed -n 's/^TWELVE_DATA_API_KEY=//p' spike/.dev.vars | tr -d '"')
curl -s -G https://api.twelvedata.com/time_series \
  -H @<(printf 'Authorization: apikey %s\n' "$key") \
  --data-urlencode symbol=USD/JPY -d interval=1h -d timezone=UTC -d outputsize=128 \
  > tests/fixtures/usdjpy.json
jq '{status, rows: (.values | length), first: .values[0]}' tests/fixtures/usdjpy.json
grep -cF "$key" tests/fixtures/usdjpy.json
````

Expected: `status`が`ok`、`rows`が`128`。最後の`grep`は`0`（キーが含まれていない）。

- [ ] **Step 9: 結果を記録してコミットする**

`docs/superpowers/specs/2026-12-25-spike-results.md`に、Step 6の表の各項目とStep 7の秒数について、実測値と合否を書く。

````bash
git add spike/Cargo.toml spike/Cargo.lock spike/wrangler.toml spike/src spike/measure-lag.sh spike/check-gaps.sh spike/gaps.jq tests/fixtures docs
git commit -m "chore: verify free-tier limits and market data

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
````

### Task 2: 足の集約

ニューヨーク時間17:00を起点に足を区切り、確定足だけを返す。夏時間の朝は、起動の5分前に確定した足を使う点が要。

**Files:**
- Create: `Cargo.toml`, `src/lib.rs`, `src/candle.rs`

- [ ] **Step 1: クレートを作る**

`Cargo.toml`:

````toml
[package]
name = "fx-streak-notifier"
version = "0.1.0"
edition = "2024"
publish = false

[lib]
crate-type = ["cdylib", "rlib"]

[dependencies]
chrono = { version = "0.4", default-features = false, features = ["std"] }
chrono-tz = { version = "0.10", default-features = false }
futures-util = { version = "0.3", default-features = false, features = ["std", "async-await"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
thiserror = "2"
worker = "0.9.0"

[dev-dependencies]
futures-executor = "0.3"

[workspace]
exclude = ["spike"]

[lints.clippy]
all = { level = "deny", priority = -1 }

[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
strip = true
````

- [ ] **Step 2: 失敗するテストを書く**

`src/lib.rs`の内容を次にする。

````rust
pub mod candle;
````

`src/candle.rs`を、まずテストだけで作る。

````rust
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
````

- [ ] **Step 3: 失敗を確認する**

Run: `cargo test candle::`
Expected: 未定義の型や関数によるコンパイルエラー

- [ ] **Step 4: 実装する**

`src/candle.rs`のテストの前に次を加える。

````rust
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
````

- [ ] **Step 5: 成功を確認する**

Run: `cargo test candle:: && cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: 12件のテストが成功し、警告なし

- [ ] **Step 6: コミットする**

````bash
git add Cargo.toml Cargo.lock src
git commit -m "feat: aggregate hourly candles into confirmed bars

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
````

### Task 3: 連続の判定

最新の足からさかのぼって同じ向きの本数を数える。始値と終値が同じ足で止める。

**Files:**
- Create: `src/streak.rs`
- Modify: `src/lib.rs`

- [ ] **Step 1: 失敗するテストを書く**

`src/lib.rs`の内容を次にする。

````rust
pub mod candle;
pub mod streak;
````

`src/streak.rs`を、まずテストだけで作る。

````rust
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
}
````

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test streak::`
Expected: 未定義の型や関数によるコンパイルエラー

- [ ] **Step 3: 実装する**

`src/streak.rs`のテストの前に次を加える。

````rust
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
````

- [ ] **Step 4: 成功を確認する**

Run: `cargo test streak:: && cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: 6件のテストが成功し、警告なし

- [ ] **Step 5: コミットする**

````bash
git add src
git commit -m "feat: detect candle streaks

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
````

### Task 4: 対象ペアと設定

設定の誤りは価格を取得する前に見つける。デプロイ設定が32ペアを網羅していることもテストする。

**Files:**
- Create: `src/pair.rs`, `src/config.rs`, `wrangler.toml`
- Modify: `src/lib.rs`

- [ ] **Step 1: ペア一覧とデプロイ設定を作る**

`src/pair.rs`:

````rust
/// 松井証券FXの取扱ペア。`symbol`はTwelve Dataの表記。
#[derive(Debug, PartialEq, Eq)]
pub struct Pair {
    pub symbol: &'static str,
    pub name: &'static str,
}

const fn pair(symbol: &'static str, name: &'static str) -> Pair {
    Pair { symbol, name }
}

/// 出典: https://www.matsui.co.jp/fx/rule/ （2026-12-25確認）
pub static PAIRS: [Pair; 32] = [
    pair("USD/JPY", "米ドル/円"),
    pair("EUR/JPY", "ユーロ/円"),
    pair("AUD/JPY", "豪ドル/円"),
    pair("CAD/JPY", "カナダ/円"),
    pair("CHF/JPY", "スイス/円"),
    pair("GBP/JPY", "ポンド/円"),
    pair("NZD/JPY", "NZドル/円"),
    pair("ZAR/JPY", "ランド/円"),
    pair("TRY/JPY", "トルコリラ/円"),
    pair("MXN/JPY", "メキシコペソ/円"),
    pair("HUF/JPY", "ハンガリー/円"),
    pair("PLN/JPY", "ポーランド/円"),
    pair("NOK/JPY", "ノルウェー/円"),
    pair("SEK/JPY", "スウェーデン/円"),
    pair("CNH/JPY", "人民元/円"),
    pair("EUR/USD", "ユーロ/米ドル"),
    pair("AUD/USD", "豪ドル/米ドル"),
    pair("GBP/USD", "ポンド/米ドル"),
    pair("NZD/USD", "NZドル/米ドル"),
    pair("EUR/AUD", "ユーロ/豪ドル"),
    pair("GBP/AUD", "ポンド/豪ドル"),
    pair("USD/CHF", "米ドル/スイス"),
    pair("EUR/CHF", "ユーロ/スイス"),
    pair("GBP/CHF", "ポンド/スイス"),
    pair("USD/CAD", "米ドル/カナダ"),
    pair("AUD/CAD", "豪ドル/カナダ"),
    pair("NZD/CAD", "NZドル/カナダ"),
    pair("EUR/GBP", "ユーロ/ポンド"),
    pair("EUR/NZD", "ユーロ/NZドル"),
    pair("AUD/NZD", "豪ドル/NZドル"),
    pair("GBP/NZD", "ポンド/NZドル"),
    pair("NOK/SEK", "ノルウェー/スウェーデン"),
];

pub fn find(symbol: &str) -> Option<&'static Pair> {
    PAIRS.iter().find(|pair| pair.symbol == symbol)
}
````

`wrangler.toml`:

````toml
name = "fx-streak-notifier"
main = "build/index.js"
compatibility_date = "2026-12-01"
workers_dev = false
preview_urls = false

[build]
command = "worker-build --release"

[triggers]
# 日本時間の平日 10:05 と 20:05
crons = ["5 1,11 * * MON-FRI"]

[observability]
enabled = true

[vars]
TIMEFRAME_HOURS = "4"
MIN_STREAK = "3"
PAIRS = "USD/JPY,EUR/JPY,AUD/JPY,CAD/JPY,CHF/JPY,GBP/JPY,NZD/JPY,ZAR/JPY,TRY/JPY,MXN/JPY,HUF/JPY,PLN/JPY,NOK/JPY,SEK/JPY,CNH/JPY,EUR/USD,AUD/USD,GBP/USD,NZD/USD,EUR/AUD,GBP/AUD,USD/CHF,EUR/CHF,GBP/CHF,USD/CAD,AUD/CAD,NZD/CAD,EUR/GBP,EUR/NZD,AUD/NZD,GBP/NZD,NOK/SEK"
````

- [ ] **Step 2: 失敗するテストを書く**

`src/lib.rs`の内容を次にする。

````rust
pub mod candle;
pub mod config;
pub mod pair;
pub mod streak;
````

`src/config.rs`を、まずテストだけで作る。

````rust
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
        assert_eq!(config.output_size(), 128);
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
````

- [ ] **Step 3: 失敗を確認する**

Run: `cargo test config::`
Expected: 未定義の型や関数によるコンパイルエラー

- [ ] **Step 4: 実装する**

`src/config.rs`のテストの前に次を加える。

````rust
use crate::candle::Timeframe;
use crate::pair::{self, Pair};

/// 1ペアあたり、判定する足の約30本分を確保するための係数。
const BARS_TO_FETCH: u32 = 32;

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

    pub fn output_size(&self) -> u32 {
        self.timeframe.hours() * BARS_TO_FETCH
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
````

- [ ] **Step 5: 成功を確認する**

Run: `cargo test config:: && cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: 3件のテストが成功し、警告なし

- [ ] **Step 6: コミットする**

````bash
git add src wrangler.toml
git commit -m "feat: add pair list and validated settings

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
````

### Task 5: 価格の取得

1分8件の制限を守って取得する。`fetch_all`は取得と待機の処理を引数で受け取るので、通信も実際の待機もなしでテストできる。

**Files:**
- Create: `src/twelve_data.rs`
- Modify: `src/lib.rs`
- Test: `tests/fixtures/usdjpy.json`（Task 1で作成）

- [ ] **Step 1: 失敗するテストを書く**

`src/lib.rs`の内容を次にする。

````rust
pub mod candle;
pub mod config;
pub mod pair;
pub mod streak;
pub mod twelve_data;
````

`src/twelve_data.rs`を、まずテストだけで作る。

````rust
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
````

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test twelve_data::`
Expected: 未定義の型や関数によるコンパイルエラー

- [ ] **Step 3: 実装する**

`src/twelve_data.rs`のテストの前に次を加える。

````rust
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
````

- [ ] **Step 4: 成功を確認する**

Run: `cargo test twelve_data:: && cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: 9件のテストが成功し、警告なし

- [ ] **Step 5: コミットする**

````bash
git add src
git commit -m "feat: fetch candles within the rate limit

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
````

### Task 6: 全ペアの判定

取得結果をペアごとに判定し、該当と失敗に分ける。人民元/円はここで合成する。

**Files:**
- Create: `src/report.rs`
- Modify: `src/lib.rs`

- [ ] **Step 1: 失敗するテストを書く**

`src/lib.rs`の内容を次にする。

````rust
pub mod candle;
pub mod config;
pub mod pair;
pub mod report;
pub mod streak;
pub mod twelve_data;
````

`src/report.rs`を、まずテストだけで作る。

````rust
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
        Config::parse("4", "3", pairs).unwrap()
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
````

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test report::`
Expected: 未定義の型や関数によるコンパイルエラー

- [ ] **Step 3: 実装する**

`src/report.rs`のテストの前に次を加える。

````rust
use std::cmp::Reverse;
use std::collections::HashMap;

use chrono::{DateTime, Utc};

use crate::candle::{Candle, StaleData, Timeframe, aggregate, divide};
use crate::config::Config;
use crate::pair::Pair;
use crate::streak::{Streak, detect};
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
        evaluated: 0,
        hits: Vec::new(),
        failures: Vec::new(),
    };
    for &pair in &config.pairs {
        match evaluate_pair(pair, fetched, config.timeframe, now) {
            Ok(streak) => {
                report.evaluated += 1;
                if let Some(streak) = streak.filter(|s| s.count >= config.min_streak) {
                    report.hits.push((pair, streak));
                }
            }
            Err(error) => report.failures.push((pair, error)),
        }
    }
    report.hits.sort_by_key(|(_, streak)| Reverse(streak.count));
    report
}

fn evaluate_pair(
    pair: &Pair,
    fetched: &HashMap<&str, FetchResult>,
    timeframe: Timeframe,
    now: DateTime<Utc>,
) -> Result<Option<Streak>, PairError> {
    let bars = match synthetic_legs(pair.symbol) {
        Some((numerator, denominator)) => {
            let hourly = divide(hourly(fetched, numerator)?, hourly(fetched, denominator)?);
            aggregate(&hourly, timeframe, now)?
        }
        None => aggregate(hourly(fetched, pair.symbol)?, timeframe, now)?,
    };
    Ok(detect(&bars))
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
````

- [ ] **Step 4: 成功を確認する**

Run: `cargo test report:: && cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: 5件のテストが成功し、警告なし

- [ ] **Step 5: コミットする**

````bash
git add src
git commit -m "feat: evaluate all pairs into a report

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
````

### Task 7: Slack通知

「該当なし」「休場または未更新」「全件失敗」を別の文面にし、異常を見落とさないようにする。

**Files:**
- Create: `src/slack.rs`
- Modify: `src/lib.rs`

- [ ] **Step 1: 失敗するテストを書く**

`src/lib.rs`の内容を次にする。

````rust
pub mod candle;
pub mod config;
pub mod pair;
pub mod report;
pub mod slack;
pub mod streak;
pub mod twelve_data;
````

`src/slack.rs`を、まずテストだけで作る。

````rust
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
            "📊 4H足 3本以上連続（12/25 10:05時点）\n\n\
             🔵 陽線\n\
             ・<https://www.tradingview.com/chart/?symbol=FX_IDC:USDJPY&interval=240|米ドル/円>  4本\n\n\
             🔴 陰線\n\
             ・<https://www.tradingview.com/chart/?symbol=FX_IDC:USDCHF&interval=240|米ドル/スイス>  30本以上\n\
             ・<https://www.tradingview.com/chart/?symbol=FX_IDC:AUDNZD&interval=240|豪ドル/NZドル>  3本\n\n\
             取得失敗：なし"
        );
    }

    #[test]
    fn formats_no_hits() {
        assert_eq!(
            format_report(&report()),
            "📊 4H足 3本以上連続（12/25 10:05時点）\n\n該当なし\n\n取得失敗：なし"
        );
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
````

- [ ] **Step 2: 失敗を確認する**

Run: `cargo test slack::`
Expected: 未定義の型や関数によるコンパイルエラー

- [ ] **Step 3: 実装する**

`src/slack.rs`のテストの前に次を加える。

````rust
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
        "<https://www.tradingview.com/chart/?symbol=FX_IDC:{symbol}&interval={interval}|{}>",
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
    let mut sections = vec![format!(
        "📊 {} {}本以上連続（{}時点）",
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
````

- [ ] **Step 4: 成功を確認する**

Run: `cargo test slack:: && cargo fmt --check && cargo clippy --all-targets -- -D warnings`
Expected: 6件のテストが成功し、警告なし

- [ ] **Step 5: コミットする**

````bash
git add src
git commit -m "feat: format and send Slack notifications

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
````

### Task 8: Cronの入口とローカルでの結合確認

**Files:**
- Modify: `src/lib.rs`

- [ ] **Step 1: 入口を実装する**

`src/lib.rs`の全体を次にする。

````rust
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
````

- [ ] **Step 2: 全テストとWebAssemblyのビルドを確認する**

````bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --target wasm32-unknown-unknown -- -D warnings
cargo test
worker-build --release
````

Expected: テスト41件が成功し、警告なし。`build/index.js`ができる。

- [ ] **Step 3: ローカルでCronを手動起動する**

利用者に`.dev.vars`を作ってもらう（`cp spike/.dev.vars .dev.vars`でよい）。Slackに実際の通知が届くことを先に伝える。

````bash
pnpm dlx wrangler@4.177.0 dev --port 8787
````

バックグラウンドで起動し、別のコマンドで次を実行する。応答まで約3分かかる。

````bash
curl --max-time 400 "http://localhost:8787/cdn-cgi/handler/scheduled?cron=5+1,11+*+*+MON-FRI"
````

Expected: Slackに通知が1通届き、失敗したペアがない。終わったら、起動した`wrangler dev`だけを止める。

- [ ] **Step 4: 設定エラーの通知を確認する**

````bash
pnpm dlx wrangler@4.177.0 dev --port 8787 --var MIN_STREAK:1
````

Step 3と同じ`curl`を実行する。

Expected: 待ち時間なしで「設定エラーのため判定できません」と届く。確認後に止める。

- [ ] **Step 5: TradingViewと照合する**

Step 3の通知から3ペア以上を選び、利用者にリンクを開いてもらう。4H足の区切りと連続本数が一致するか確かめる。ノルウェー/スウェーデン、ハンガリー/円、人民元/円のリンクが開くかも確認する。

一致しないペアは、4H足ごとの始値と終値を比べて理由を調べる。区切りが違えば`candle.rs`を直す。提供元の価格差だけなら、その旨をREADMEに書く。

- [ ] **Step 6: コミットする**

````bash
git add src
git commit -m "feat: run the notifier on a schedule

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
````

### Task 9: 本番への反映と後片付け

**Files:**
- Create: `README.md`
- Delete: `spike/`

- [ ] **Step 1: READMEを書く**

````markdown
# FX連続足通知アプリ

松井証券FXの32ペアから、4H足で陽線または陰線が3本以上続いているペアを探し、平日の10:09ごろと20:09ごろ（日本時間）にSlackへ通知する。売買の判断や発注はしない。

## 設定

`wrangler.toml`の`[vars]`を変えて再デプロイする。

| 名前 | 内容 |
|---|---|
| `TIMEFRAME_HOURS` | 足の種類。1、4、24のいずれか |
| `MIN_STREAK` | 通知する最小の連続本数。2〜29 |
| `PAIRS` | 対象ペア。`src/pair.rs`にあるものから選ぶ |

シークレットは`TWELVE_DATA_API_KEY`と`SLACK_WEBHOOK_URL`。`wrangler secret put <名前>`で登録し、ローカルでは`.dev.vars`に書く。

## 開発

```bash
cargo test
cargo fmt --check
cargo clippy --all-targets -- -D warnings
pnpm dlx wrangler@4.177.0 deploy
```

## 通知の見方

- 確定した足だけで判定する。足の区切りはニューヨーク時間17:00が起点で、TradingViewに合わせている。
- 「休場またはデータ未更新」が平日に続く場合は、Twelve Dataの状況を確認する。
- 通知がまったく来ない場合は、Cloudflareのログを確認する。
- Twelve Dataの無料枠は個人・内部利用に限られる。
````

- [ ] **Step 2: 利用者の了承を得てデプロイする**

````bash
pnpm dlx wrangler@4.177.0 deploy
pnpm dlx wrangler@4.177.0 secret put TWELVE_DATA_API_KEY
pnpm dlx wrangler@4.177.0 secret put SLACK_WEBHOOK_URL
````

`secret put`は利用者が実行する。

Expected: デプロイ結果に`5 1,11 * * MON-FRI`が表示され、公開URLは表示されない。

- [ ] **Step 3: 本番の通知を確認する**

次の平日の朝と夜に、通知が1通ずつ届くことを確認する。ダッシュボードで、結果が成功であることと、CPU時間が10ミリ秒未満であることも見る。

- [ ] **Step 4: 検証用Workerを片付ける**

`fx-streak-spike`を削除してよいか利用者に確認してから実行する。

````bash
pnpm dlx wrangler@4.177.0 delete --name fx-streak-spike
git rm -r spike
rm -r spike
````

`spike/`にはGit対象外の`.dev.vars`とビルド結果が残っている。`rm`の前に`ls -A spike`で中身を確かめ、ほかのファイルがあれば利用者に確認する。`Cargo.toml`から`exclude = ["spike"]`の行も消す。

- [ ] **Step 5: 最終確認とコミット**

Run: `cargo test && cargo clippy --all-targets -- -D warnings`
Expected: 41件が成功し、警告なし

````bash
git add -A
git commit -m "docs: add usage guide and remove the spike

Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>"
````

- [ ] **Step 6: 夏時間の確認を予定に入れる**

米国の夏時間は2027-03-14に始まる。2027-03-16（火）の朝の通知が10時確定の足を使っていることを、利用者がTradingViewで確認する。
