use anyhow::{Context, Result};
use chrono::NaiveDate;

use crate::domain::{DailyQuote, InstrumentType, Market, SecurityId, TradingLimits};

/// CQuote 日线的 wire DTO；只在本适配器内使用。
#[derive(Debug, Clone, clickhouse::Row, serde::Deserialize)]
pub(super) struct CquoteDailyBarRow {
    pub symbol_id: String,
    pub market: String,
    pub instrument_type: u8,
    #[serde(with = "clickhouse::serde::chrono::date")]
    pub date: NaiveDate,
    pub open: f64,
    pub high: f64,
    pub low: f64,
    pub close: f64,
    pub volume: f64,
    pub amount: f64,
    pub limit_up: Option<f64>,
    pub limit_down: Option<f64>,
}

impl TryFrom<CquoteDailyBarRow> for DailyQuote {
    type Error = anyhow::Error;

    fn try_from(row: CquoteDailyBarRow) -> Result<Self> {
        let market = Market::from_code(&row.market)
            .with_context(|| format!("unknown CQuote market suffix: {}", row.market))?;
        let instrument_type = InstrumentType::try_from(row.instrument_type)
            .with_context(|| format!("unknown CQuote instrument type: {}", row.instrument_type))?;
        // CQuote 用双零表示无涨跌幅限制。保留单侧零值和其他已给出的限价。
        let (up, down) = match (row.limit_up, row.limit_down) {
            (Some(0.0), Some(0.0)) => (None, None),
            (up, down) => (up.and_then(finite), down.and_then(finite)),
        };
        Ok(Self {
            security: SecurityId::new(row.symbol_id, market, instrument_type),
            date: row.date,
            open: positive(row.open),
            high: positive(row.high),
            low: positive(row.low),
            close: positive(row.close),
            volume: finite(row.volume),
            amount: finite(row.amount),
            vwap: None,
            outside_universe: false,
            limits: TradingLimits {
                unknown_price_limit: false,
                up,
                down,
                suspended: None,
            },
        })
    }
}

fn finite(value: f64) -> Option<f64> {
    value.is_finite().then_some(value)
}

fn positive(value: f64) -> Option<f64> {
    (value.is_finite() && value > 0.0).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_paired_zero_limits_mean_unrestricted() {
        let row = CquoteDailyBarRow {
            symbol_id: "301551".into(),
            market: "XSHE".into(),
            instrument_type: InstrumentType::Stock as u8,
            date: NaiveDate::from_ymd_opt(2024, 9, 30).unwrap(),
            open: 59.0,
            high: 181.0,
            low: 59.0,
            close: 181.0,
            volume: 100.0,
            amount: 10000.0,
            limit_up: Some(0.0),
            limit_down: Some(0.0),
        };
        let quote = DailyQuote::try_from(row.clone()).unwrap();
        assert_eq!(quote.limits, TradingLimits::default());
        for (up, down) in [(59.0, 48.0), (59.0, 0.0), (0.0, 48.0)] {
            let quote = DailyQuote::try_from(CquoteDailyBarRow {
                limit_up: Some(up),
                limit_down: Some(down),
                ..row.clone()
            })
            .unwrap();
            assert_eq!((quote.limits.up, quote.limits.down), (Some(up), Some(down)));
        }
    }
}
