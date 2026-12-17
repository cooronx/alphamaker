use polars::prelude::*;

/// 因子研究结果的数据容器；多日分层收益可能重叠，不可直接连乘为净值。
#[derive(Debug, Clone)]
pub struct FactorBacktestOutput {
    /// 每个 horizon: UInt32 一行：rank_ic_mean、rank_ic_std、rank_icir、regression_t_mean、
    /// rank_ic_positive_ratio、rank_ic_same_direction_ratio、monotonicity 均为可空 Float64。
    /// 标准差使用 ddof=1；rank_icir 不年化；正向占比为 Rank IC 严格大于零的有效日期占比。
    /// regression_t_mean 为每日带截距一元 OLS 的斜率 t 值的有符号均值。
    /// rank_ic_count、regression_t_count 为 UInt64，表示各自有效的日期数。
    pub summary: DataFrame,
    /// 每个 (signal_date: Date, horizon: UInt32) 一行：
    /// rank_ic: Float64, regression_t: Float64, sample_count: UInt64；不输出 Pearson IC。
    /// 样本不足或常数截面时相关系数为空；n <= 2 或完全拟合时回归 t 也为空。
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
