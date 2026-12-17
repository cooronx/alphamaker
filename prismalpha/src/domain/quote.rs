use chrono::NaiveDate;

use super::security::SecurityId;

/// 单日行情。数值均为源数据单位：价格/成交额为元，成交量为股。
///
/// `None` 表示源未提供或该字段无效；不能用 0 或 NaN 代替缺失。
#[derive(Debug, Clone, PartialEq)]
pub struct DailyQuote {
    pub security: SecurityId,
    pub date: NaiveDate,
    pub open: Option<f64>,
    pub high: Option<f64>,
    pub low: Option<f64>,
    pub close: Option<f64>,
    pub volume: Option<f64>,
    pub amount: Option<f64>,
    /// 成交量加权平均价；源不提供时为 None。
    pub vwap: Option<f64>,
    /// 当日代码不在信号股票池，仍保留换码前持仓的执行和估值行情。
    pub outside_universe: bool,
    pub limits: TradingLimits,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct TradingLimits {
    /// 数据源明确标记限价状态未知时禁止成交。
    pub unknown_price_limit: bool,
    pub up: Option<f64>,
    pub down: Option<f64>,
    /// None 表示源未提供，不能与“未停牌”混用。
    pub suspended: Option<bool>,
}
