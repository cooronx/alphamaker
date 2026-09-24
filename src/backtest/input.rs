use polars::prelude::*;

/// 日频单因子回测输入；组装或修改后调用 validate 检查数据契约。
#[derive(Debug, Clone)]
pub struct FactorBacktestInput {
    /// signal_date: Date, symbol_id: String, market: String, value: Float64。
    /// 仅 value 可空。
    /// 唯一键：(signal_date, symbol_id, market)。
    pub factor_values: DataFrame,
    /// signal_date: Date, symbol_id: String, market: String, horizon: UInt32,
    /// entry_date: Date, exit_date: Date, return: Float64；仅 return 可空。
    /// 唯一键：(signal_date, symbol_id, market, horizon)；horizon > 0。
    /// 要求 signal_date < entry_date < exit_date，收益区间为 entry_date 到 exit_date。
    pub forward_returns: DataFrame,
    /// signal_date: Date, symbol_id: String, market: String，均不可空。
    /// 唯一键：(signal_date, symbol_id, market)，每行表示一个历史入池样本。
    pub universe: DataFrame,
    /// 分层数量，范围为 2..=u32::MAX；组号从 1 开始，因子值从低到高排列。
    pub quantiles: usize,
}

impl FactorBacktestInput {
    /// 默认十组；未来收益由调用方提供，回测选取 1、5、10 个交易日三个期限。
    pub fn new(factor_values: DataFrame, forward_returns: DataFrame, universe: DataFrame) -> Self {
        Self {
            factor_values,
            forward_returns,
            universe,
            quantiles: 10,
        }
    }
}
