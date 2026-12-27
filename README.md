# FX連続足通知アプリ

松井証券FXの32ペアから、4H足で陽線または陰線が3本以上続き、値幅も十分にあるペアを探し、平日の10:09ごろと20:09ごろ（日本時間）にSlackへ通知する。売買の判断や発注はしない。

## 設定

`wrangler.toml`の`[vars]`を変えて再デプロイする。

| 名前 | 内容 |
|---|---|
| `TIMEFRAME_HOURS` | 足の種類。1、4、24のいずれか |
| `MIN_STREAK` | 通知する最小の連続本数。2〜29 |
| `MIN_MOVE` | 連続した足の合計の値幅の下限。そのペアの普段の足（取得した約40本の実体の平均）の何本分か。0〜10で、0なら条件なし |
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

## データの確認

どちらも`.dev.vars`のAPIキーを使い、市場が開いている平日に実行する。

- `scripts/check-gaps.sh`: 1H足の欠けを調べる（冬時間専用）
- `scripts/measure-lag.sh USD/JPY`: 確定した足が反映されるまでの時間を測る
