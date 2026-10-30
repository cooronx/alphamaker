use crate::domain::Market;

/// 聚源 SecuMarket 编码；只在聚源适配器内使用。
pub(crate) fn from_juyuan(code: i32) -> Option<Market> {
    match code {
        83 => Some(Market::Shanghai),
        90 => Some(Market::Shenzhen),
        18 => Some(Market::Beijing),
        _ => None,
    }
}

pub(crate) fn to_juyuan(market: Market) -> i32 {
    match market {
        Market::Shanghai => 83,
        Market::Shenzhen => 90,
        Market::Beijing => 18,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn juyuan_market_codes_round_trip() {
        for (code, market) in [
            (83, Market::Shanghai),
            (90, Market::Shenzhen),
            (18, Market::Beijing),
        ] {
            assert_eq!(from_juyuan(code), Some(market));
            assert_eq!(to_juyuan(market), code);
        }
        assert_eq!(from_juyuan(0), None);
        assert_eq!(from_juyuan(-1), None);
    }
}
