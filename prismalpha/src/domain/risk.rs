use chrono::NaiveDate;

use super::security::SecurityId;

/// 指定日期的证券风险状态。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StockRisk {
    pub security: SecurityId,
    pub date: NaiveDate,
    pub is_st: bool,
    pub is_star_st: bool,
    pub is_delisting: bool,
    /// 是否新股（上市不满 60 天）。
    pub is_new: bool,
    pub is_suspended: bool,
}
