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
            limits: TradingLimits {
                unknown_price_limit: false,
                up: row.limit_up.and_then(finite),
                down: row.limit_down.and_then(finite),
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
