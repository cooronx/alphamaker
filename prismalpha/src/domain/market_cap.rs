use chrono::NaiveDate;

use super::security::SecurityId;

/// 历史每日总市值，单位：元，不复权。
#[derive(Debug, Clone, PartialEq)]
pub struct MarketCap {
    pub security: SecurityId,
    pub date: NaiveDate,
    pub total: f64,
}
