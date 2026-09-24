use polars::prelude::*;

/// 因子研究结果的数据容器；多日分层收益可能重叠，不可直接连乘为净值。
#[derive(Debug, Clone)]
pub struct FactorBacktestOutput {
    /// 每个 horizon: UInt32 一行：ic_mean、rank_ic_mean、ic_std、icir、
    /// ic_t_stat、ic_same_direction_ratio、monotonicity 均为可空 Float64；
    /// ic_count、rank_ic_count 为 UInt64，表示各自有效的日期数。
    pub summary: DataFrame,
    /// 每个 (signal_date: Date, horizon: UInt32) 一行：
    /// ic: Float64, rank_ic: Float64, sample_count: UInt64。
    /// 样本不足或截面为常数时相关系数为 null。
    pub ic: DataFrame,
    /// 每个 (signal_date: Date, horizon: UInt32, quantile: UInt32) 一行：
    /// mean_return: Float64（可空）, sample_count: UInt64。
    /// 在有有效因子值的入池样本中分组，然后统计组内可用收益的等权均值。
    pub quantile_returns: DataFrame,
    /// 每个 (horizon: UInt32, quantile: UInt32) 一行：
    /// mean_return: Float64（可空）, period_count: UInt64。
    /// 为每日组内等权收益的跨日等权均值，空组保留但不参与均值。
    pub quantile_summary: DataFrame,
    /// 每个 (signal_date: Date, horizon: UInt32) 一行：
    /// universe_count: UInt64, factor_count: UInt64, paired_count: UInt64。
    /// 分别为股票池数量、有效因子数量、同时具有有效因子和收益的数量。
    pub coverage: DataFrame,
}
