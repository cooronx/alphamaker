use anyhow::{Context, Result, bail};
use chrono::NaiveDate;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Deserialize)]
#[serde(try_from = "String")]
pub enum Market {
    Shanghai,
    Shenzhen,
    Beijing,
}

impl Market {
    /// cquote 合约代码的市场后缀；INDX 不对应交易所。
    pub fn from_suffix(suffix: &str) -> Option<Self> {
        match suffix {
            "XSHG" => Some(Self::Shanghai),
            "XSHE" => Some(Self::Shenzhen),
            "BJ" => Some(Self::Beijing),
            _ => None,
        }
    }

    /// 聚源市场代码转换；未支持的代码返回 None。
    pub fn from_juyuan(code: i32) -> Option<Self> {
        match code {
            83 => Some(Self::Shanghai),
            90 => Some(Self::Shenzhen),
            18 => Some(Self::Beijing),
            _ => None,
        }
    }

    pub fn to_juyuan(self) -> i32 {
        match self {
            Self::Shanghai => 83,
            Self::Shenzhen => 90,
            Self::Beijing => 18,
        }
    }
}

impl TryFrom<String> for Market {
    type Error = anyhow::Error;

    fn try_from(suffix: String) -> Result<Self> {
        Self::from_suffix(&suffix).with_context(|| format!("unknown market suffix: {suffix}"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockRisk {
    pub symbol_id: String,
    pub market: Market,
    pub date: NaiveDate,
    // 是否ST
    pub is_st: bool,
    // 是否*ST
    pub is_star_st: bool,
    // 是否新股(上市不满60天)
    pub is_new: bool,
    // 是否停牌
    pub is_suspended: bool,
}

/// ST / *ST 历史状态事件，包含撤销事件；不是当前证券简称推导的历史状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockStEvent {
    pub symbol_id: String,
    pub market: Market,
    pub date: NaiveDate,
    pub published_date: NaiveDate,
    pub is_st: bool,
    pub is_star_st: bool,
}

/// 指定日期的申万行业归属；分类版本固定为聚源 Standard=38。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockIndustry {
    pub symbol_id: String,
    pub market: Market,
    pub date: NaiveDate,
    pub standard: i32,
    pub first_industry_code: Option<String>,
    pub second_industry_code: Option<String>,
    pub third_industry_code: Option<String>,
}

/// 复权因子变更记录；普通股票取 QT_StockAdjustFactor.AdjustingFactor，
/// 科创板取 LC_STIBAdjustingFactor.RatioAdjustingFactor，均为累计乘法因子。
#[derive(Debug, Clone, PartialEq)]
pub struct AdjustingFactor {
    pub symbol_id: String,
    pub market: Market,
    /// 除权除息日（ExDiviDate），不是每日行情日期。
    pub date: NaiveDate,
    pub factor: f64,
}

/// 历史每日总市值；源数据 Decimal 转为 f64，用于因子计算。
#[derive(Debug, Clone, PartialEq)]
pub struct StockMarketCap {
    pub symbol_id: String,
    pub market: Market,
    pub date: NaiveDate,
    /// 聚源 TotalMV，总市值，单位：元，不做复权。
    pub total_market_cap: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(try_from = "u8")]
#[repr(u8)]
pub enum InstrumentType {
    Stock = 1,
    Index = 2,
}

impl TryFrom<u8> for InstrumentType {
    type Error = anyhow::Error;

    fn try_from(value: u8) -> Result<Self> {
        match value {
            1 => Ok(Self::Stock),
            2 => Ok(Self::Index),
            _ => bail!("unknown instrument type: {value}"),
        }
    }
}

/// 原始未复权日线；Decimal 字段转为 f64 用于因子计算，保留源数据单位。
#[derive(Debug, Clone, PartialEq, clickhouse::Row, serde::Deserialize)]
pub struct DailyBar {
    /// 不含市场后缀，例如 601899；与 market、instrument_type 共同标识证券。
    pub symbol_id: String,
    pub market: Market,
    pub instrument_type: InstrumentType,
    #[serde(with = "clickhouse::serde::chrono::date")]
    pub date: NaiveDate,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub prev_close: f64,
    pub volume: f64,
    pub turnover: f64,
    /// 以下三个字段仅股票表提供，指数为 None。
    pub limit_up: Option<f64>,
    pub limit_down: Option<f64>,
    pub trade_count: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn market_suffixes() {
        for (suffix, market) in [
            ("XSHG", Market::Shanghai),
            ("XSHE", Market::Shenzhen),
            ("BJ", Market::Beijing),
        ] {
            assert_eq!(Market::from_suffix(suffix), Some(market));
            assert_eq!(Market::try_from(suffix.to_owned()).unwrap(), market);
        }
        for suffix in ["INDX", "", "UNKNOWN"] {
            assert_eq!(Market::from_suffix(suffix), None);
            assert!(Market::try_from(suffix.to_owned()).is_err());
        }
    }

    #[test]
    fn juyuan_market_codes() {
        for (code, market) in [
            (83, Market::Shanghai),
            (90, Market::Shenzhen),
            (18, Market::Beijing),
        ] {
            assert_eq!(Market::from_juyuan(code), Some(market));
            assert_eq!(market.to_juyuan(), code);
        }
        assert_eq!(Market::from_juyuan(0), None);
        assert_eq!(Market::from_juyuan(-1), None);
    }
}
