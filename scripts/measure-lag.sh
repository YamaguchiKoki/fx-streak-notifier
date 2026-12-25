#!/bin/bash
# 正時の直前に起動し、直前の1時間の足がいつ現れ、いつまで変わるかを6分間記録する。
# 使い方: scripts/measure-lag.sh USD/JPY   （プロジェクト直下の.dev.varsからAPIキーを読む。約24クレジット使う）
set -euo pipefail
cd "$(dirname "$0")/.."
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
