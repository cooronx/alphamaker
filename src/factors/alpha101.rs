//! Alpha101 因子；仅依赖计算算子，不访问数据源或回测模块。
//!
//! # 输入数据
//!
//! 下表是 Alpha101 公式使用的原始字段，列名对应 `crate::data::schema::PanelColumn`。
//! 当前已实现的因子只声明各自实际读取的列；`high`、`low`、`amount`、`vwap`、
//! `market_cap` 和行业列已纳入 schema 目录，待面板构建器接入后供后续因子使用。
//!
//! | 列 | 类型 | 含义 |
//! | --- | --- | --- |
//! | `date` | `Date` | 交易日 |
//! | `symbol_id` | `String` | 证券代码 |
//! | `market` | `String` | 市场 |
//! | `instrument_type` | `UInt32` | 证券类型 |
//! | `open` | `Float64` | 开盘价 |
//! | `high` | `Float64` | 最高价 |
//! | `low` | `Float64` | 最低价 |
//! | `close` | `Float64` | 收盘价 |
//! | `volume` | `Float64` | 成交量（非成交额） |
//! | `amount` | `Float64` | 成交额；`adv{d}` 由它的 d 日滚动均值派生 |
//! | `vwap` | `Float64` | 成交量加权平均价 |
//! | `returns` | `Float64` | 复权收盘价的日简单收益率 |
//! | `market_cap` | `Float64` | 总市值（公式中的 `cap`） |
//! | `industry_l1/l2/l3` | `String` | 行业分类（公式中的 `IndClass`） |
//!
//! 价格类字段（`open`、`high`、`low`、`close`、`vwap`）当前为未复权行情；
//! `returns` 由复权收盘价派生。面板同时保留 `adjusted_open`/`adjusted_close`
//! 供标签与执行使用。因子若需要价格水平的复权序列，应显式使用 adjusted 列，
//! 不能把未复权价格和复权收益混用。`volume`、`amount`、`market_cap` 不复权。
//! `vwap` 缺失时保持空值，不在因子层静默用 `(high + low + close) / 3` 代替。

use polars::prelude::*;

use crate::operators as op;

/// Alpha101 — Alpha#1。
///
/// 公式：rank(Ts_ArgMax(SignedPower(returns < 0 ? stddev(returns, 20) : close, 2), 5)) - 0.5
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、returns。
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
