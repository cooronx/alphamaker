use chrono::NaiveDate;

use super::security::SecurityId;

/// 行业分类标准；数据源的分类编码在适配器内映射到这里。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndustryScheme {
    Shenwan,
}

/// 指定时点的行业归属。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndustryMembership {
    pub security: SecurityId,
    /// 该归属开始生效的日期；已考虑公告可得性。
    pub as_of: NaiveDate,
    /// 该归属不再有效的日期（不含当天）；None 表示直到被新记录替代。
    pub valid_to: Option<NaiveDate>,
    pub scheme: IndustryScheme,
    pub level1: Option<String>,
    pub level2: Option<String>,
    pub level3: Option<String>,
}
