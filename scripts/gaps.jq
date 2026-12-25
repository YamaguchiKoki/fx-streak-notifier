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
