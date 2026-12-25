#!/bin/bash
# 1H足の欠けを調べる。取引時間の判定は冬時間専用（日曜22:00〜金曜22:00 UTC）。
# 使い方: scripts/check-gaps.sh   （プロジェクト直下の.dev.varsからAPIキーを読む。4クレジット使う）
set -euo pipefail
cd "$(dirname "$0")/.."
key=$(sed -n 's/^TWELVE_DATA_API_KEY=//p' .dev.vars | tr -d '"')
mkdir -p .wrangler
for symbol in USD/JPY HUF/JPY TRY/JPY NOK/SEK; do
  file=".wrangler/gaps-${symbol/\//}.json"
  curl -s --max-time 20 -G https://api.twelvedata.com/time_series \
    -H @<(printf 'Authorization: apikey %s\n' "$key") \
    --data-urlencode "symbol=$symbol" -d interval=1h -d timezone=UTC -d outputsize=300 > "$file"
  jq -c --arg symbol "$symbol" -f scripts/gaps.jq "$file"
done
