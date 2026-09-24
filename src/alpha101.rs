//! Alpha101 因子；仅依赖计算算子，不访问数据源或回测模块。

use polars::prelude::*;

use crate::operators as op;

/// Alpha101 — Alpha#1。
///
/// 公式：rank(Ts_ArgMax(SignedPower(returns < 0 ? stddev(returns, 20) : close, 2), 5)) - 0.5
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、returns。
/// returns 为当日收盘到收盘的简单收益率（小数），由上游按一致的复权口径准备。
/// 每个证券每个交易日必须唯一，标识及日期不可空；缺失交易日由上游补空行。
/// 函数按证券和日期排序，输出四个标识列及 Float64 的 alpha001 列。
/// 时序按 (symbol_id, market, instrument_type) 分组，截面按 date 分组。
/// 使用现有算子口径：标准差 ddof=1，最大值并列取最早位置，截面并列取平均秩/N。
/// returns 缺失或非有限时不选择价格分支；所选分支或五日窗口不完整时结果为空。
pub fn alpha001(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let security = [col("symbol_id"), col("market"), col("instrument_type")];
    let returns = col("returns");
    let selected = when(returns.clone().is_finite())
        .then(
            when(returns.clone().lt(lit(0.0)))
                .then(op::stddev(returns, 20.0)?.over(security.clone())?)
                .otherwise(col("close")),
        )
        .otherwise(lit(NULL));

    Ok(data
        .select([
            col("date"),
            col("symbol_id"),
            col("market"),
            col("instrument_type"),
            col("close").cast(DataType::Float64),
            col("returns").cast(DataType::Float64),
        ])
        .sort(
            ["symbol_id", "market", "instrument_type", "date"],
            Default::default(),
        )
        .with_column(op::signed_power(selected, lit(2.0)).alias("_alpha001_power"))
        .with_column(
            op::ts_argmax(col("_alpha001_power"), 5.0)?
                .over(security)?
                .alias("_alpha001_argmax"),
        )
        .select([
            col("date"),
            col("symbol_id"),
            col("market"),
            col("instrument_type"),
            (op::rank(col("_alpha001_argmax")).over([col("date")])? - lit(0.5)).alias("alpha001"),
        ]))
}

/// Alpha101 — Alpha#3。
///
/// 公式：-correlation(rank(open), rank(volume), 10)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、volume。
/// open 为开盘价，volume 为成交量（非成交额），数据口径由上游统一。
/// 每个证券每个交易日必须唯一，标识及日期不可空；缺失交易日由上游补空行。
/// 先按 date 分别计算 open、volume 的截面平均秩/N，再按证券计算十日 Pearson 相关并取负。
/// 窗口包含当天；不足十个完整样本、窗口含缺失值或任一排名序列为常数时返回 null。
/// NaN、无穷大按空值处理。输出按证券和日期排序的四个标识列及 Float64 的 alpha003。
pub fn alpha003(data: LazyFrame) -> PolarsResult<LazyFrame> {
    Ok(data
        .select([
            col("date"),
            col("symbol_id"),
            col("market"),
            col("instrument_type"),
            col("open"),
            col("volume"),
        ])
        .sort(
            ["symbol_id", "market", "instrument_type", "date"],
            Default::default(),
        )
        .with_columns([
            op::rank(col("open"))
                .over([col("date")])?
                .alias("_alpha003_open_rank"),
            op::rank(col("volume"))
                .over([col("date")])?
                .alias("_alpha003_volume_rank"),
        ])
        .select([
            col("date"),
            col("symbol_id"),
            col("market"),
            col("instrument_type"),
            (-op::correlation(
                col("_alpha003_open_rank"),
                col("_alpha003_volume_rank"),
                10.0,
            )?
            .over([col("symbol_id"), col("market"), col("instrument_type")])?)
            .alias("alpha003"),
        ]))
}
