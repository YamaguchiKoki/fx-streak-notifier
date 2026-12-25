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
