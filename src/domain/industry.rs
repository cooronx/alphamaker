use chrono::NaiveDate;

use super::security::SecurityId;

/// 行业分类标准；数据源的分类编码在适配器内映射到这里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndustryScheme {
    Shenwan,
}

/// 指定时点的行业归属；`as_of` 是归属状态对应的日期。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndustryMembership {
    pub security: SecurityId,
    pub as_of: NaiveDate,
    pub scheme: IndustryScheme,
    pub level1: Option<String>,
    pub level2: Option<String>,
    pub level3: Option<String>,
}
