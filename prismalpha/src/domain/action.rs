use chrono::NaiveDate;

use super::security::SecurityId;

/// 除权除息事件；`cumulative_factor` 为累计乘法复权因子，事件当天及以后生效。
#[derive(Debug, Clone, PartialEq)]
pub struct AdjustmentEvent {
    pub security: SecurityId,
    pub ex_date: NaiveDate,
    pub cumulative_factor: f64,
}

/// ST / *ST 和退市整理期历史状态事件，包含撤销事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StEvent {
    pub security: SecurityId,
    pub effective_date: NaiveDate,
    pub published_date: NaiveDate,
    pub is_st: bool,
    pub is_star_st: bool,
    pub is_delisting: bool,
}
