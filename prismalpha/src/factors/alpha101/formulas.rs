//! Alpha101 因子；仅依赖计算算子，不访问数据源或回测模块。
//!
//! # 输入数据
//!
//! 下表是 Alpha101 公式使用的原始字段，列名对应 `crate::data::schema::PanelColumn`。
//! 当前已实现的因子只声明各自实际读取的列；`high`、`low`、`amount`、`vwap`、
//! `market_cap` 和行业列已纳入标准面板。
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
//! | `amount` | `Float64` | 成交额；可派生成交额口径的 adv |
//! | `vwap` | `Float64` | 成交量加权平均价 |
//! | `returns` | `Float64` | 复权收盘价的日简单收益率 |
//! | `market_cap` | `Float64` | 总市值（公式中的 `cap`） |
//! | `industry_l1/l2/l3` | `String` | 行业分类（公式中的 `IndClass`） |
//!
//! Alpha101 的 `adv{d}` 按常见实现使用成交量均值，保持与 `volume` 同量纲；
//! 需要成交额口径时使用 `amount`。
//!
//! 价格类字段（`open`、`high`、`low`、`close`、`vwap`）当前为未复权行情；
//! `returns` 由复权收盘价派生。面板同时保留 `adjusted_open`/`adjusted_close`
//! 供标签与执行使用。因子若需要价格水平的复权序列，应显式使用 adjusted 列，
//! 不能把未复权价格和复权收益混用。`volume`、`amount`、`market_cap` 不复权。
//! `vwap` 缺失时保持空值，不在因子层静默用 `(high + low + close) / 3` 代替。

use polars::prelude::*;

use crate::operators as op;

fn identity() -> Vec<Expr> {
    vec![
        col("date"),
        col("symbol_id"),
        col("market"),
        col("instrument_type"),
    ]
}

fn security() -> [Expr; 3] {
    [col("symbol_id"), col("market"), col("instrument_type")]
}

/// 选出因子需要的列并清理非有限数值；行业标签保留原样。
/// 调用方必须提供按证券、日期排序的标准面板，批次入口只排序一次。
fn prepare(data: LazyFrame, columns: &[&str]) -> LazyFrame {
    let mut selection = identity();
    selection.extend(columns.iter().map(|column| {
        let value = col(*column);
        if column.starts_with("industry_") {
            value
        } else {
            when(value.clone().is_finite())
                .then(value)
                .otherwise(lit(NULL))
                .alias(*column)
        }
    }));
    data.select(selection)
}

/// 只保留标识列和因子列，保持所有因子输出结构一致。
fn finish(data: LazyFrame, expression: Expr, name: &'static str) -> LazyFrame {
    let mut selection = identity();
    selection.push(expression.alias(format!("alpha101.{name}")));
    data.select(selection)
}

/// Alpha101 — Alpha#1。
///
/// 公式：rank(Ts_ArgMax(SignedPower(returns < 0 ? stddev(returns, 20) : close, 2), 5)) - 0.5
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、returns。
/// returns 为当日收盘到收盘的简单收益率（小数），由上游按一致的复权口径准备。
/// 每个证券每个交易日必须唯一，标识及日期不可空；缺失交易日由上游补空行。
/// 输出四个标识列及 Float64 的 alpha001 列。
/// 时序按 (symbol_id, market, instrument_type) 分组，截面按 date 分组。
/// 使用现有算子口径：标准差 ddof=1，最大值并列取最早位置，截面并列取平均秩/N。
/// returns 缺失或非有限时不选择价格分支；所选分支或五日窗口不完整时结果为空。
pub(super) fn alpha001(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "returns"]);
    let returns = col("returns");
    let selected = when(returns.clone().is_finite())
        .then(
            when(returns.clone().lt(lit(0.0)))
                .then(op::stddev(returns, 20.0)?.over(security())?)
                .otherwise(col("close")),
        )
        .otherwise(lit(NULL));
    let data = data
        .with_column(op::signed_power(selected, lit(2.0)).alias("_alpha001_power"))
        .with_column(
            op::ts_argmax(col("_alpha001_power"), 5.0)?
                .over(security())?
                .alias("_alpha001_argmax"),
        );
    let expression = op::rank(col("_alpha001_argmax")).over([col("date")])? - lit(0.5);
    Ok(finish(data, expression, "alpha001"))
}

/// Alpha101 — Alpha#2。
///
/// 公式：-correlation(rank(delta(log(volume), 2)), rank((close - open) / open), 6)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、close、volume。
/// log 使用自然对数；先按证券计算两日成交量对数变化，再按日期做截面排名。
/// 两个排名序列按证券计算六日 Pearson 相关并取负。
/// 窗口包含当天；不足六个完整样本或任一序列为常数时结果为空。
pub(super) fn alpha002(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["volume", "close", "open"]).with_column(
        op::delta(col("volume").log(lit(std::f64::consts::E)), 2.0)?
            .over(security())?
            .alias("_alpha002_volume_delta"),
    );
    let data = data.with_columns([
        op::rank(col("_alpha002_volume_delta"))
            .over([col("date")])?
            .alias("_alpha002_volume_rank"),
        op::rank((col("close") - col("open")) / col("open"))
            .over([col("date")])?
            .alias("_alpha002_price_rank"),
    ]);
    let expression = -op::correlation(
        col("_alpha002_volume_rank"),
        col("_alpha002_price_rank"),
        6.0,
    )?
    .over(security())?;
    Ok(finish(data, expression, "alpha002"))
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
pub(super) fn alpha003(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "volume"]).with_columns([
        op::rank(col("open"))
            .over([col("date")])?
            .alias("_alpha003_open_rank"),
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha003_volume_rank"),
    ]);
    let expression = -op::correlation(
        col("_alpha003_open_rank"),
        col("_alpha003_volume_rank"),
        10.0,
    )?
    .over(security())?;
    Ok(finish(data, expression, "alpha003"))
}

/// Alpha101 — Alpha#4。
///
/// 公式：-Ts_Rank(rank(low), 9)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、low。
/// 先按 date 对最低价做截面平均秩/N，再按证券计算九日时序排名并取负。
/// 窗口包含当天；不足九个完整样本时结果为空。
pub(super) fn alpha004(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["low"]).with_column(
        op::rank(col("low"))
            .over([col("date")])?
            .alias("_alpha004_low_rank"),
    );
    let expression = -op::ts_rank(col("_alpha004_low_rank"), 9.0)?.over(security())?;
    Ok(finish(data, expression, "alpha004"))
}

/// Alpha101 — Alpha#5。
///
/// 公式：rank(open - sum(vwap, 10) / 10) * (-abs(rank(close - vwap)))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、close、vwap。
/// sum 为证券内十日滚动和；两个 rank 均按 date 做截面平均秩/N。
/// 第二项取截面秩的绝对值再取负；窗口不完整或 vwap 缺失时结果为空。
pub(super) fn alpha005(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "open", "close"]).with_column(
        op::sum(col("vwap"), 10.0)?
            .over(security())?
            .alias("_alpha005_vwap_sum"),
    );
    let data = data.with_columns([
        op::rank(col("open") - col("_alpha005_vwap_sum") / lit(10.0))
            .over([col("date")])?
            .alias("_alpha005_open_rank"),
        op::rank(col("close") - col("vwap"))
            .over([col("date")])?
            .alias("_alpha005_close_rank"),
    ]);
    let expression = col("_alpha005_open_rank") * (lit(-1.0) * col("_alpha005_close_rank").abs());
    Ok(finish(data, expression, "alpha005"))
}

/// Alpha101 — Alpha#6。
///
/// 公式：-correlation(open, volume, 10)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、volume。
/// 直接按证券计算开盘价与成交量的十日 Pearson 相关并取负。
pub(super) fn alpha006(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "volume"]);
    let expression = -op::correlation(col("open"), col("volume"), 10.0)?.over(security())?;
    Ok(finish(data, expression, "alpha006"))
}

/// Alpha101 — Alpha#7。
///
/// 公式：adv20 < volume
///     ? -ts_rank(abs(delta(close, 7)), 60) * sign(delta(close, 7))
///     : -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、volume、close。
/// adv20 按常见 Alpha101 实现使用成交量 20 日滚动均值，保持与 volume 同量纲；
/// 比较和时序计算均按证券分组。窗口缺失时条件为空，不进入缩量分支。
/// 60 日时序排名需要约 3 个月预热
pub(super) fn alpha007(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["volume", "close"]).with_columns([
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha007_adv20"),
        op::delta(col("close"), 7.0)?
            .over(security())?
            .alias("_alpha007_delta"),
    ]);
    let data = data.with_column(
        op::ts_rank(col("_alpha007_delta").abs(), 60.0)?
            .over(security())?
            .alias("_alpha007_rank"),
    );
    let expression = when(
        col("_alpha007_adv20")
            .is_not_null()
            .and(col("volume").is_not_null())
            .and(col("_alpha007_rank").is_not_null())
            .and(col("_alpha007_delta").is_not_null()),
    )
    .then(
        when(col("_alpha007_adv20").lt(col("volume")))
            .then(lit(-1.0) * col("_alpha007_rank") * col("_alpha007_delta").sign())
            .otherwise(lit(-1.0)),
    )
    .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha007"))
}

/// Alpha101 — Alpha#8。
///
/// 公式：-rank((sum(open, 5) * sum(returns, 5))
///           - delay((sum(open, 5) * sum(returns, 5)), 10))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、returns。
/// 两个五日滚动和均按证券计算，乘积再滞后十日；最终按 date 做截面排名并取负。
pub(super) fn alpha008(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "returns"]).with_columns([
        op::sum(col("open"), 5.0)?
            .over(security())?
            .alias("_alpha008_open_sum"),
        op::sum(col("returns"), 5.0)?
            .over(security())?
            .alias("_alpha008_returns_sum"),
    ]);
    let data = data
        .with_column(
            (col("_alpha008_open_sum") * col("_alpha008_returns_sum")).alias("_alpha008_product"),
        )
        .with_column(
            op::delay(col("_alpha008_product"), 10.0)?
                .over(security())?
                .alias("_alpha008_delay"),
        );
    let expression =
        -op::rank(col("_alpha008_product") - col("_alpha008_delay")).over([col("date")])?;
    Ok(finish(data, expression, "alpha008"))
}

/// Alpha101 — Alpha#9。
///
/// 公式：0 < ts_min(delta(close, 1), 5)
///     ? delta(close, 1)
///     : ts_max(delta(close, 1), 5) < 0
///         ? delta(close, 1)
///         : -delta(close, 1)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close。
/// 单边上涨或单边下跌时沿用当日涨跌，否则取反向信号。
pub(super) fn alpha009(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close"]).with_column(
        op::delta(col("close"), 1.0)?
            .over(security())?
            .alias("_alpha009_delta"),
    );
    let data = data.with_columns([
        op::ts_min(col("_alpha009_delta"), 5.0)?
            .over(security())?
            .alias("_alpha009_min"),
        op::ts_max(col("_alpha009_delta"), 5.0)?
            .over(security())?
            .alias("_alpha009_max"),
    ]);
    let expression = when(
        col("_alpha009_delta")
            .is_not_null()
            .and(col("_alpha009_min").is_not_null())
            .and(col("_alpha009_max").is_not_null()),
    )
    .then(
        when(col("_alpha009_min").gt(lit(0.0)))
            .then(col("_alpha009_delta"))
            .otherwise(
                when(col("_alpha009_max").lt(lit(0.0)))
                    .then(col("_alpha009_delta"))
                    .otherwise(-col("_alpha009_delta")),
            ),
    )
    .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha009"))
}

/// Alpha101 — Alpha#10。
///
/// 公式：rank(0 < ts_min(delta(close, 1), 4)
///     ? delta(close, 1)
///     : ts_max(delta(close, 1), 4) < 0
///         ? delta(close, 1)
///         : -delta(close, 1))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close。
/// 与 Alpha#9 的条件相同，窗口改为四日，结果再按 date 做截面排名。
pub(super) fn alpha010(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close"]).with_column(
        op::delta(col("close"), 1.0)?
            .over(security())?
            .alias("_alpha010_delta"),
    );
    let data = data.with_columns([
        op::ts_min(col("_alpha010_delta"), 4.0)?
            .over(security())?
            .alias("_alpha010_min"),
        op::ts_max(col("_alpha010_delta"), 4.0)?
            .over(security())?
            .alias("_alpha010_max"),
    ]);
    let signal = when(
        col("_alpha010_delta")
            .is_not_null()
            .and(col("_alpha010_min").is_not_null())
            .and(col("_alpha010_max").is_not_null()),
    )
    .then(
        when(col("_alpha010_min").gt(lit(0.0)))
            .then(col("_alpha010_delta"))
            .otherwise(
                when(col("_alpha010_max").lt(lit(0.0)))
                    .then(col("_alpha010_delta"))
                    .otherwise(-col("_alpha010_delta")),
            ),
    )
    .otherwise(lit(NULL));
    let expression = op::rank(signal).over([col("date")])?;
    Ok(finish(data, expression, "alpha010"))
}

/// Alpha101 — Alpha#11。
///
/// 公式：(rank(ts_max(vwap - close, 3)) + rank(ts_min(vwap - close, 3)))
///       * rank(delta(volume, 3))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、close、volume。
/// 两个极值窗口和成交量变化均按证券计算，三个截面排名按 date 分组。
pub(super) fn alpha011(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "close", "volume"])
        .with_column((col("vwap") - col("close")).alias("_alpha011_spread"));
    let data = data.with_columns([
        op::ts_max(col("_alpha011_spread"), 3.0)?
            .over(security())?
            .alias("_alpha011_max"),
        op::ts_min(col("_alpha011_spread"), 3.0)?
            .over(security())?
            .alias("_alpha011_min"),
        op::delta(col("volume"), 3.0)?
            .over(security())?
            .alias("_alpha011_volume_delta"),
    ]);
    let data = data.with_columns([
        op::rank(col("_alpha011_max"))
            .over([col("date")])?
            .alias("_alpha011_max_rank"),
        op::rank(col("_alpha011_min"))
            .over([col("date")])?
            .alias("_alpha011_min_rank"),
        op::rank(col("_alpha011_volume_delta"))
            .over([col("date")])?
            .alias("_alpha011_volume_rank"),
    ]);
    let expression =
        (col("_alpha011_max_rank") + col("_alpha011_min_rank")) * col("_alpha011_volume_rank");
    Ok(finish(data, expression, "alpha011"))
}

/// Alpha101 — Alpha#12。
///
/// 公式：sign(delta(volume, 1)) * (-delta(close, 1))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、volume、close。
/// 成交量方向与价格变化方向相反时为正信号。
pub(super) fn alpha012(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["volume", "close"]);
    let expression = op::delta(col("volume"), 1.0)?.over(security())?.sign()
        * (lit(-1.0) * op::delta(col("close"), 1.0)?.over(security())?);
    Ok(finish(data, expression, "alpha012"))
}

/// Alpha101 — Alpha#13。
///
/// 公式：-rank(covariance(rank(close), rank(volume), 5))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume。
/// 先按 date 对收盘价和成交量做截面排名，再按证券计算五日协方差并取负。
pub(super) fn alpha013(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume"]).with_columns([
        op::rank(col("close"))
            .over([col("date")])?
            .alias("_alpha013_close_rank"),
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha013_volume_rank"),
    ]);
    let data = data.with_column(
        op::covariance(
            col("_alpha013_close_rank"),
            col("_alpha013_volume_rank"),
            5.0,
        )?
        .over(security())?
        .alias("_alpha013_covariance"),
    );
    let expression = -op::rank(col("_alpha013_covariance")).over([col("date")])?;
    Ok(finish(data, expression, "alpha013"))
}

/// Alpha101 — Alpha#14。
///
/// 公式：-rank(delta(returns, 3)) * correlation(open, volume, 10)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、returns、open、volume。
/// 收益变化按证券计算并做截面排名，量价相关按证券计算。
pub(super) fn alpha014(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["returns", "open", "volume"]).with_columns([
        op::delta(col("returns"), 3.0)?
            .over(security())?
            .alias("_alpha014_delta"),
        op::correlation(col("open"), col("volume"), 10.0)?
            .over(security())?
            .alias("_alpha014_correlation"),
    ]);
    let data = data.with_column(
        op::rank(col("_alpha014_delta"))
            .over([col("date")])?
            .alias("_alpha014_rank"),
    );
    let expression = -col("_alpha014_rank") * col("_alpha014_correlation");
    Ok(finish(data, expression, "alpha014"))
}

/// Alpha101 — Alpha#15。
///
/// 公式：-sum(rank(correlation(rank(high), rank(volume), 3)), 3)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、volume。
/// 两个原始序列先按 date 排名，再按证券计算三日相关；
/// 相关系数按 date 排名后，按证券做三日滚动和并取负。
pub(super) fn alpha015(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "volume"]).with_columns([
        op::rank(col("high"))
            .over([col("date")])?
            .alias("_alpha015_high_rank"),
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha015_volume_rank"),
    ]);
    let data = data.with_column(
        op::correlation(
            col("_alpha015_high_rank"),
            col("_alpha015_volume_rank"),
            3.0,
        )?
        .over(security())?
        .alias("_alpha015_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha015_correlation"))
            .over([col("date")])?
            .alias("_alpha015_correlation_rank"),
    );
    let expression = -op::sum(col("_alpha015_correlation_rank"), 3.0)?.over(security())?;
    Ok(finish(data, expression, "alpha015"))
}

/// Alpha101 — Alpha#16。
///
/// 公式：-rank(covariance(rank(high), rank(volume), 5))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、volume。
/// 先按 date 排名，再按证券计算五日协方差，最后按 date 排名并取负。
pub(super) fn alpha016(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "volume"]).with_columns([
        op::rank(col("high"))
            .over([col("date")])?
            .alias("_alpha016_high_rank"),
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha016_volume_rank"),
    ]);
    let data = data.with_column(
        op::covariance(
            col("_alpha016_high_rank"),
            col("_alpha016_volume_rank"),
            5.0,
        )?
        .over(security())?
        .alias("_alpha016_covariance"),
    );
    let expression = -op::rank(col("_alpha016_covariance")).over([col("date")])?;
    Ok(finish(data, expression, "alpha016"))
}

/// Alpha101 — Alpha#17。
///
/// 公式：-rank(ts_rank(close, 10))
///       * rank(delta(delta(close, 1), 1))
///       * rank(ts_rank(volume / adv20, 5))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume。
/// adv20 按常见 Alpha101 实现使用成交量 20 日滚动均值；所有时序项按证券计算，
/// 所有排名按 date 计算。
pub(super) fn alpha017(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume"]).with_columns([
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha017_adv20"),
        op::ts_rank(col("close"), 10.0)?
            .over(security())?
            .alias("_alpha017_close_rank"),
        op::delta(op::delta(col("close"), 1.0)?, 1.0)?
            .over(security())?
            .alias("_alpha017_delta_delta"),
    ]);
    let data = data.with_columns([
        op::rank(col("_alpha017_close_rank"))
            .over([col("date")])?
            .alias("_alpha017_close_cs_rank"),
        op::rank(col("_alpha017_delta_delta"))
            .over([col("date")])?
            .alias("_alpha017_delta_rank"),
        op::ts_rank(col("volume") / col("_alpha017_adv20"), 5.0)?
            .over(security())?
            .alias("_alpha017_volume_rank"),
    ]);
    let data = data.with_column(
        op::rank(col("_alpha017_volume_rank"))
            .over([col("date")])?
            .alias("_alpha017_volume_cs_rank"),
    );
    let expression = lit(-1.0)
        * col("_alpha017_close_cs_rank")
        * col("_alpha017_delta_rank")
        * col("_alpha017_volume_cs_rank");
    Ok(finish(data, expression, "alpha017"))
}

/// Alpha101 — Alpha#18。
///
/// 公式：-rank(stddev(abs(close - open), 5) + (close - open)
///             + correlation(close, open, 10))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、open。
/// 标准差 ddof=1，相关为十日 Pearson 相关；两项均按证券计算后合成一个截面排名。
pub(super) fn alpha018(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "open"]).with_columns([
        op::stddev((col("close") - col("open")).abs(), 5.0)?
            .over(security())?
            .alias("_alpha018_stddev"),
        op::correlation(col("close"), col("open"), 10.0)?
            .over(security())?
            .alias("_alpha018_correlation"),
    ]);
    let expression = -op::rank(
        col("_alpha018_stddev") + (col("close") - col("open")) + col("_alpha018_correlation"),
    )
    .over([col("date")])?;
    Ok(finish(data, expression, "alpha018"))
}

/// Alpha101 — Alpha#19。
///
/// 公式：-sign((close - delay(close, 7)) + delta(close, 7))
///       * (1 + rank(1 + sum(returns, 250)))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、returns。
/// 价格变化按证券计算，收益的 250 日和按证券计算后做截面排名。
/// 250 日窗口需要约 12 个月预热；默认 2 个月预热会返回空值。
pub(super) fn alpha019(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "returns"]).with_columns([
        op::sum(col("returns"), 250.0)?
            .over(security())?
            .alias("_alpha019_returns_sum"),
        op::delay(col("close"), 7.0)?
            .over(security())?
            .alias("_alpha019_close_delay"),
        op::delta(col("close"), 7.0)?
            .over(security())?
            .alias("_alpha019_close_delta"),
    ]);
    let data = data.with_columns([
        (col("close") - col("_alpha019_close_delay") + col("_alpha019_close_delta"))
            .sign()
            .alias("_alpha019_sign"),
        op::rank(lit(1.0) + col("_alpha019_returns_sum"))
            .over([col("date")])?
            .alias("_alpha019_rank"),
    ]);
    let expression = -col("_alpha019_sign") * (lit(1.0) + col("_alpha019_rank"));
    Ok(finish(data, expression, "alpha019"))
}

/// Alpha101 — Alpha#20。
///
/// 公式：-rank(open - delay(high, 1))
///       * rank(open - delay(close, 1))
///       * rank(open - delay(low, 1))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、high、close、low。
/// 三个前日价格均按证券取滞后，三个差值再按 date 做截面排名。
pub(super) fn alpha020(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "high", "close", "low"]).with_columns([
        op::delay(col("high"), 1.0)?
            .over(security())?
            .alias("_alpha020_high_delay"),
        op::delay(col("close"), 1.0)?
            .over(security())?
            .alias("_alpha020_close_delay"),
        op::delay(col("low"), 1.0)?
            .over(security())?
            .alias("_alpha020_low_delay"),
    ]);
    let data = data.with_columns([
        op::rank(col("open") - col("_alpha020_high_delay"))
            .over([col("date")])?
            .alias("_alpha020_high_rank"),
        op::rank(col("open") - col("_alpha020_close_delay"))
            .over([col("date")])?
            .alias("_alpha020_close_rank"),
        op::rank(col("open") - col("_alpha020_low_delay"))
            .over([col("date")])?
            .alias("_alpha020_low_rank"),
    ]);
    let expression = lit(-1.0)
        * col("_alpha020_high_rank")
        * col("_alpha020_close_rank")
        * col("_alpha020_low_rank");
    Ok(finish(data, expression, "alpha020"))
}

/// Alpha101 — Alpha#21。
///
/// 公式：(sum(close, 8) / 8 + stddev(close, 8)) < sum(close, 2) / 2
///           ? -1
///           : sum(close, 2) / 2 < (sum(close, 8) / 8 - stddev(close, 8))
///               ? 1
///               : volume / adv20 >= 1 ? 1 : -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume。
/// 八日均价与样本标准差构成上下界，二日均价突破上界取 -1，跌破下界取 1。
/// 未突破时以当日成交量是否达到 adv20 决定方向；adv20 为成交量二十日均值。
/// 按证券计算；条件未知时返回 null，仅要求实际选择的分支所需数据有效。
/// 价格分支最早第 8 行有效，成交量分支需至少 20 行；成交量比值非有限时返回 null。
pub(super) fn alpha021(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume"]);
    let data = data.with_column(
        op::ts_mean(col("close"), 8.0)?
            .over(security())?
            .alias("_alpha021_close_mean8"),
    );
    let data = data.with_column(
        op::stddev(col("close"), 8.0)?
            .over(security())?
            .alias("_alpha021_close_stddev8"),
    );
    let data = data.with_column(
        op::ts_mean(col("close"), 2.0)?
            .over(security())?
            .alias("_alpha021_close_mean2"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha021_adv20"),
    );
    let ratio = col("volume") / col("_alpha021_adv20");
    let data = data.with_column(
        when(ratio.clone().is_finite())
            .then(ratio)
            .otherwise(lit(NULL))
            .alias("_alpha021_ratio"),
    );
    let expression = when(
        (col("_alpha021_close_mean8") + col("_alpha021_close_stddev8"))
            .lt(col("_alpha021_close_mean2"))
            .is_not_null(),
    )
    .then(
        when(
            (col("_alpha021_close_mean8") + col("_alpha021_close_stddev8"))
                .lt(col("_alpha021_close_mean2")),
        )
        .then(lit(-1.0))
        .otherwise(
            when(
                col("_alpha021_close_mean2")
                    .lt(col("_alpha021_close_mean8") - col("_alpha021_close_stddev8"))
                    .is_not_null(),
            )
            .then(
                when(
                    col("_alpha021_close_mean2")
                        .lt(col("_alpha021_close_mean8") - col("_alpha021_close_stddev8")),
                )
                .then(lit(1.0))
                .otherwise(
                    when(col("_alpha021_ratio").gt_eq(lit(1.0)).is_not_null())
                        .then(
                            when(col("_alpha021_ratio").gt_eq(lit(1.0)))
                                .then(lit(1.0))
                                .otherwise(lit(-1.0)),
                        )
                        .otherwise(lit(NULL)),
                ),
            )
            .otherwise(lit(NULL)),
        ),
    )
    .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha021"))
}

/// Alpha101 — Alpha#22。
///
/// 公式：-delta(correlation(high, volume, 5), 5) * rank(stddev(close, 20))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、volume、close。
/// 最高价与成交量的五日 Pearson 相关按证券计算，再取五日变化。
/// 收盘价二十日样本标准差按证券计算，再按 date 做截面排名。
/// 至少需要 20 行数据；相关窗口任一序列为常数时返回 null。
pub(super) fn alpha022(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "volume", "close"]);
    let data = data.with_column(
        op::correlation(col("high"), col("volume"), 5.0)?
            .over(security())?
            .alias("_alpha022_correlation"),
    );
    let data = data.with_column(
        op::delta(col("_alpha022_correlation"), 5.0)?
            .over(security())?
            .alias("_alpha022_correlation_delta"),
    );
    let data = data.with_column(
        op::stddev(col("close"), 20.0)?
            .over(security())?
            .alias("_alpha022_close_stddev"),
    );
    let data = data.with_column(
        op::rank(col("_alpha022_close_stddev"))
            .over([col("date")])?
            .alias("_alpha022_close_rank"),
    );
    let expression = (-col("_alpha022_correlation_delta")) * col("_alpha022_close_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha022"))
}

/// Alpha101 — Alpha#23。
///
/// 公式：sum(high, 20) / 20 < high ? -delta(high, 2) : 0
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high。
/// 当日最高价超过二十日均值时，取最高价两日变化的相反数，否则为 0。
/// 均值和变化均按证券计算；至少需要 20 行数据。
/// 均值或当日最高价缺失时条件未知，返回 null；变化只在选中该分支时必需。
pub(super) fn alpha023(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high"]);
    let data = data.with_column(
        op::ts_mean(col("high"), 20.0)?
            .over(security())?
            .alias("_alpha023_high_mean"),
    );
    let data = data.with_column(
        op::delta(col("high"), 2.0)?
            .over(security())?
            .alias("_alpha023_high_delta"),
    );
    let expression = when(col("_alpha023_high_mean").lt(col("high")).is_not_null())
        .then(
            when(col("_alpha023_high_mean").lt(col("high")))
                .then(-col("_alpha023_high_delta"))
                .otherwise(lit(0.0)),
        )
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha023"))
}

/// Alpha101 — Alpha#24。
///
/// 公式：delta(sum(close, 100) / 100, 100) / delay(close, 100) <= 0.05
///           ? -(close - ts_min(close, 100))
///           : -delta(close, 3)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close。
/// 百日均价的一百日变化除以百日前收盘价，判断长期价格变化是否不超过 5%。
/// 满足条件时取相对百日最低收盘价距离的负值，否则取三日变化的负值。
/// 所有时序项均按证券计算，至少需要 200 行数据，默认两个月预热不足。
/// 判断比值缺失或非有限时返回 null，不落入三日变化分支。
pub(super) fn alpha024(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close"]);
    let data = data.with_column(
        op::ts_mean(col("close"), 100.0)?
            .over(security())?
            .alias("_alpha024_close_mean"),
    );
    let data = data.with_column(
        op::delta(col("_alpha024_close_mean"), 100.0)?
            .over(security())?
            .alias("_alpha024_mean_delta"),
    );
    let data = data.with_column(
        op::delay(col("close"), 100.0)?
            .over(security())?
            .alias("_alpha024_close_delay"),
    );
    let data = data.with_column(
        op::ts_min(col("close"), 100.0)?
            .over(security())?
            .alias("_alpha024_close_min"),
    );
    let data = data.with_column(
        op::delta(col("close"), 3.0)?
            .over(security())?
            .alias("_alpha024_close_delta"),
    );
    let ratio = col("_alpha024_mean_delta") / col("_alpha024_close_delay");
    let data = data.with_column(
        when(ratio.clone().is_finite())
            .then(ratio)
            .otherwise(lit(NULL))
            .alias("_alpha024_ratio"),
    );
    let expression = when(col("_alpha024_ratio").lt_eq(lit(0.05)).is_not_null())
        .then(
            when(col("_alpha024_ratio").lt_eq(lit(0.05)))
                .then(-(col("close") - col("_alpha024_close_min")))
                .otherwise(-col("_alpha024_close_delta")),
        )
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha024"))
}

/// Alpha101 — Alpha#25。
///
/// 公式：rank(-returns * adv20 * vwap * (high - close))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、returns、volume、vwap、high、close。
/// adv20 为按证券计算的成交量二十日均值；乘积按 date 做截面排名。
/// returns 使用上游准备的日简单收益率，vwap 为实际成交量加权平均价。
/// 至少需要 20 行数据；任一乘积输入缺失或非有限时不参与截面排名。
pub(super) fn alpha025(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["returns", "volume", "vwap", "high", "close"]);
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha025_adv20"),
    );
    let data = data.with_column(
        op::rank(
            (((-col("returns")) * col("_alpha025_adv20")) * col("vwap"))
                * (col("high") - col("close")),
        )
        .over([col("date")])?
        .alias("_alpha025_product_rank"),
    );
    let expression = col("_alpha025_product_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha025"))
}

/// Alpha101 — Alpha#26。
///
/// 公式：-ts_max(correlation(ts_rank(volume, 5), ts_rank(high, 5), 5), 3)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、volume、high。
/// 成交量、最高价先各取五日时序名次，再计算两个名次序列的五日 Pearson 相关。
/// 取相关系数最近三日最大值的负值；全部运算按证券分组。
/// 至少需要 11 行数据；常数名次序列的相关为空，三日极值窗必须完整。
pub(super) fn alpha026(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["volume", "high"]);
    let data = data.with_column(
        op::ts_rank(col("volume"), 5.0)?
            .over(security())?
            .alias("_alpha026_volume_rank"),
    );
    let data = data.with_column(
        op::ts_rank(col("high"), 5.0)?
            .over(security())?
            .alias("_alpha026_high_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha026_volume_rank"),
            col("_alpha026_high_rank"),
            5.0,
        )?
        .over(security())?
        .alias("_alpha026_correlation"),
    );
    let data = data.with_column(
        op::ts_max(col("_alpha026_correlation"), 3.0)?
            .over(security())?
            .alias("_alpha026_correlation_max"),
    );
    let expression = -col("_alpha026_correlation_max");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha026"))
}

/// Alpha101 — Alpha#27。
///
/// 公式：rank(sum(correlation(rank(volume), rank(vwap), 6), 2) / 2) > 0.5
///           ? -1 : 1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、volume、vwap。
/// 成交量与 vwap 先按 date 做截面排名，再按证券计算六日 Pearson 相关及二日均值。
/// 均值再按 date 排名，大于 0.5 取 -1，其余取 1；恰好等于 0.5 时取 1。
/// 至少需要 7 行数据；排名为空时返回 null，不落入常量 1 分支。
pub(super) fn alpha027(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["volume", "vwap"]);
    let data = data.with_column(
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha027_volume_rank"),
    );
    let data = data.with_column(
        op::rank(col("vwap"))
            .over([col("date")])?
            .alias("_alpha027_vwap_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha027_volume_rank"),
            col("_alpha027_vwap_rank"),
            6.0,
        )?
        .over(security())?
        .alias("_alpha027_correlation"),
    );
    let data = data.with_column(
        op::ts_mean(col("_alpha027_correlation"), 2.0)?
            .over(security())?
            .alias("_alpha027_correlation_mean"),
    );
    let data = data.with_column(
        op::rank(col("_alpha027_correlation_mean"))
            .over([col("date")])?
            .alias("_alpha027_correlation_rank"),
    );
    let expression = when(col("_alpha027_correlation_rank").gt(lit(0.5)).is_not_null())
        .then(
            when(col("_alpha027_correlation_rank").gt(lit(0.5)))
                .then(lit(-1.0))
                .otherwise(lit(1.0)),
        )
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha027"))
}

/// Alpha101 — Alpha#28。
///
/// 公式：scale(correlation(adv20, low, 5) + (high + low) / 2 - close)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、volume、low、high、close。
/// adv20 为证券内成交量二十日均值，与最低价计算五日 Pearson 相关。
/// 与当日中间价偏离收盘价的距离相加，再按 date 缩放，使截面绝对值之和为 1。
/// 至少需要 24 行数据；常数序列相关或截面全零导致的无效缩放返回 null。
pub(super) fn alpha028(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["volume", "low", "high", "close"]);
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha028_adv20"),
    );
    let data = data.with_column(
        op::correlation(col("_alpha028_adv20"), col("low"), 5.0)?
            .over(security())?
            .alias("_alpha028_correlation"),
    );
    let data = data.with_column(
        op::scale(
            (col("_alpha028_correlation") + ((col("high") + col("low")) / lit(2.0))) - col("close"),
            1.0,
        )?
        .over([col("date")])?
        .alias("_alpha028_scaled"),
    );
    let expression = col("_alpha028_scaled");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha028"))
}

/// Alpha101 — Alpha#29。
///
/// 公式：ts_min(product(rank(rank(scale(log(sum(
///           ts_min(rank(rank(-rank(delta(close - 1, 5)))), 2), 1))))), 1), 5)
///           + ts_rank(delay(-returns, 6), 5)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、returns。
/// 保留原公式的多重截面排名及一日 sum、product；原文 min(..., 5) 按五日 ts_min 解释。
/// rank 和 scale 按 date 计算，scale 的截面绝对值之和为 1，log 为自然对数。
/// 时序最小值、乘积、延迟和时序排名按证券计算；第二项为延迟六日负收益的五日名次。
/// 至少需要 11 行数据；log 非有限、缩放分母为零或窗口不完整时返回 null。
pub(super) fn alpha029(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "returns"]);
    let data = data.with_column(
        op::delta(col("close") - lit(1.0), 5.0)?
            .over(security())?
            .alias("_alpha029_close_delta"),
    );
    let data = data.with_column(
        op::rank(col("_alpha029_close_delta"))
            .over([col("date")])?
            .alias("_alpha029_delta_rank"),
    );
    let data = data.with_column(
        op::rank(-col("_alpha029_delta_rank"))
            .over([col("date")])?
            .alias("_alpha029_negative_rank"),
    );
    let data = data.with_column(
        op::rank(col("_alpha029_negative_rank"))
            .over([col("date")])?
            .alias("_alpha029_nested_rank"),
    );
    let data = data.with_column(
        op::ts_min(col("_alpha029_nested_rank"), 2.0)?
            .over(security())?
            .alias("_alpha029_rank_min"),
    );
    let data = data.with_column(
        op::sum(col("_alpha029_rank_min"), 1.0)?
            .over(security())?
            .alias("_alpha029_rank_sum"),
    );
    let data = data.with_column(
        op::scale(col("_alpha029_rank_sum").log(lit(std::f64::consts::E)), 1.0)?
            .over([col("date")])?
            .alias("_alpha029_scaled"),
    );
    let data = data.with_column(
        op::rank(col("_alpha029_scaled"))
            .over([col("date")])?
            .alias("_alpha029_log_rank"),
    );
    let data = data.with_column(
        op::rank(col("_alpha029_log_rank"))
            .over([col("date")])?
            .alias("_alpha029_nested_log_rank"),
    );
    let data = data.with_column(
        op::product(col("_alpha029_nested_log_rank"), 1.0)?
            .over(security())?
            .alias("_alpha029_rank_product"),
    );
    let data = data.with_column(
        op::ts_min(col("_alpha029_rank_product"), 5.0)?
            .over(security())?
            .alias("_alpha029_product_min"),
    );
    let data = data.with_column(
        op::delay(-col("returns"), 6.0)?
            .over(security())?
            .alias("_alpha029_returns_delay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha029_returns_delay"), 5.0)?
            .over(security())?
            .alias("_alpha029_returns_rank"),
    );
    let expression = col("_alpha029_product_min") + col("_alpha029_returns_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha029"))
}

/// Alpha101 — Alpha#30。
///
/// 公式：(1 - rank(sign(close - delay(close, 1))
///           + sign(delay(close, 1) - delay(close, 2))
///           + sign(delay(close, 2) - delay(close, 3))))
///           * sum(volume, 5) / sum(volume, 20)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume。
/// 最近三次单日涨跌方向相加后按 date 排名，取 1 减排名作为反向权重。
/// 成交量五日和占二十日和的比例按证券计算，再乘以上述权重。
/// 至少需要 20 行数据；二十日成交量和为零导致的非有限结果返回 null。
pub(super) fn alpha030(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume"]);
    let data = data.with_column(
        op::delay(col("close"), 1.0)?
            .over(security())?
            .alias("_alpha030_close_delay1"),
    );
    let data = data.with_column(
        op::delay(col("close"), 2.0)?
            .over(security())?
            .alias("_alpha030_close_delay2"),
    );
    let data = data.with_column(
        op::delay(col("close"), 3.0)?
            .over(security())?
            .alias("_alpha030_close_delay3"),
    );
    let data = data.with_column(
        op::rank(
            ((col("close") - col("_alpha030_close_delay1")).sign()
                + (col("_alpha030_close_delay1") - col("_alpha030_close_delay2")).sign())
                + (col("_alpha030_close_delay2") - col("_alpha030_close_delay3")).sign(),
        )
        .over([col("date")])?
        .alias("_alpha030_direction_rank"),
    );
    let data = data.with_column(
        op::sum(col("volume"), 5.0)?
            .over(security())?
            .alias("_alpha030_volume_sum5"),
    );
    let data = data.with_column(
        op::sum(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha030_volume_sum20"),
    );
    let expression = ((lit(1.0) - col("_alpha030_direction_rank")) * col("_alpha030_volume_sum5"))
        / col("_alpha030_volume_sum20");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha030"))
}

/// Alpha101 — Alpha#31。
///
/// 公式：rank(rank(rank(decay_linear(-rank(rank(delta(close, 10))), 10))))
///           + rank(-delta(close, 3))
///           + sign(scale(correlation(adv20, low, 12)))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume、low。
/// 所有 rank、scale 均按 date 计算，变化、线性衰减和相关按证券计算。
/// 十日 decay_linear 从最早到最近依次按 1..10 加权并归一化。
/// adv20 为成交量二十日均值；其与最低价的十二日 Pearson 相关按日期缩放后取符号。
/// 至少需要 31 行数据；三个加数任一为空时结果为空。
pub(super) fn alpha031(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume", "low"]);
    let data = data.with_column(
        op::delta(col("close"), 10.0)?
            .over(security())?
            .alias("_alpha031_close_delta10"),
    );
    let data = data.with_column(
        op::rank(col("_alpha031_close_delta10"))
            .over([col("date")])?
            .alias("_alpha031_delta_rank"),
    );
    let data = data.with_column(
        op::rank(col("_alpha031_delta_rank"))
            .over([col("date")])?
            .alias("_alpha031_nested_delta_rank"),
    );
    let data = data.with_column(
        op::decay_linear(-col("_alpha031_nested_delta_rank"), 10.0)?
            .over(security())?
            .alias("_alpha031_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha031_decay"))
            .over([col("date")])?
            .alias("_alpha031_decay_rank"),
    );
    let data = data.with_column(
        op::rank(col("_alpha031_decay_rank"))
            .over([col("date")])?
            .alias("_alpha031_nested_decay_rank"),
    );
    let data = data.with_column(
        op::rank(col("_alpha031_nested_decay_rank"))
            .over([col("date")])?
            .alias("_alpha031_final_decay_rank"),
    );
    let data = data.with_column(
        op::delta(col("close"), 3.0)?
            .over(security())?
            .alias("_alpha031_close_delta3"),
    );
    let data = data.with_column(
        op::rank(-col("_alpha031_close_delta3"))
            .over([col("date")])?
            .alias("_alpha031_negative_delta_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha031_adv20"),
    );
    let data = data.with_column(
        op::correlation(col("_alpha031_adv20"), col("low"), 12.0)?
            .over(security())?
            .alias("_alpha031_correlation"),
    );
    let data = data.with_column(
        op::scale(col("_alpha031_correlation"), 1.0)?
            .over([col("date")])?
            .alias("_alpha031_scaled_correlation"),
    );
    let expression = (col("_alpha031_final_decay_rank") + col("_alpha031_negative_delta_rank"))
        + col("_alpha031_scaled_correlation").sign();
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha031"))
}

/// Alpha101 — Alpha#32。
///
/// 公式：scale(sum(close, 7) / 7 - close)
///           + 20 * scale(correlation(vwap, delay(close, 5), 230))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、vwap。
/// 七日均价与当日收盘价的差按 date 缩放，截面绝对值之和为 1。
/// vwap 与滞后五日收盘价按证券计算 230 日 Pearson 相关，再按 date 独立缩放。
/// 两项按权重 1 和 20 相加；至少需要 235 行数据，默认两个月预热不足。
/// 相关序列为常数或任一截面缩放无效时结果为空。
pub(super) fn alpha032(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "vwap"]);
    let data = data.with_column(
        op::ts_mean(col("close"), 7.0)?
            .over(security())?
            .alias("_alpha032_close_mean"),
    );
    let data = data.with_column(
        op::scale(col("_alpha032_close_mean") - col("close"), 1.0)?
            .over([col("date")])?
            .alias("_alpha032_scaled_spread"),
    );
    let data = data.with_column(
        op::delay(col("close"), 5.0)?
            .over(security())?
            .alias("_alpha032_close_delay"),
    );
    let data = data.with_column(
        op::correlation(col("vwap"), col("_alpha032_close_delay"), 230.0)?
            .over(security())?
            .alias("_alpha032_correlation"),
    );
    let data = data.with_column(
        op::scale(col("_alpha032_correlation"), 1.0)?
            .over([col("date")])?
            .alias("_alpha032_scaled_correlation"),
    );
    let expression =
        col("_alpha032_scaled_spread") + (lit(20.0) * col("_alpha032_scaled_correlation"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha032"))
}

/// Alpha101 — Alpha#33。
///
/// 公式：rank(-(1 - open / close)^1)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、close。
/// 等价于 rank(open / close - 1)，按 date 做截面平均秩/N。
/// 只读取当日开盘价和收盘价，无时序预热要求。
/// 收盘价为零导致的非有限比值或输入缺失时不参与截面排名。
pub(super) fn alpha033(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "close"]);
    let data = data.with_column(
        op::rank((col("open") / col("close")) - lit(1.0))
            .over([col("date")])?
            .alias("_alpha033_price_rank"),
    );
    let expression = col("_alpha033_price_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha033"))
}

/// Alpha101 — Alpha#34。
///
/// 公式：rank((1 - rank(stddev(returns, 2) / stddev(returns, 5)))
///           + (1 - rank(delta(close, 1))))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、returns、close。
/// 收益二日、五日样本标准差及收盘价单日变化均按证券计算。
/// 波动率比值与价格变化分别按 date 排名，两个反向排名相加后再次按 date 排名。
/// 至少需要 5 行数据；五日标准差为零导致的非有限比值不参与排名。
pub(super) fn alpha034(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["returns", "close"]);
    let data = data.with_column(
        op::stddev(col("returns"), 2.0)?
            .over(security())?
            .alias("_alpha034_returns_stddev2"),
    );
    let data = data.with_column(
        op::stddev(col("returns"), 5.0)?
            .over(security())?
            .alias("_alpha034_returns_stddev5"),
    );
    let data = data.with_column(
        op::rank(col("_alpha034_returns_stddev2") / col("_alpha034_returns_stddev5"))
            .over([col("date")])?
            .alias("_alpha034_volatility_rank"),
    );
    let data = data.with_column(
        op::delta(col("close"), 1.0)?
            .over(security())?
            .alias("_alpha034_close_delta"),
    );
    let data = data.with_column(
        op::rank(col("_alpha034_close_delta"))
            .over([col("date")])?
            .alias("_alpha034_delta_rank"),
    );
    let data = data.with_column(
        op::rank(
            ((lit(1.0) - col("_alpha034_volatility_rank")) + lit(1.0))
                - col("_alpha034_delta_rank"),
        )
        .over([col("date")])?
        .alias("_alpha034_final_rank"),
    );
    let expression = col("_alpha034_final_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha034"))
}

/// Alpha101 — Alpha#35。
///
/// 公式：ts_rank(volume, 32) * (1 - ts_rank(close + high - low, 16))
///           * (1 - ts_rank(returns, 32))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、volume、close、high、low、returns。
/// 三个时序排名均按证券计算，直接返回窗口内的名次，不除以窗口长度。
/// 因此两个 1 - ts_rank 项可为负值；此处不将时序名次改成百分位。
/// 至少需要 32 行数据；任何时序窗口不完整时返回 null。
pub(super) fn alpha035(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["volume", "close", "high", "low", "returns"]);
    let data = data.with_column(
        op::ts_rank(col("volume"), 32.0)?
            .over(security())?
            .alias("_alpha035_volume_rank"),
    );
    let data = data.with_column(
        op::ts_rank((col("close") + col("high")) - col("low"), 16.0)?
            .over(security())?
            .alias("_alpha035_price_rank"),
    );
    let data = data.with_column(
        op::ts_rank(col("returns"), 32.0)?
            .over(security())?
            .alias("_alpha035_returns_rank"),
    );
    let expression = (col("_alpha035_volume_rank") * (lit(1.0) - col("_alpha035_price_rank")))
        * (lit(1.0) - col("_alpha035_returns_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha035"))
}

/// Alpha101 — Alpha#36。
///
/// 公式：2.21 * rank(correlation(close - open, delay(volume, 1), 15))
///           + 0.7 * rank(open - close)
///           + 0.73 * rank(ts_rank(delay(-returns, 6), 5))
///           + rank(abs(correlation(vwap, adv20, 6)))
///           + 0.6 * rank((sum(close, 200) / 200 - open) * (close - open))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、open、volume、returns、vwap。
/// 五项分别描述日内价差与前日量的相关、日内反向价差、滞后负收益名次、
/// 量价相关的绝对值，以及二百日均价偏离与日内价差的乘积。
/// 时序计算按证券分组，所有 rank 按 date 分组；adv20 为成交量二十日均值。
/// 至少需要 200 行数据，默认两个月预热不足；任一加数为空时结果为空。
pub(super) fn alpha036(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "open", "volume", "returns", "vwap"]);
    let data = data.with_column(
        op::delay(col("volume"), 1.0)?
            .over(security())?
            .alias("_alpha036_volume_delay"),
    );
    let data = data.with_column(
        op::correlation(
            col("close") - col("open"),
            col("_alpha036_volume_delay"),
            15.0,
        )?
        .over(security())?
        .alias("_alpha036_price_volume_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha036_price_volume_correlation"))
            .over([col("date")])?
            .alias("_alpha036_correlation_rank"),
    );
    let data = data.with_column(
        op::rank(col("open") - col("close"))
            .over([col("date")])?
            .alias("_alpha036_spread_rank"),
    );
    let data = data.with_column(
        op::delay(-col("returns"), 6.0)?
            .over(security())?
            .alias("_alpha036_returns_delay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha036_returns_delay"), 5.0)?
            .over(security())?
            .alias("_alpha036_returns_ts_rank"),
    );
    let data = data.with_column(
        op::rank(col("_alpha036_returns_ts_rank"))
            .over([col("date")])?
            .alias("_alpha036_returns_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha036_adv20"),
    );
    let data = data.with_column(
        op::correlation(col("vwap"), col("_alpha036_adv20"), 6.0)?
            .over(security())?
            .alias("_alpha036_vwap_volume_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha036_vwap_volume_correlation").abs())
            .over([col("date")])?
            .alias("_alpha036_vwap_correlation_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("close"), 200.0)?
            .over(security())?
            .alias("_alpha036_close_mean"),
    );
    let data = data.with_column(
        op::rank((col("_alpha036_close_mean") - col("open")) * (col("close") - col("open")))
            .over([col("date")])?
            .alias("_alpha036_mean_spread_rank"),
    );
    let expression = ((((lit(2.21) * col("_alpha036_correlation_rank"))
        + (lit(0.7) * col("_alpha036_spread_rank")))
        + (lit(0.73) * col("_alpha036_returns_rank")))
        + col("_alpha036_vwap_correlation_rank"))
        + (lit(0.6) * col("_alpha036_mean_spread_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha036"))
}

/// Alpha101 — Alpha#37。
///
/// 公式：rank(correlation(delay(open - close, 1), close, 200))
///           + rank(open - close)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、close。
/// 前日日内价差与当日收盘价按证券计算二百日 Pearson 相关。
/// 相关系数和当日日内反向价差分别按 date 排名后相加。
/// 至少需要 201 行数据，默认两个月预热不足；相关序列为常数时返回 null。
pub(super) fn alpha037(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "close"]);
    let data = data.with_column(
        op::delay(col("open") - col("close"), 1.0)?
            .over(security())?
            .alias("_alpha037_spread_delay"),
    );
    let data = data.with_column(
        op::correlation(col("_alpha037_spread_delay"), col("close"), 200.0)?
            .over(security())?
            .alias("_alpha037_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha037_correlation"))
            .over([col("date")])?
            .alias("_alpha037_correlation_rank"),
    );
    let data = data.with_column(
        op::rank(col("open") - col("close"))
            .over([col("date")])?
            .alias("_alpha037_spread_rank"),
    );
    let expression = col("_alpha037_correlation_rank") + col("_alpha037_spread_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha037"))
}

/// Alpha101 — Alpha#38。
///
/// 公式：-rank(ts_rank(close, 10)) * rank(close / open)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、open。
/// 收盘价先按证券取十日时序名次，再按 date 做截面排名并取负。
/// 当日收盘价与开盘价的比值按 date 排名，与第一项相乘。
/// 至少需要 10 行数据；开盘价为零导致的非有限比值不参与截面排名。
pub(super) fn alpha038(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "open"]);
    let data = data.with_column(
        op::ts_rank(col("close"), 10.0)?
            .over(security())?
            .alias("_alpha038_close_ts_rank"),
    );
    let data = data.with_column(
        op::rank(col("_alpha038_close_ts_rank"))
            .over([col("date")])?
            .alias("_alpha038_close_rank"),
    );
    let data = data.with_column(
        op::rank(col("close") / col("open"))
            .over([col("date")])?
            .alias("_alpha038_ratio_rank"),
    );
    let expression = (-col("_alpha038_close_rank")) * col("_alpha038_ratio_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha038"))
}

/// Alpha101 — Alpha#39。
///
/// 公式：-rank(delta(close, 7) * (1 - rank(decay_linear(volume / adv20, 9))))
///           * (1 + rank(sum(returns, 250)))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume、returns。
/// adv20 为证券内成交量二十日均值，量比做九日线性衰减后按 date 排名。
/// 七日价格变化乘以反向量比排名后，再按 date 排名并取负。
/// 乘以 1 加二百五十日收益和的截面排名；所有时序项按证券计算。
/// 至少需要 250 行数据，默认两个月预热不足；缺失或非有限量比不补零。
pub(super) fn alpha039(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume", "returns"]);
    let data = data.with_column(
        op::delta(col("close"), 7.0)?
            .over(security())?
            .alias("_alpha039_close_delta"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha039_adv20"),
    );
    let data = data.with_column(
        op::decay_linear(col("volume") / col("_alpha039_adv20"), 9.0)?
            .over(security())?
            .alias("_alpha039_volume_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha039_volume_decay"))
            .over([col("date")])?
            .alias("_alpha039_volume_rank"),
    );
    let data = data.with_column(
        op::rank(col("_alpha039_close_delta") * (lit(1.0) - col("_alpha039_volume_rank")))
            .over([col("date")])?
            .alias("_alpha039_price_rank"),
    );
    let data = data.with_column(
        op::sum(col("returns"), 250.0)?
            .over(security())?
            .alias("_alpha039_returns_sum"),
    );
    let data = data.with_column(
        op::rank(col("_alpha039_returns_sum"))
            .over([col("date")])?
            .alias("_alpha039_returns_rank"),
    );
    let expression = (-col("_alpha039_price_rank")) * (lit(1.0) + col("_alpha039_returns_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha039"))
}

/// Alpha101 — Alpha#40。
///
/// 公式：-rank(stddev(high, 10)) * correlation(high, volume, 10)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、volume。
/// 最高价十日样本标准差按证券计算，再按 date 排名并取负。
/// 最高价与成交量的十日 Pearson 相关按证券计算，与第一项相乘。
/// 至少需要 10 行数据；相关序列为常数或窗口不完整时返回 null。
pub(super) fn alpha040(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "volume"]);
    let data = data.with_column(
        op::stddev(col("high"), 10.0)?
            .over(security())?
            .alias("_alpha040_high_stddev"),
    );
    let data = data.with_column(
        op::rank(col("_alpha040_high_stddev"))
            .over([col("date")])?
            .alias("_alpha040_high_rank"),
    );
    let data = data.with_column(
        op::correlation(col("high"), col("volume"), 10.0)?
            .over(security())?
            .alias("_alpha040_correlation"),
    );
    let expression = (-col("_alpha040_high_rank")) * col("_alpha040_correlation");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha040"))
}

/// Alpha101 — Alpha#41。
///
/// 公式：(high * low)^0.5 - vwap
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、low、vwap。
/// 当日最高价与最低价的几何均值减去实际 vwap，无时序窗口或截面排名。
/// 使用普通平方根，不使用 SignedPower；价格乘积为负导致的非有限结果返回 null。
/// vwap 缺失时保持空值，不用其他价格均值替代。
pub(super) fn alpha041(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "low", "vwap"]);

    let expression = (col("high") * col("low")).pow(lit(0.5)) - col("vwap");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha041"))
}

/// Alpha101 — Alpha#42。
///
/// 公式：rank(vwap - close) / rank(vwap + close)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、close。
/// 两个价差/价格和分别按 date 做截面平均秩/N，再取排名比值。
/// 只读取当日数据，无时序预热要求；有效截面秩大于零。
/// 任一排名输入缺失或非有限时该行结果为空。
pub(super) fn alpha042(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "close"]);
    let data = data.with_column(
        op::rank(col("vwap") - col("close"))
            .over([col("date")])?
            .alias("_alpha042_spread_rank"),
    );
    let data = data.with_column(
        op::rank(col("vwap") + col("close"))
            .over([col("date")])?
            .alias("_alpha042_sum_rank"),
    );
    let expression = col("_alpha042_spread_rank") / col("_alpha042_sum_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha042"))
}

/// Alpha101 — Alpha#43。
///
/// 公式：ts_rank(volume / adv20, 20) * ts_rank(-delta(close, 7), 8)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、volume、close。
/// adv20 为成交量二十日均值，量比再取二十日时序名次。
/// 收盘价七日变化取负后取八日时序名次，与量比名次相乘。
/// 全部按证券计算；名次不除以窗口长度，至少需要 39 行数据。
/// 成交量均值为零导致的非有限量比及不完整窗口均返回 null。
pub(super) fn alpha043(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["volume", "close"]);
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha043_adv20"),
    );
    let data = data.with_column(
        op::ts_rank(col("volume") / col("_alpha043_adv20"), 20.0)?
            .over(security())?
            .alias("_alpha043_volume_rank"),
    );
    let data = data.with_column(
        op::delta(col("close"), 7.0)?
            .over(security())?
            .alias("_alpha043_close_delta"),
    );
    let data = data.with_column(
        op::ts_rank(-col("_alpha043_close_delta"), 8.0)?
            .over(security())?
            .alias("_alpha043_price_rank"),
    );
    let expression = col("_alpha043_volume_rank") * col("_alpha043_price_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha043"))
}

/// Alpha101 — Alpha#44。
///
/// 公式：-correlation(high, rank(volume), 5)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、volume。
/// 成交量先按 date 做截面排名，与原始最高价按证券计算五日 Pearson 相关并取负。
/// 最高价不做截面排名；至少需要 5 行数据。
/// 最高价或成交量排名序列为常数、窗口不完整时返回 null。
pub(super) fn alpha044(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "volume"]);
    let data = data.with_column(
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha044_volume_rank"),
    );
    let data = data.with_column(
        op::correlation(col("high"), col("_alpha044_volume_rank"), 5.0)?
            .over(security())?
            .alias("_alpha044_correlation"),
    );
    let expression = -col("_alpha044_correlation");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha044"))
}

/// Alpha101 — Alpha#45。
///
/// 公式：-rank(sum(delay(close, 5), 20) / 20) * correlation(close, volume, 2)
///           * rank(correlation(sum(close, 5), sum(close, 20), 2))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume。
/// 收盘价滞后五日后取二十日均值，再按 date 做截面排名。
/// 收盘价与成交量直接取二日相关；五日、二十日收盘价和也取二日相关后按 date 排名。
/// 时序计算均按证券分组；至少需要 25 行数据。
/// 任一相关序列为常数或所需窗口不完整时返回 null。
pub(super) fn alpha045(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume"]);
    let data = data.with_column(
        op::delay(col("close"), 5.0)?
            .over(security())?
            .alias("_alpha045_close_delay"),
    );
    let data = data.with_column(
        op::ts_mean(col("_alpha045_close_delay"), 20.0)?
            .over(security())?
            .alias("_alpha045_close_mean"),
    );
    let data = data.with_column(
        op::rank(col("_alpha045_close_mean"))
            .over([col("date")])?
            .alias("_alpha045_mean_rank"),
    );
    let data = data.with_column(
        op::correlation(col("close"), col("volume"), 2.0)?
            .over(security())?
            .alias("_alpha045_correlation"),
    );
    let data = data.with_column(
        op::sum(col("close"), 5.0)?
            .over(security())?
            .alias("_alpha045_close_sum5"),
    );
    let data = data.with_column(
        op::sum(col("close"), 20.0)?
            .over(security())?
            .alias("_alpha045_close_sum20"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha045_close_sum5"),
            col("_alpha045_close_sum20"),
            2.0,
        )?
        .over(security())?
        .alias("_alpha045_sums_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha045_sums_correlation"))
            .over([col("date")])?
            .alias("_alpha045_sums_rank"),
    );
    let expression =
        ((-col("_alpha045_mean_rank")) * col("_alpha045_correlation")) * col("_alpha045_sums_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha045"))
}

/// Alpha101 — Alpha#46。
///
/// 公式：slope = (delay(close, 20) - delay(close, 10)) / 10
///           - (delay(close, 10) - close) / 10
///       slope > 0.25 ? -1 : slope < 0 ? 1 : -(close - delay(close, 1))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close。
/// 比较相邻两段十日价格变化：slope 大于 0.25 取 -1，小于 0 取 1，其余取单日反向变化。
/// 0.25 和 0 均落入单日变化分支；阈值为价格变化，非收益率。
/// 所有延迟按证券计算，至少需要 21 行数据；slope 缺失时返回 null。
pub(super) fn alpha046(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close"]);
    let data = data.with_column(
        op::delay(col("close"), 20.0)?
            .over(security())?
            .alias("_alpha046_close_delay20"),
    );
    let data = data.with_column(
        op::delay(col("close"), 10.0)?
            .over(security())?
            .alias("_alpha046_close_delay10"),
    );
    let data = data.with_column(
        op::delta(col("close"), 1.0)?
            .over(security())?
            .alias("_alpha046_close_delta"),
    );
    let expression = when(
        (((col("_alpha046_close_delay20") - col("_alpha046_close_delay10")) / lit(10.0))
            - ((col("_alpha046_close_delay10") - col("close")) / lit(10.0)))
        .gt(lit(0.25))
        .is_not_null(),
    )
    .then(
        when(
            (((col("_alpha046_close_delay20") - col("_alpha046_close_delay10")) / lit(10.0))
                - ((col("_alpha046_close_delay10") - col("close")) / lit(10.0)))
            .gt(lit(0.25)),
        )
        .then(lit(-1.0))
        .otherwise(
            when(
                (((col("_alpha046_close_delay20") - col("_alpha046_close_delay10")) / lit(10.0))
                    - ((col("_alpha046_close_delay10") - col("close")) / lit(10.0)))
                .lt(lit(0.0))
                .is_not_null(),
            )
            .then(
                when(
                    (((col("_alpha046_close_delay20") - col("_alpha046_close_delay10"))
                        / lit(10.0))
                        - ((col("_alpha046_close_delay10") - col("close")) / lit(10.0)))
                    .lt(lit(0.0)),
                )
                .then(lit(1.0))
                .otherwise(-col("_alpha046_close_delta")),
            )
            .otherwise(lit(NULL)),
        ),
    )
    .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha046"))
}

/// Alpha101 — Alpha#47。
///
/// 公式：rank(1 / close) * volume / adv20
///           * (high * rank(high - close) / (sum(high, 5) / 5))
///           - rank(vwap - delay(vwap, 5))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume、high、vwap。
/// 所有 rank 按 date 计算，adv20 为证券内成交量二十日均值。
/// 最高价五日均值和 vwap 五日延迟按证券计算；第一项为价格与成交量排名权重，
/// 第二项为 vwap 五日变化的截面排名；至少需要 20 行数据。
/// 收盘价、adv20 或最高价均值为零导致的非有限计算结果返回 null。
pub(super) fn alpha047(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume", "high", "vwap"]);
    let data = data.with_column(
        op::rank(lit(1.0) / col("close"))
            .over([col("date")])?
            .alias("_alpha047_inverse_close_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha047_adv20"),
    );
    let data = data.with_column(
        op::rank(col("high") - col("close"))
            .over([col("date")])?
            .alias("_alpha047_spread_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("high"), 5.0)?
            .over(security())?
            .alias("_alpha047_high_mean"),
    );
    let data = data.with_column(
        op::delay(col("vwap"), 5.0)?
            .over(security())?
            .alias("_alpha047_vwap_delay"),
    );
    let data = data.with_column(
        op::rank(col("vwap") - col("_alpha047_vwap_delay"))
            .over([col("date")])?
            .alias("_alpha047_vwap_rank"),
    );
    let expression = (((col("_alpha047_inverse_close_rank") * col("volume"))
        / col("_alpha047_adv20"))
        * ((col("high") * col("_alpha047_spread_rank")) / col("_alpha047_high_mean")))
        - col("_alpha047_vwap_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha047"))
}

/// Alpha101 — Alpha#48。
///
/// 公式：indneutralize(
///           correlation(delta(close, 1), delta(delay(close, 1), 1), 250)
///           * delta(close, 1) / close, IndClass.subindustry)
///           / sum((delta(close, 1) / delay(close, 1))^2, 250)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、industry_l2。
/// 相邻两日的价格变化序列按证券计算 250 日 Pearson 相关，乘以当日价格变化并除以收盘价。
/// 本实现使用二级行业 industry_l2 做中性化，按 (date, industry_l2) 减去行业内有效值均值。
/// 再除以证券内 250 日价格收益平方和；此收益由 close 派生，不读取 returns 列。
/// 至少需要 252 行数据（含当日），默认两个月预热不足。
/// 行业缺失时返回 null，单成员行业中性化分子为 0；常数相关或非有限除法返回 null。
pub(super) fn alpha048(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "industry_l2"]);
    let data = data.with_column(
        op::delta(col("close"), 1.0)?
            .over(security())?
            .alias("_alpha048_close_delta"),
    );
    let data = data.with_column(
        op::delay(col("close"), 1.0)?
            .over(security())?
            .alias("_alpha048_close_delay"),
    );
    let data = data.with_column(
        op::delta(col("_alpha048_close_delay"), 1.0)?
            .over(security())?
            .alias("_alpha048_previous_delta"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha048_close_delta"),
            col("_alpha048_previous_delta"),
            250.0,
        )?
        .over(security())?
        .alias("_alpha048_correlation"),
    );
    let data = data.with_column(
        ((col("_alpha048_correlation") * col("_alpha048_close_delta")) / col("close"))
            .alias("_alpha048_raw"),
    );
    let data = data.with_column(
        op::indneutralize(col("_alpha048_raw"), &[col("date"), col("industry_l2")])?
            .alias("_alpha048_neutralized"),
    );
    let data = data.with_column(
        op::sum(
            (col("_alpha048_close_delta") / col("_alpha048_close_delay")).pow(lit(2.0)),
            250.0,
        )?
        .over(security())?
        .alias("_alpha048_returns_square_sum"),
    );
    let expression = col("_alpha048_neutralized") / col("_alpha048_returns_square_sum");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha048"))
}

/// Alpha101 — Alpha#49。
///
/// 公式：slope = (delay(close, 20) - delay(close, 10)) / 10
///           - (delay(close, 10) - close) / 10
///       slope < -0.1 ? 1 : -(close - delay(close, 1))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close。
/// 与 Alpha#46 使用相同的两段十日价格变化差，阈值改为 -0.1。
/// 严格小于 -0.1 时取 1，恰好等于阈值或高于阈值时取单日反向变化。
/// 所有延迟按证券计算，至少需要 21 行数据；slope 缺失时返回 null。
pub(super) fn alpha049(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close"]);
    let data = data.with_column(
        op::delay(col("close"), 20.0)?
            .over(security())?
            .alias("_alpha049_close_delay20"),
    );
    let data = data.with_column(
        op::delay(col("close"), 10.0)?
            .over(security())?
            .alias("_alpha049_close_delay10"),
    );
    let data = data.with_column(
        op::delta(col("close"), 1.0)?
            .over(security())?
            .alias("_alpha049_close_delta"),
    );
    let expression = when(
        (((col("_alpha049_close_delay20") - col("_alpha049_close_delay10")) / lit(10.0))
            - ((col("_alpha049_close_delay10") - col("close")) / lit(10.0)))
        .lt(lit(-0.1))
        .is_not_null(),
    )
    .then(
        when(
            (((col("_alpha049_close_delay20") - col("_alpha049_close_delay10")) / lit(10.0))
                - ((col("_alpha049_close_delay10") - col("close")) / lit(10.0)))
            .lt(lit(-0.1)),
        )
        .then(lit(1.0))
        .otherwise(-col("_alpha049_close_delta")),
    )
    .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha049"))
}

/// Alpha101 — Alpha#50。
///
/// 公式：-ts_max(rank(correlation(rank(volume), rank(vwap), 5)), 5)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、volume、vwap。
/// 成交量与 vwap 先分别按 date 排名，再按证券计算五日 Pearson 相关。
/// 相关系数按 date 排名，最后按证券取五日最大值并取负。
/// 至少需要 9 行数据；相关序列为常数或五日最大值窗口不完整时返回 null。
pub(super) fn alpha050(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["volume", "vwap"]);
    let data = data.with_column(
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha050_volume_rank"),
    );
    let data = data.with_column(
        op::rank(col("vwap"))
            .over([col("date")])?
            .alias("_alpha050_vwap_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha050_volume_rank"),
            col("_alpha050_vwap_rank"),
            5.0,
        )?
        .over(security())?
        .alias("_alpha050_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha050_correlation"))
            .over([col("date")])?
            .alias("_alpha050_correlation_rank"),
    );
    let data = data.with_column(
        op::ts_max(col("_alpha050_correlation_rank"), 5.0)?
            .over(security())?
            .alias("_alpha050_rank_max"),
    );
    let expression = -col("_alpha050_rank_max");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha050"))
}

/// Alpha101 — Alpha#51。
///
/// 公式：slope = (delay(close, 20) - delay(close, 10)) / 10
///           - (delay(close, 10) - close) / 10
///       slope < -0.05 ? 1 : -(close - delay(close, 1))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close。
/// 与 Alpha#46 使用相同的两段十日价格变化差，阈值改为 -0.05。
/// 严格小于 -0.05 时取 1，恰好等于阈值或高于阈值时取单日反向变化。
/// 所有延迟按证券计算，至少需要 21 行数据；slope 缺失时返回 null。
pub(super) fn alpha051(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close"]);
    let data = data.with_column(
        op::delay(col("close"), 20.0)?
            .over(security())?
            .alias("_alpha051_close_delay20"),
    );
    let data = data.with_column(
        op::delay(col("close"), 10.0)?
            .over(security())?
            .alias("_alpha051_close_delay10"),
    );
    let data = data.with_column(
        op::delta(col("close"), 1.0)?
            .over(security())?
            .alias("_alpha051_close_delta"),
    );
    let expression = when(
        (((col("_alpha051_close_delay20") - col("_alpha051_close_delay10")) / lit(10.0))
            - ((col("_alpha051_close_delay10") - col("close")) / lit(10.0)))
        .lt(lit(-0.05))
        .is_not_null(),
    )
    .then(
        when(
            (((col("_alpha051_close_delay20") - col("_alpha051_close_delay10")) / lit(10.0))
                - ((col("_alpha051_close_delay10") - col("close")) / lit(10.0)))
            .lt(lit(-0.05)),
        )
        .then(lit(1.0))
        .otherwise(-col("_alpha051_close_delta")),
    )
    .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha051"))
}

/// Alpha101 — Alpha#52。
///
/// 公式：((-1 * ts_min(low, 5)) + delay(ts_min(low, 5), 5))
///       * rank((sum(returns, 240) - sum(returns, 20)) / 220)
///       * ts_rank(volume, 5)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、low、volume、returns。
/// 最低价五日最小值及其五日延迟按证券计算；240 日与 20 日收益和之差先除以 220，
/// 再按 date 做截面排名；当日成交量取五日时序名次，三项相乘。
/// 至少需要 240 行数据，默认两个月预热不足；任一项缺失或非有限时结果为空。
pub(super) fn alpha052(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["low", "volume", "returns"]);
    let data = data.with_column(
        op::ts_min(col("low"), 5.0)?
            .over(security())?
            .alias("_alpha052_low_min"),
    );
    let data = data.with_column(
        op::delay(col("_alpha052_low_min"), 5.0)?
            .over(security())?
            .alias("_alpha052_low_min_delay"),
    );
    let data = data.with_column(
        op::sum(col("returns"), 240.0)?
            .over(security())?
            .alias("_alpha052_returns_sum240"),
    );
    let data = data.with_column(
        op::sum(col("returns"), 20.0)?
            .over(security())?
            .alias("_alpha052_returns_sum20"),
    );
    let data = data.with_column(
        op::rank((col("_alpha052_returns_sum240") - col("_alpha052_returns_sum20")) / lit(220.0))
            .over([col("date")])?
            .alias("_alpha052_returns_rank"),
    );
    let data = data.with_column(
        op::ts_rank(col("volume"), 5.0)?
            .over(security())?
            .alias("_alpha052_volume_rank"),
    );
    let expression = (((lit(-1.0) * col("_alpha052_low_min")) + col("_alpha052_low_min_delay"))
        * col("_alpha052_returns_rank"))
        * col("_alpha052_volume_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha052"))
}

/// Alpha101 — Alpha#53。
///
/// 公式：-delta((((close - low) - (high - close)) / (close - low)), 9)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、low、high。
/// 先按证券计算收盘价在当日区间中的相对位置变化，再取九日差分并取负。
/// 至少需要 10 行数据；收盘价等于最低价导致比值非有限时该行结果为空。
pub(super) fn alpha053(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "low", "high"]).with_column(
        (((col("close") - col("low")) - (col("high") - col("close")))
            / (col("close") - col("low")))
        .alias("_alpha053_close_location"),
    );
    let expression = -op::delta(col("_alpha053_close_location"), 9.0)?.over(security())?;
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha053"))
}

/// Alpha101 — Alpha#54。
///
/// 公式：(-1 * ((low - close) * (open^5))) / ((low - high) * (close^5))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、high、low、close。
/// 只读取当日行情，计算区间下沿与收盘价差及五次日方价格比，无时序窗口或截面排名。
/// 分母为零导致的非有限结果返回 null。
pub(super) fn alpha054(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "high", "low", "close"]);
    let expression = (lit(-1.0) * ((col("low") - col("close")) * col("open").pow(lit(5.0))))
        / ((col("low") - col("high")) * col("close").pow(lit(5.0)));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha054"))
}

/// Alpha101 — Alpha#55。
///
/// 公式：-correlation(rank(((close - ts_min(low, 12))
///           / (ts_max(high, 12) - ts_min(low, 12)))), rank(volume), 6)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、low、high、volume。
/// 先用证券内十二日最高价与最低价把收盘价归一到区间位置，再按 date 排名；
/// 与成交量截面排名按证券计算六日 Pearson 相关并取负。
/// 至少需要 17 行数据；区间宽度为零导致的非有限位置不参与排名。
pub(super) fn alpha055(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "low", "high", "volume"]);
    let data = data.with_column(
        op::ts_min(col("low"), 12.0)?
            .over(security())?
            .alias("_alpha055_low_min"),
    );
    let data = data.with_column(
        op::ts_max(col("high"), 12.0)?
            .over(security())?
            .alias("_alpha055_high_max"),
    );
    let data = data.with_column(
        ((col("close") - col("_alpha055_low_min"))
            / (col("_alpha055_high_max") - col("_alpha055_low_min")))
        .alias("_alpha055_position"),
    );
    let data = data.with_column(
        op::rank(col("_alpha055_position"))
            .over([col("date")])?
            .alias("_alpha055_position_rank"),
    );
    let data = data.with_column(
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha055_volume_rank"),
    );
    let expression = -op::correlation(
        col("_alpha055_position_rank"),
        col("_alpha055_volume_rank"),
        6.0,
    )?
    .over(security())?;
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha055"))
}

/// Alpha101 — Alpha#56。
///
/// 公式：0 - (1 * (rank((sum(returns, 10) / sum(sum(returns, 2), 3)))
///       * rank((returns * cap))))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、returns、market_cap。
/// cap 使用面板总市值 market_cap；先按证券计算收益十日和及二日和的三日再和，
/// 两者比值与当日收益乘市值分别按 date 排名后相乘并取负。
/// 至少需要 10 行数据；分母为零或任一排名缺失时结果为空。
pub(super) fn alpha056(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["returns", "market_cap"]);
    let data = data.with_column(
        op::sum(col("returns"), 10.0)?
            .over(security())?
            .alias("_alpha056_returns_sum10"),
    );
    let data = data.with_column(
        op::sum(col("returns"), 2.0)?
            .over(security())?
            .alias("_alpha056_returns_sum2"),
    );
    let data = data.with_column(
        op::sum(col("_alpha056_returns_sum2"), 3.0)?
            .over(security())?
            .alias("_alpha056_returns_sum2x3"),
    );
    let data = data.with_column(
        op::rank(col("_alpha056_returns_sum10") / col("_alpha056_returns_sum2x3"))
            .over([col("date")])?
            .alias("_alpha056_returns_rank"),
    );
    let data = data.with_column(
        op::rank(col("returns") * col("market_cap"))
            .over([col("date")])?
            .alias("_alpha056_cap_rank"),
    );
    let expression = -(col("_alpha056_returns_rank") * col("_alpha056_cap_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha056"))
}

/// Alpha101 — Alpha#57。
///
/// 公式：0 - (1 * ((close - vwap) / decay_linear(rank(ts_argmax(close, 30)), 2)))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、vwap。
/// 收盘价三十日时序最大值位置先按 date 排名，再按证券做二日线性衰减；
/// 当日收盘价与 vwap 之差除以该衰减值并取负。
/// vwap 缺失时保持空值；至少需要 31 行数据。
pub(super) fn alpha057(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "vwap"]);
    let data = data.with_column(
        op::ts_argmax(col("close"), 30.0)?
            .over(security())?
            .alias("_alpha057_close_argmax"),
    );
    let data = data.with_column(
        op::rank(col("_alpha057_close_argmax"))
            .over([col("date")])?
            .alias("_alpha057_argmax_rank"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha057_argmax_rank"), 2.0)?
            .over(security())?
            .alias("_alpha057_decay"),
    );
    let expression = -((col("close") - col("vwap")) / col("_alpha057_decay"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha057"))
}

/// Alpha101 — Alpha#58。
///
/// 公式：-1 * Ts_Rank(decay_linear(correlation(
///           IndNeutralize(vwap, IndClass.sector), volume, 3.92795), 7.89291), 5.50322)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、volume、industry_l1。
/// sector 使用一级行业 industry_l1；vwap 按 (date, industry_l1) 去均值后与成交量
/// 按证券计算 Pearson 相关，小数周期向下取整为 3、7、5 日，依次衰减与取时序名次并取负。
/// 至少需要 13 行数据；行业缺失或窗口不完整时结果为空。
pub(super) fn alpha058(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "volume", "industry_l1"]);
    let data = data.with_column(
        op::indneutralize(col("vwap"), &[col("date"), col("industry_l1")])?
            .alias("_alpha058_neutralized_vwap"),
    );
    let data = data.with_column(
        op::correlation(col("_alpha058_neutralized_vwap"), col("volume"), 3.92795)?
            .over(security())?
            .alias("_alpha058_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha058_correlation"), 7.89291)?
            .over(security())?
            .alias("_alpha058_decay"),
    );
    let expression = -op::ts_rank(col("_alpha058_decay"), 5.50322)?.over(security())?;
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha058"))
}

/// Alpha101 — Alpha#59。
///
/// 公式：-1 * Ts_Rank(decay_linear(correlation(
///           IndNeutralize(((vwap * 0.728317) + (vwap * (1 - 0.728317))),
///                         IndClass.industry), volume, 4.25197), 16.2289), 8.19648)
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、volume、industry_l1。
/// industry 使用一级行业 industry_l1；保留公式中的线性组合后按 (date, industry_l1)
/// 去均值，与成交量按证券计算相关，小数周期向下取整为 4、16、8 日。
/// 至少需要 26 行数据；行业缺失或窗口不完整时结果为空。
pub(super) fn alpha059(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "volume", "industry_l1"]);
    let data = data.with_column(
        ((col("vwap") * lit(0.728317)) + (col("vwap") * (lit(1.0) - lit(0.728317))))
            .alias("_alpha059_weighted_vwap"),
    );
    let data = data.with_column(
        op::indneutralize(
            col("_alpha059_weighted_vwap"),
            &[col("date"), col("industry_l1")],
        )?
        .alias("_alpha059_neutralized_vwap"),
    );
    let data = data.with_column(
        op::correlation(col("_alpha059_neutralized_vwap"), col("volume"), 4.25197)?
            .over(security())?
            .alias("_alpha059_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha059_correlation"), 16.2289)?
            .over(security())?
            .alias("_alpha059_decay"),
    );
    let expression = -op::ts_rank(col("_alpha059_decay"), 8.19648)?.over(security())?;
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha059"))
}

/// Alpha101 — Alpha#60。
///
/// 公式：0 - (1 * ((2 * scale(rank(((((close - low) - (high - close))
///                             / (high - low)) * volume))))
///                  - scale(rank(ts_argmax(close, 10)))))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、low、high、volume。
/// 当日区间位置乘成交量先按 date 排名并缩放到绝对值和为 1，再乘以 2；
/// 收盘价十日时序最大值位置排名并缩放后相减取负。
/// 至少需要 10 行数据；区间宽度为零或截面缩放无效时结果为空。
pub(super) fn alpha060(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "low", "high", "volume"]);
    let data = data.with_column(
        ((((col("close") - col("low")) - (col("high") - col("close")))
            / (col("high") - col("low")))
            * col("volume"))
        .alias("_alpha060_volume_weighted_range"),
    );
    let data = data.with_column(
        op::rank(col("_alpha060_volume_weighted_range"))
            .over([col("date")])?
            .alias("_alpha060_range_rank"),
    );
    let data = data.with_column(
        op::scale(col("_alpha060_range_rank"), 1.0)?
            .over([col("date")])?
            .alias("_alpha060_scaled_range_rank"),
    );
    let data = data.with_column(
        op::ts_argmax(col("close"), 10.0)?
            .over(security())?
            .alias("_alpha060_close_argmax"),
    );
    let data = data.with_column(
        op::rank(col("_alpha060_close_argmax"))
            .over([col("date")])?
            .alias("_alpha060_argmax_rank"),
    );
    let data = data.with_column(
        op::scale(col("_alpha060_argmax_rank"), 1.0)?
            .over([col("date")])?
            .alias("_alpha060_scaled_argmax_rank"),
    );
    let expression =
        (lit(2.0) * col("_alpha060_scaled_range_rank")) - col("_alpha060_scaled_argmax_rank");
    let expression = -(lit(1.0) * expression);
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha060"))
}

/// Alpha101 — Alpha#61。
///
/// 公式：rank((vwap - ts_min(vwap, 16.1219)))
///       < rank(correlation(vwap, adv180, 17.9282))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、volume。
/// adv180 为成交量 180 日均值；小数周期向下取整为 16 日和 17 日。
/// 偏离最低价的截面排名小于相关排名时取 1，否则取 0。
/// 至少需要 196 行数据，默认两个月预热不足；比较输入缺失时结果为空。
pub(super) fn alpha061(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "volume"]);
    let data = data.with_column(
        op::ts_min(col("vwap"), 16.1219)?
            .over(security())?
            .alias("_alpha061_vwap_min"),
    );
    let data = data.with_column(
        op::rank(col("vwap") - col("_alpha061_vwap_min"))
            .over([col("date")])?
            .alias("_alpha061_vwap_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 180.0)?
            .over(security())?
            .alias("_alpha061_adv180"),
    );
    let data = data.with_column(
        op::correlation(col("vwap"), col("_alpha061_adv180"), 17.9282)?
            .over(security())?
            .alias("_alpha061_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha061_correlation"))
            .over([col("date")])?
            .alias("_alpha061_correlation_rank"),
    );
    let condition = col("_alpha061_vwap_rank").lt(col("_alpha061_correlation_rank"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha061"))
}

/// Alpha101 — Alpha#62。
///
/// 公式：(rank(correlation(vwap, sum(adv20, 22.4101), 9.91009))
///        < rank(((rank(open) + rank(open))
///                < (rank(((high + low) / 2)) + rank(high))))) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、volume、open、high、low。
/// adv20 为成交量 20 日均值；小数周期向下取整为 22 日和 9 日。
/// 保留公式中对布尔比较再次做 rank 的结构；条件成立返回 -1，否则返回 0。
/// 至少需要 49 行数据；任一比较输入缺失时结果为空。
pub(super) fn alpha062(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "volume", "open", "high", "low"]);
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha062_adv20"),
    );
    let data = data.with_column(
        op::sum(col("_alpha062_adv20"), 22.4101)?
            .over(security())?
            .alias("_alpha062_adv20_sum"),
    );
    let data = data.with_column(
        op::correlation(col("vwap"), col("_alpha062_adv20_sum"), 9.91009)?
            .over(security())?
            .alias("_alpha062_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha062_correlation"))
            .over([col("date")])?
            .alias("_alpha062_correlation_rank"),
    );
    let data = data.with_column(
        op::rank(col("open"))
            .over([col("date")])?
            .alias("_alpha062_open_rank"),
    );
    let data = data.with_column(
        op::rank((col("high") + col("low")) / lit(2.0))
            .over([col("date")])?
            .alias("_alpha062_mid_rank"),
    );
    let data = data.with_column(
        op::rank(col("high"))
            .over([col("date")])?
            .alias("_alpha062_high_rank"),
    );
    let inner_condition =
        (col("_alpha062_open_rank") + col("_alpha062_open_rank"))
            .lt(col("_alpha062_mid_rank") + col("_alpha062_high_rank"));
    let data = data.with_column(
        op::rank(inner_condition)
            .over([col("date")])?
            .alias("_alpha062_inner_rank"),
    );
    let condition = col("_alpha062_correlation_rank").lt(col("_alpha062_inner_rank"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(-1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha062"))
}

/// Alpha101 — Alpha#63。
///
/// 公式：(rank(decay_linear(delta(
///           IndNeutralize(close, IndClass.industry), 2.25164), 8.22237))
///        - rank(decay_linear(correlation(
///           ((vwap * 0.318108) + (open * (1 - 0.318108))),
///           sum(adv180, 37.2467), 13.557), 12.2883))) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、vwap、open、volume、industry_l1。
/// industry 使用一级行业 industry_l1；adv180 为成交量 180 日均值。
/// 第一项为中性化收盘价的二日变化及八日衰减截面排名；
/// 第二项为加权价与 adv180 三十七日和的相关、衰减及截面排名，相减后取负。
/// 小数周期向下取整；至少需要 239 行数据，默认两个月预热不足。
pub(super) fn alpha063(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "vwap", "open", "volume", "industry_l1"]);
    let data = data.with_column(
        op::indneutralize(col("close"), &[col("date"), col("industry_l1")])?
            .alias("_alpha063_neutralized_close"),
    );
    let data = data.with_column(
        op::delta(col("_alpha063_neutralized_close"), 2.25164)?
            .over(security())?
            .alias("_alpha063_close_delta"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha063_close_delta"), 8.22237)?
            .over(security())?
            .alias("_alpha063_close_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha063_close_decay"))
            .over([col("date")])?
            .alias("_alpha063_close_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 180.0)?
            .over(security())?
            .alias("_alpha063_adv180"),
    );
    let data = data.with_column(
        op::sum(col("_alpha063_adv180"), 37.2467)?
            .over(security())?
            .alias("_alpha063_adv180_sum"),
    );
    let data = data.with_column(
        ((col("vwap") * lit(0.318108)) + (col("open") * (lit(1.0) - lit(0.318108))))
            .alias("_alpha063_weighted_price"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha063_weighted_price"),
            col("_alpha063_adv180_sum"),
            13.557,
        )?
        .over(security())?
        .alias("_alpha063_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha063_correlation"), 12.2883)?
            .over(security())?
            .alias("_alpha063_correlation_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha063_correlation_decay"))
            .over([col("date")])?
            .alias("_alpha063_correlation_rank"),
    );
    let expression = lit(-1.0) * (col("_alpha063_close_rank") - col("_alpha063_correlation_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha063"))
}

/// Alpha101 — Alpha#64。
///
/// 公式：(rank(correlation(
///           sum(((open * 0.178404) + (low * (1 - 0.178404))), 12.7054),
///           sum(adv120, 12.7054), 16.6208))
///        < rank(delta(((((high + low) / 2) * 0.178404)
///                      + (vwap * (1 - 0.178404))), 3.69741))) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、low、high、vwap、volume。
/// adv120 为成交量 120 日均值；小数周期向下取整为 12、12、16 日和 3 日。
/// 左侧条件成立返回 -1，否则返回 0；至少需要 146 行数据，默认两个月预热不足。
pub(super) fn alpha064(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "low", "high", "vwap", "volume"]);
    let data = data.with_column(
        ((col("open") * lit(0.178404)) + (col("low") * (lit(1.0) - lit(0.178404))))
            .alias("_alpha064_weighted_open_low"),
    );
    let data = data.with_column(
        op::sum(col("_alpha064_weighted_open_low"), 12.7054)?
            .over(security())?
            .alias("_alpha064_weighted_sum"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 120.0)?
            .over(security())?
            .alias("_alpha064_adv120"),
    );
    let data = data.with_column(
        op::sum(col("_alpha064_adv120"), 12.7054)?
            .over(security())?
            .alias("_alpha064_adv120_sum"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha064_weighted_sum"),
            col("_alpha064_adv120_sum"),
            16.6208,
        )?
        .over(security())?
        .alias("_alpha064_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha064_correlation"))
            .over([col("date")])?
            .alias("_alpha064_correlation_rank"),
    );
    let data = data.with_column(
        ((((col("high") + col("low")) / lit(2.0)) * lit(0.178404))
            + (col("vwap") * (lit(1.0) - lit(0.178404))))
        .alias("_alpha064_weighted_mid_vwap"),
    );
    let data = data.with_column(
        op::delta(col("_alpha064_weighted_mid_vwap"), 3.69741)?
            .over(security())?
            .alias("_alpha064_weighted_delta"),
    );
    let data = data.with_column(
        op::rank(col("_alpha064_weighted_delta"))
            .over([col("date")])?
            .alias("_alpha064_delta_rank"),
    );
    let condition = col("_alpha064_correlation_rank").lt(col("_alpha064_delta_rank"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(-1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha064"))
}

/// Alpha101 — Alpha#65。
///
/// 公式：(rank(correlation(
///           ((open * 0.00817205) + (vwap * (1 - 0.00817205))),
///           sum(adv60, 8.6911), 6.40374))
///        < rank((open - ts_min(open, 13.635)))) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、vwap、volume。
/// adv60 为成交量 60 日均值；小数周期向下取整为 8、6、13 日。
/// 条件成立返回 -1，否则返回 0；至少需要 72 行数据。
pub(super) fn alpha065(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "vwap", "volume"]);
    let data = data.with_column(
        ((col("open") * lit(0.00817205)) + (col("vwap") * (lit(1.0) - lit(0.00817205))))
            .alias("_alpha065_weighted_price"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 60.0)?
            .over(security())?
            .alias("_alpha065_adv60"),
    );
    let data = data.with_column(
        op::sum(col("_alpha065_adv60"), 8.6911)?
            .over(security())?
            .alias("_alpha065_adv60_sum"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha065_weighted_price"),
            col("_alpha065_adv60_sum"),
            6.40374,
        )?
        .over(security())?
        .alias("_alpha065_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha065_correlation"))
            .over([col("date")])?
            .alias("_alpha065_correlation_rank"),
    );
    let data = data.with_column(
        op::ts_min(col("open"), 13.635)?
            .over(security())?
            .alias("_alpha065_open_min"),
    );
    let data = data.with_column(
        op::rank(col("open") - col("_alpha065_open_min"))
            .over([col("date")])?
            .alias("_alpha065_open_rank"),
    );
    let condition = col("_alpha065_correlation_rank").lt(col("_alpha065_open_rank"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(-1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha065"))
}

/// Alpha101 — Alpha#66。
///
/// 公式：(rank(decay_linear(delta(vwap, 3.51013), 7.23052))
///        + Ts_Rank(decay_linear(((((low * 0.96633) + (low * (1 - 0.96633))) - vwap)
///                                / (open - ((high + low) / 2))), 11.4157), 6.72611)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、low、high、open。
/// 第一项为 vwap 三日变化、七日线性衰减及截面排名；
/// 第二项为保留线性组合的区间偏离比值，取十一日衰减和六日时序名次。
/// 小数周期向下取整，两项相加后取负；至少需要 16 行数据。
pub(super) fn alpha066(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "low", "high", "open"]);
    let data = data.with_column(
        op::delta(col("vwap"), 3.51013)?
            .over(security())?
            .alias("_alpha066_vwap_delta"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha066_vwap_delta"), 7.23052)?
            .over(security())?
            .alias("_alpha066_vwap_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha066_vwap_decay"))
            .over([col("date")])?
            .alias("_alpha066_vwap_rank"),
    );
    let data = data.with_column(
        ((((col("low") * lit(0.96633)) + (col("low") * (lit(1.0) - lit(0.96633)))) - col("vwap"))
            / (col("open") - ((col("high") + col("low")) / lit(2.0))))
        .alias("_alpha066_ratio"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha066_ratio"), 11.4157)?
            .over(security())?
            .alias("_alpha066_ratio_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha066_ratio_decay"), 6.72611)?
            .over(security())?
            .alias("_alpha066_ratio_rank"),
    );
    let expression = lit(-1.0) * (col("_alpha066_vwap_rank") + col("_alpha066_ratio_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha066"))
}

/// Alpha101 — Alpha#67。
///
/// 公式：(rank((high - ts_min(high, 2.14593)))
///        ^ rank(correlation(IndNeutralize(vwap, IndClass.sector),
///                            IndNeutralize(adv20, IndClass.subindustry), 6.02936))) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、vwap、volume、industry_l1、industry_l2。
/// sector 使用一级行业 industry_l1，subindustry 使用二级行业 industry_l2。
/// adv20 为成交量 20 日均值；小数周期向下取整为 2 日和 6 日。
/// 两个截面排名按幂次组合后取负；至少需要 25 行数据。
pub(super) fn alpha067(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(
        data,
        &["high", "vwap", "volume", "industry_l1", "industry_l2"],
    );
    let data = data.with_column(
        op::ts_min(col("high"), 2.14593)?
            .over(security())?
            .alias("_alpha067_high_min"),
    );
    let data = data.with_column(
        op::rank(col("high") - col("_alpha067_high_min"))
            .over([col("date")])?
            .alias("_alpha067_high_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha067_adv20"),
    );
    let data = data.with_column(
        op::indneutralize(col("vwap"), &[col("date"), col("industry_l1")])?
            .alias("_alpha067_neutralized_vwap"),
    );
    let data = data.with_column(
        op::indneutralize(col("_alpha067_adv20"), &[col("date"), col("industry_l2")])?
            .alias("_alpha067_neutralized_adv20"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha067_neutralized_vwap"),
            col("_alpha067_neutralized_adv20"),
            6.02936,
        )?
        .over(security())?
        .alias("_alpha067_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha067_correlation"))
            .over([col("date")])?
            .alias("_alpha067_correlation_rank"),
    );
    let expression = lit(-1.0) * col("_alpha067_high_rank").pow(col("_alpha067_correlation_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha067"))
}

/// Alpha101 — Alpha#68。
///
/// 公式：(Ts_Rank(correlation(rank(high), rank(adv15), 8.91644), 13.9333)
///        < rank(delta(((close * 0.518371) + (low * (1 - 0.518371))), 1.06157))) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、volume、close、low。
/// adv15 为成交量 15 日均值；小数周期向下取整为 8、13、1 日。
/// 条件成立返回 -1，否则返回 0；至少需要 34 行数据。
pub(super) fn alpha068(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "volume", "close", "low"]);
    let data = data.with_column(
        op::ts_mean(col("volume"), 15.0)?
            .over(security())?
            .alias("_alpha068_adv15"),
    );
    let data = data.with_column(
        op::rank(col("high"))
            .over([col("date")])?
            .alias("_alpha068_high_rank"),
    );
    let data = data.with_column(
        op::rank(col("_alpha068_adv15"))
            .over([col("date")])?
            .alias("_alpha068_adv15_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha068_high_rank"),
            col("_alpha068_adv15_rank"),
            8.91644,
        )?
        .over(security())?
        .alias("_alpha068_correlation"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha068_correlation"), 13.9333)?
            .over(security())?
            .alias("_alpha068_correlation_rank"),
    );
    let data = data.with_column(
        ((col("close") * lit(0.518371)) + (col("low") * (lit(1.0) - lit(0.518371))))
            .alias("_alpha068_weighted_price"),
    );
    let data = data.with_column(
        op::delta(col("_alpha068_weighted_price"), 1.06157)?
            .over(security())?
            .alias("_alpha068_weighted_delta"),
    );
    let data = data.with_column(
        op::rank(col("_alpha068_weighted_delta"))
            .over([col("date")])?
            .alias("_alpha068_delta_rank"),
    );
    let condition = col("_alpha068_correlation_rank").lt(col("_alpha068_delta_rank"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(-1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha068"))
}

/// Alpha101 — Alpha#69。
///
/// 公式：(rank(ts_max(delta(IndNeutralize(vwap, IndClass.industry), 2.72412), 4.79344))
///        ^ Ts_Rank(correlation(((close * 0.490655) + (vwap * (1 - 0.490655))),
///                              adv20, 4.92416), 9.0615)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、close、volume、industry_l1。
/// industry 使用一级行业 industry_l1；adv20 为成交量 20 日均值。
/// 小数周期向下取整为 2、4、4、9 日；排名幂次组合后取负，至少需要 31 行数据。
pub(super) fn alpha069(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "close", "volume", "industry_l1"]);
    let data = data.with_column(
        op::indneutralize(col("vwap"), &[col("date"), col("industry_l1")])?
            .alias("_alpha069_neutralized_vwap"),
    );
    let data = data.with_column(
        op::delta(col("_alpha069_neutralized_vwap"), 2.72412)?
            .over(security())?
            .alias("_alpha069_vwap_delta"),
    );
    let data = data.with_column(
        op::ts_max(col("_alpha069_vwap_delta"), 4.79344)?
            .over(security())?
            .alias("_alpha069_delta_max"),
    );
    let data = data.with_column(
        op::rank(col("_alpha069_delta_max"))
            .over([col("date")])?
            .alias("_alpha069_delta_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha069_adv20"),
    );
    let data = data.with_column(
        ((col("close") * lit(0.490655)) + (col("vwap") * (lit(1.0) - lit(0.490655))))
            .alias("_alpha069_weighted_price"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha069_weighted_price"),
            col("_alpha069_adv20"),
            4.92416,
        )?
        .over(security())?
        .alias("_alpha069_correlation"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha069_correlation"), 9.0615)?
            .over(security())?
            .alias("_alpha069_correlation_rank"),
    );
    let expression = lit(-1.0) * col("_alpha069_delta_rank").pow(col("_alpha069_correlation_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha069"))
}

/// Alpha101 — Alpha#70。
///
/// 公式：(rank(delta(vwap, 1.29456))
///        ^ Ts_Rank(correlation(IndNeutralize(close, IndClass.industry), adv50, 17.8256),
///                  17.9171)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、close、volume、industry_l1。
/// industry 使用一级行业 industry_l1；adv50 为成交量 50 日均值。
/// 小数周期向下取整为 1、17、17 日；排名幂次组合后取负，至少需要 82 行数据。
pub(super) fn alpha070(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "close", "volume", "industry_l1"]);
    let data = data.with_column(
        op::delta(col("vwap"), 1.29456)?
            .over(security())?
            .alias("_alpha070_vwap_delta"),
    );
    let data = data.with_column(
        op::rank(col("_alpha070_vwap_delta"))
            .over([col("date")])?
            .alias("_alpha070_vwap_rank"),
    );
    let data = data.with_column(
        op::indneutralize(col("close"), &[col("date"), col("industry_l1")])?
            .alias("_alpha070_neutralized_close"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 50.0)?
            .over(security())?
            .alias("_alpha070_adv50"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha070_neutralized_close"),
            col("_alpha070_adv50"),
            17.8256,
        )?
        .over(security())?
        .alias("_alpha070_correlation"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha070_correlation"), 17.9171)?
            .over(security())?
            .alias("_alpha070_correlation_rank"),
    );
    let expression = lit(-1.0) * col("_alpha070_vwap_rank").pow(col("_alpha070_correlation_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha070"))
}

/// Alpha101 — Alpha#71。
///
/// 公式：max(Ts_Rank(decay_linear(correlation(
///           Ts_Rank(close, 3.43976), Ts_Rank(adv180, 12.0647), 18.0175), 4.20501), 15.6948),
///         Ts_Rank(decay_linear((rank(((low + open) - (vwap + vwap)))^2), 16.4662), 4.4388))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume、low、open、vwap。
/// adv180 为成交量 180 日均值；第一项嵌套三层时序名次、相关、衰减与名次。
/// 第二项对 (low + open - 2 * vwap) 的截面排名平方后衰减并取时序名次。
/// 小数周期向下取整；两项取逐行最大值，至少需要 225 行数据，默认两个月预热不足。
pub(super) fn alpha071(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume", "low", "open", "vwap"]);
    let data = data.with_column(
        op::ts_mean(col("volume"), 180.0)?
            .over(security())?
            .alias("_alpha071_adv180"),
    );
    let data = data.with_column(
        op::ts_rank(col("close"), 3.43976)?
            .over(security())?
            .alias("_alpha071_close_rank"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha071_adv180"), 12.0647)?
            .over(security())?
            .alias("_alpha071_adv180_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha071_close_rank"),
            col("_alpha071_adv180_rank"),
            18.0175,
        )?
        .over(security())?
        .alias("_alpha071_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha071_correlation"), 4.20501)?
            .over(security())?
            .alias("_alpha071_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha071_decay"), 15.6948)?
            .over(security())?
            .alias("_alpha071_left"),
    );
    let data = data.with_column(
        op::rank((col("low") + col("open")) - (col("vwap") + col("vwap")))
            .over([col("date")])?
            .alias("_alpha071_spread_rank"),
    );
    let data = data.with_column(
        col("_alpha071_spread_rank")
            .pow(lit(2.0))
            .alias("_alpha071_spread_rank_squared"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha071_spread_rank_squared"), 16.4662)?
            .over(security())?
            .alias("_alpha071_spread_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha071_spread_decay"), 4.4388)?
            .over(security())?
            .alias("_alpha071_right"),
    );
    let expression = when(
        col("_alpha071_left")
            .is_not_null()
            .and(col("_alpha071_right").is_not_null()),
    )
    .then(
        when(col("_alpha071_left").gt(col("_alpha071_right")))
            .then(col("_alpha071_left"))
            .otherwise(col("_alpha071_right")),
    )
    .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha071"))
}

/// Alpha101 — Alpha#72。
///
/// 公式：rank(decay_linear(correlation(((high + low) / 2), adv40, 8.93345), 10.1519))
///       / rank(decay_linear(correlation(
///           Ts_Rank(vwap, 3.72469), Ts_Rank(volume, 18.5188), 6.86671), 2.95011))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、low、vwap、volume。
/// adv40 为成交量 40 日均值；分子为中间价与 adv40 的相关衰减排名，
/// 分母为 vwap 与成交量时序名次的相关衰减排名；小数周期向下取整。
/// 至少需要 56 行数据；分母为零或任一窗口不完整时结果为空。
pub(super) fn alpha072(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "low", "vwap", "volume"]);
    let data = data.with_column(
        op::ts_mean(col("volume"), 40.0)?
            .over(security())?
            .alias("_alpha072_adv40"),
    );
    let data = data.with_column(
        op::correlation(
            (col("high") + col("low")) / lit(2.0),
            col("_alpha072_adv40"),
            8.93345,
        )?
        .over(security())?
        .alias("_alpha072_numerator_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha072_numerator_correlation"), 10.1519)?
            .over(security())?
            .alias("_alpha072_numerator_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha072_numerator_decay"))
            .over([col("date")])?
            .alias("_alpha072_numerator_rank"),
    );
    let data = data.with_column(
        op::ts_rank(col("vwap"), 3.72469)?
            .over(security())?
            .alias("_alpha072_vwap_rank"),
    );
    let data = data.with_column(
        op::ts_rank(col("volume"), 18.5188)?
            .over(security())?
            .alias("_alpha072_volume_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha072_vwap_rank"),
            col("_alpha072_volume_rank"),
            6.86671,
        )?
        .over(security())?
        .alias("_alpha072_denominator_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha072_denominator_correlation"), 2.95011)?
            .over(security())?
            .alias("_alpha072_denominator_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha072_denominator_decay"))
            .over([col("date")])?
            .alias("_alpha072_denominator_rank"),
    );
    let expression = col("_alpha072_numerator_rank") / col("_alpha072_denominator_rank");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha072"))
}

/// Alpha101 — Alpha#73。
///
/// 公式：max(rank(decay_linear(delta(vwap, 4.72775), 2.91864)),
///           Ts_Rank(decay_linear(((delta(((open * 0.147155) + (low * (1 - 0.147155))),
///                                           2.03608)
///                                  / ((open * 0.147155) + (low * (1 - 0.147155)))) * -1),
///                                3.33829), 16.7411)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、open、low。
/// 第一项为 vwap 变化衰减后的截面排名；第二项为开低加权价的变化率反向序列，
/// 经衰减后取时序名次；小数周期向下取整，两项取逐行最大值后取负。
/// 至少需要 20 行数据；加权价为零导致的非有限结果返回 null。
pub(super) fn alpha073(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "open", "low"]);
    let data = data.with_column(
        op::delta(col("vwap"), 4.72775)?
            .over(security())?
            .alias("_alpha073_vwap_delta"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha073_vwap_delta"), 2.91864)?
            .over(security())?
            .alias("_alpha073_vwap_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha073_vwap_decay"))
            .over([col("date")])?
            .alias("_alpha073_left"),
    );
    let data = data.with_column(
        ((col("open") * lit(0.147155)) + (col("low") * (lit(1.0) - lit(0.147155))))
            .alias("_alpha073_weighted_price"),
    );
    let data = data.with_column(
        op::delta(col("_alpha073_weighted_price"), 2.03608)?
            .over(security())?
            .alias("_alpha073_weighted_delta"),
    );
    let data = data.with_column(
        (lit(-1.0) * (col("_alpha073_weighted_delta") / col("_alpha073_weighted_price")))
            .alias("_alpha073_weighted_change"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha073_weighted_change"), 3.33829)?
            .over(security())?
            .alias("_alpha073_weighted_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha073_weighted_decay"), 16.7411)?
            .over(security())?
            .alias("_alpha073_right"),
    );
    let expression = when(
        col("_alpha073_left")
            .is_not_null()
            .and(col("_alpha073_right").is_not_null()),
    )
    .then(
        when(col("_alpha073_left").gt(col("_alpha073_right")))
            .then(col("_alpha073_left"))
            .otherwise(col("_alpha073_right")),
    )
    .otherwise(lit(NULL));
    let expression = lit(-1.0) * expression;
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha073"))
}

/// Alpha101 — Alpha#74。
///
/// 公式：(rank(correlation(close, sum(adv30, 37.4843), 15.1365))
///        < rank(correlation(rank(((high * 0.0261661) + (vwap * (1 - 0.0261661)))),
///                           rank(volume), 11.4791))) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume、high、vwap。
/// adv30 为成交量 30 日均值；小数周期向下取整为 37、15、11 日。
/// 条件成立返回 -1，否则返回 0；至少需要 80 行数据。
pub(super) fn alpha074(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume", "high", "vwap"]);
    let data = data.with_column(
        op::ts_mean(col("volume"), 30.0)?
            .over(security())?
            .alias("_alpha074_adv30"),
    );
    let data = data.with_column(
        op::sum(col("_alpha074_adv30"), 37.4843)?
            .over(security())?
            .alias("_alpha074_adv30_sum"),
    );
    let data = data.with_column(
        op::correlation(col("close"), col("_alpha074_adv30_sum"), 15.1365)?
            .over(security())?
            .alias("_alpha074_left_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha074_left_correlation"))
            .over([col("date")])?
            .alias("_alpha074_left_rank"),
    );
    let data = data.with_column(
        ((col("high") * lit(0.0261661)) + (col("vwap") * (lit(1.0) - lit(0.0261661))))
            .alias("_alpha074_weighted_price"),
    );
    let data = data.with_column(
        op::rank(col("_alpha074_weighted_price"))
            .over([col("date")])?
            .alias("_alpha074_weighted_rank"),
    );
    let data = data.with_column(
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha074_volume_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha074_weighted_rank"),
            col("_alpha074_volume_rank"),
            11.4791,
        )?
        .over(security())?
        .alias("_alpha074_right_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha074_right_correlation"))
            .over([col("date")])?
            .alias("_alpha074_right_rank"),
    );
    let condition = col("_alpha074_left_rank").lt(col("_alpha074_right_rank"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(-1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha074"))
}

/// Alpha101 — Alpha#75。
///
/// 公式：rank(correlation(vwap, volume, 4.24304))
///       < rank(correlation(rank(low), rank(adv50), 12.4413))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、volume、low。
/// adv50 为成交量 50 日均值；小数周期向下取整为 4 日和 12 日。
/// 左侧排名小于右侧排名时取 1，否则取 0；至少需要 61 行数据。
pub(super) fn alpha075(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "volume", "low"]);
    let data = data.with_column(
        op::correlation(col("vwap"), col("volume"), 4.24304)?
            .over(security())?
            .alias("_alpha075_left_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha075_left_correlation"))
            .over([col("date")])?
            .alias("_alpha075_left_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 50.0)?
            .over(security())?
            .alias("_alpha075_adv50"),
    );
    let data = data.with_column(
        op::rank(col("low"))
            .over([col("date")])?
            .alias("_alpha075_low_rank"),
    );
    let data = data.with_column(
        op::rank(col("_alpha075_adv50"))
            .over([col("date")])?
            .alias("_alpha075_adv50_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha075_low_rank"),
            col("_alpha075_adv50_rank"),
            12.4413,
        )?
        .over(security())?
        .alias("_alpha075_right_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha075_right_correlation"))
            .over([col("date")])?
            .alias("_alpha075_right_rank"),
    );
    let condition = col("_alpha075_left_rank").lt(col("_alpha075_right_rank"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha075"))
}

/// Alpha101 — Alpha#76。
///
/// 公式：max(rank(decay_linear(delta(vwap, 1.24383), 11.8259)),
///           Ts_Rank(decay_linear(Ts_Rank(correlation(
///             IndNeutralize(low, IndClass.sector), adv81, 8.14941), 19.569),
///             17.1543), 19.383)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、low、volume、industry_l1。
/// sector 使用一级行业 industry_l1；adv81 为成交量 81 日均值。
/// 小数周期向下取整为 1、11、8、19、17、19 日；两项取逐行最大值后取负。
/// 至少需要 140 行数据，默认两个月预热不足。
pub(super) fn alpha076(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "low", "volume", "industry_l1"]);
    let data = data.with_column(
        op::delta(col("vwap"), 1.24383)?
            .over(security())?
            .alias("_alpha076_vwap_delta"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha076_vwap_delta"), 11.8259)?
            .over(security())?
            .alias("_alpha076_vwap_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha076_vwap_decay"))
            .over([col("date")])?
            .alias("_alpha076_left"),
    );
    let data = data.with_column(
        op::indneutralize(col("low"), &[col("date"), col("industry_l1")])?
            .alias("_alpha076_neutralized_low"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 81.0)?
            .over(security())?
            .alias("_alpha076_adv81"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha076_neutralized_low"),
            col("_alpha076_adv81"),
            8.14941,
        )?
        .over(security())?
        .alias("_alpha076_correlation"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha076_correlation"), 19.569)?
            .over(security())?
            .alias("_alpha076_correlation_rank"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha076_correlation_rank"), 17.1543)?
            .over(security())?
            .alias("_alpha076_correlation_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha076_correlation_decay"), 19.383)?
            .over(security())?
            .alias("_alpha076_right"),
    );
    let expression = when(
        col("_alpha076_left")
            .is_not_null()
            .and(col("_alpha076_right").is_not_null()),
    )
    .then(
        when(col("_alpha076_left").gt(col("_alpha076_right")))
            .then(col("_alpha076_left"))
            .otherwise(col("_alpha076_right")),
    )
    .otherwise(lit(NULL));
    let expression = lit(-1.0) * expression;
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha076"))
}

/// Alpha101 — Alpha#77。
///
/// 公式：min(rank(decay_linear(((((high + low) / 2) + high) - (vwap + high)), 20.0451)),
///           rank(decay_linear(correlation(((high + low) / 2), adv40, 3.1614), 5.64125)))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、low、vwap、volume。
/// adv40 为成交量 40 日均值；第一项为保留原式的价格差二十日衰减截面排名，
/// 第二项为中间价与 adv40 的相关衰减截面排名；小数周期向下取整。
/// 两项取逐行最小值，至少需要 46 行数据。
pub(super) fn alpha077(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "low", "vwap", "volume"]);
    let data = data.with_column(
        ((((col("high") + col("low")) / lit(2.0)) + col("high")) - (col("vwap") + col("high")))
            .alias("_alpha077_price_spread"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha077_price_spread"), 20.0451)?
            .over(security())?
            .alias("_alpha077_price_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha077_price_decay"))
            .over([col("date")])?
            .alias("_alpha077_left"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 40.0)?
            .over(security())?
            .alias("_alpha077_adv40"),
    );
    let data = data.with_column(
        op::correlation(
            (col("high") + col("low")) / lit(2.0),
            col("_alpha077_adv40"),
            3.1614,
        )?
        .over(security())?
        .alias("_alpha077_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha077_correlation"), 5.64125)?
            .over(security())?
            .alias("_alpha077_correlation_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha077_correlation_decay"))
            .over([col("date")])?
            .alias("_alpha077_right"),
    );
    let expression = when(
        col("_alpha077_left")
            .is_not_null()
            .and(col("_alpha077_right").is_not_null()),
    )
    .then(
        when(col("_alpha077_left").lt(col("_alpha077_right")))
            .then(col("_alpha077_left"))
            .otherwise(col("_alpha077_right")),
    )
    .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha077"))
}

/// Alpha101 — Alpha#78。
///
/// 公式：(rank(correlation(sum(((low * 0.352233) + (vwap * (1 - 0.352233))), 19.7428),
///                        sum(adv40, 19.7428), 6.83313))
///        ^ rank(correlation(rank(vwap), rank(volume), 5.77492)))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、low、vwap、volume。
/// adv40 为成交量 40 日均值；小数周期向下取整为 19、19、6、5 日。
/// 两个截面排名按幂次组合；至少需要 63 行数据。
pub(super) fn alpha078(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["low", "vwap", "volume"]);
    let data = data.with_column(
        ((col("low") * lit(0.352233)) + (col("vwap") * (lit(1.0) - lit(0.352233))))
            .alias("_alpha078_weighted_price"),
    );
    let data = data.with_column(
        op::sum(col("_alpha078_weighted_price"), 19.7428)?
            .over(security())?
            .alias("_alpha078_weighted_sum"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 40.0)?
            .over(security())?
            .alias("_alpha078_adv40"),
    );
    let data = data.with_column(
        op::sum(col("_alpha078_adv40"), 19.7428)?
            .over(security())?
            .alias("_alpha078_adv40_sum"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha078_weighted_sum"),
            col("_alpha078_adv40_sum"),
            6.83313,
        )?
        .over(security())?
        .alias("_alpha078_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha078_correlation"))
            .over([col("date")])?
            .alias("_alpha078_correlation_rank"),
    );
    let data = data.with_column(
        op::rank(col("vwap"))
            .over([col("date")])?
            .alias("_alpha078_vwap_rank"),
    );
    let data = data.with_column(
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha078_volume_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha078_vwap_rank"),
            col("_alpha078_volume_rank"),
            5.77492,
        )?
        .over(security())?
        .alias("_alpha078_volume_vwap_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha078_volume_vwap_correlation"))
            .over([col("date")])?
            .alias("_alpha078_volume_vwap_rank"),
    );
    let expression = col("_alpha078_correlation_rank").pow(col("_alpha078_volume_vwap_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha078"))
}

/// Alpha101 — Alpha#79。
///
/// 公式：(rank(delta(IndNeutralize(((close * 0.60733) + (open * (1 - 0.60733))),
///                                IndClass.sector), 1.23438))
///        < rank(correlation(Ts_Rank(vwap, 3.60973), Ts_Rank(adv150, 9.18637), 14.6644)))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、open、vwap、volume、industry_l1。
/// sector 使用一级行业 industry_l1；adv150 为成交量 150 日均值。
/// 小数周期向下取整为 1、3、9、14 日；条件成立返回 1，否则返回 0。
/// 至少需要 171 行数据，默认两个月预热不足。
pub(super) fn alpha079(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "open", "vwap", "volume", "industry_l1"]);
    let data = data.with_column(
        ((col("close") * lit(0.60733)) + (col("open") * (lit(1.0) - lit(0.60733))))
            .alias("_alpha079_weighted_price"),
    );
    let data = data.with_column(
        op::indneutralize(
            col("_alpha079_weighted_price"),
            &[col("date"), col("industry_l1")],
        )?
        .alias("_alpha079_neutralized_price"),
    );
    let data = data.with_column(
        op::delta(col("_alpha079_neutralized_price"), 1.23438)?
            .over(security())?
            .alias("_alpha079_price_delta"),
    );
    let data = data.with_column(
        op::rank(col("_alpha079_price_delta"))
            .over([col("date")])?
            .alias("_alpha079_price_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 150.0)?
            .over(security())?
            .alias("_alpha079_adv150"),
    );
    let data = data.with_column(
        op::ts_rank(col("vwap"), 3.60973)?
            .over(security())?
            .alias("_alpha079_vwap_rank"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha079_adv150"), 9.18637)?
            .over(security())?
            .alias("_alpha079_adv150_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha079_vwap_rank"),
            col("_alpha079_adv150_rank"),
            14.6644,
        )?
        .over(security())?
        .alias("_alpha079_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha079_correlation"))
            .over([col("date")])?
            .alias("_alpha079_correlation_rank"),
    );
    let condition = col("_alpha079_price_rank").lt(col("_alpha079_correlation_rank"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha079"))
}

/// Alpha101 — Alpha#80。
///
/// 公式：(rank(Sign(delta(
///           IndNeutralize(((open * 0.868128) + (high * (1 - 0.868128))),
///                         IndClass.industry), 4.04545)))
///        ^ Ts_Rank(correlation(high, adv10, 5.11456), 5.53756)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、high、volume、industry_l1。
/// industry 使用一级行业 industry_l1；adv10 为成交量 10 日均值。
/// 小数周期向下取整为 4、5、5 日；排名幂次组合后取负，至少需要 18 行数据。
pub(super) fn alpha080(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "high", "volume", "industry_l1"]);
    let data = data.with_column(
        ((col("open") * lit(0.868128)) + (col("high") * (lit(1.0) - lit(0.868128))))
            .alias("_alpha080_weighted_price"),
    );
    let data = data.with_column(
        op::indneutralize(
            col("_alpha080_weighted_price"),
            &[col("date"), col("industry_l1")],
        )?
        .alias("_alpha080_neutralized_price"),
    );
    let data = data.with_column(
        op::delta(col("_alpha080_neutralized_price"), 4.04545)?
            .over(security())?
            .alias("_alpha080_price_delta"),
    );
    let data = data.with_column(
        op::rank(col("_alpha080_price_delta").sign())
            .over([col("date")])?
            .alias("_alpha080_price_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 10.0)?
            .over(security())?
            .alias("_alpha080_adv10"),
    );
    let data = data.with_column(
        op::correlation(col("high"), col("_alpha080_adv10"), 5.11456)?
            .over(security())?
            .alias("_alpha080_correlation"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha080_correlation"), 5.53756)?
            .over(security())?
            .alias("_alpha080_correlation_rank"),
    );
    let expression = lit(-1.0) * col("_alpha080_price_rank").pow(col("_alpha080_correlation_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha080"))
}

/// Alpha101 — Alpha#81。
///
/// 公式：(rank(Log(product(rank((rank(correlation(
///           vwap, sum(adv10, 49.6054), 8.47743))^4)), 14.9655)))
///        < rank(correlation(rank(vwap), rank(volume), 5.07914))) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、volume。
/// adv10 为成交量 10 日均值；小数周期向下取整为 49、8、14、5 日。
/// log 为自然对数；左侧包含相关排名四次方、再次排名及连乘。条件成立返回 -1，否则返回 0。
/// 至少需要 78 行数据；窗口不完整或乘积非正导致的非有限结果返回 null。
pub(super) fn alpha081(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "volume"]);
    let data = data.with_column(
        op::ts_mean(col("volume"), 10.0)?
            .over(security())?
            .alias("_alpha081_adv10"),
    );
    let data = data.with_column(
        op::sum(col("_alpha081_adv10"), 49.6054)?
            .over(security())?
            .alias("_alpha081_adv10_sum"),
    );
    let data = data.with_column(
        op::correlation(col("vwap"), col("_alpha081_adv10_sum"), 8.47743)?
            .over(security())?
            .alias("_alpha081_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha081_correlation"))
            .over([col("date")])?
            .alias("_alpha081_correlation_rank"),
    );
    let data = data.with_column(
        col("_alpha081_correlation_rank")
            .pow(lit(4.0))
            .alias("_alpha081_correlation_rank_power"),
    );
    let data = data.with_column(
        op::rank(col("_alpha081_correlation_rank_power"))
            .over([col("date")])?
            .alias("_alpha081_nested_rank"),
    );
    let data = data.with_column(
        op::product(col("_alpha081_nested_rank"), 14.9655)?
            .over(security())?
            .alias("_alpha081_product"),
    );
    let data = data.with_column(
        col("_alpha081_product")
            .log(lit(std::f64::consts::E))
            .alias("_alpha081_product_log"),
    );
    let data = data.with_column(
        op::rank(col("_alpha081_product_log"))
            .over([col("date")])?
            .alias("_alpha081_left_rank"),
    );
    let data = data.with_column(
        op::rank(col("vwap"))
            .over([col("date")])?
            .alias("_alpha081_vwap_rank"),
    );
    let data = data.with_column(
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha081_volume_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha081_vwap_rank"),
            col("_alpha081_volume_rank"),
            5.07914,
        )?
        .over(security())?
        .alias("_alpha081_volume_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha081_volume_correlation"))
            .over([col("date")])?
            .alias("_alpha081_right_rank"),
    );
    let condition = col("_alpha081_left_rank").lt(col("_alpha081_right_rank"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(-1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha081"))
}

/// Alpha101 — Alpha#82。
///
/// 公式：(min(rank(decay_linear(delta(open, 1.46063), 14.8717)),
///             Ts_Rank(decay_linear(correlation(
///               IndNeutralize(volume, IndClass.sector),
///               ((open * 0.634196) + (open * (1 - 0.634196))),
///               17.4842), 6.92131), 13.4283)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、volume、industry_l1。
/// sector 使用一级行业 industry_l1；小数周期向下取整为 1、14、17、6、13 日。
/// 两项取逐行最小值后取负；至少需要 34 行数据。
pub(super) fn alpha082(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "volume", "industry_l1"]);
    let data = data.with_column(
        op::delta(col("open"), 1.46063)?
            .over(security())?
            .alias("_alpha082_open_delta"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha082_open_delta"), 14.8717)?
            .over(security())?
            .alias("_alpha082_open_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha082_open_decay"))
            .over([col("date")])?
            .alias("_alpha082_left"),
    );
    let data = data.with_column(
        op::indneutralize(col("volume"), &[col("date"), col("industry_l1")])?
            .alias("_alpha082_neutralized_volume"),
    );
    let data = data.with_column(
        ((col("open") * lit(0.634196)) + (col("open") * (lit(1.0) - lit(0.634196))))
            .alias("_alpha082_weighted_open"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha082_neutralized_volume"),
            col("_alpha082_weighted_open"),
            17.4842,
        )?
        .over(security())?
        .alias("_alpha082_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha082_correlation"), 6.92131)?
            .over(security())?
            .alias("_alpha082_correlation_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha082_correlation_decay"), 13.4283)?
            .over(security())?
            .alias("_alpha082_right"),
    );
    let expression = when(
        col("_alpha082_left")
            .is_not_null()
            .and(col("_alpha082_right").is_not_null()),
    )
    .then(
        when(col("_alpha082_left").lt(col("_alpha082_right")))
            .then(col("_alpha082_left"))
            .otherwise(col("_alpha082_right")),
    )
    .otherwise(lit(NULL));
    let expression = lit(-1.0) * expression;
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha082"))
}

/// Alpha101 — Alpha#83。
///
/// 公式：(rank(delay(((high - low) / (sum(close, 5) / 5)), 2))
///        * rank(rank(volume)))
///       / (((high - low) / (sum(close, 5) / 5)) / (vwap - close))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、low、close、volume、vwap。
/// 先按证券计算五日收盘价均值归一的价格区间，再滞后两日并按 date 排名；
/// 成交量取两次截面排名后与前者相乘，再除以区间值与 vwap 收盘价差的比值。
/// 至少需要 7 行数据；分母为零或非有限时结果为空。
pub(super) fn alpha083(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "low", "close", "volume", "vwap"]);
    let data = data.with_column(
        op::sum(col("close"), 5.0)?
            .over(security())?
            .alias("_alpha083_close_sum"),
    );
    let data = data.with_column(
        ((col("high") - col("low")) / (col("_alpha083_close_sum") / lit(5.0)))
            .alias("_alpha083_range_ratio"),
    );
    let data = data.with_column(
        op::delay(col("_alpha083_range_ratio"), 2.0)?
            .over(security())?
            .alias("_alpha083_range_ratio_delay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha083_range_ratio_delay"))
            .over([col("date")])?
            .alias("_alpha083_range_rank"),
    );
    let data = data.with_column(
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha083_volume_rank"),
    );
    let data = data.with_column(
        op::rank(col("_alpha083_volume_rank"))
            .over([col("date")])?
            .alias("_alpha083_nested_volume_rank"),
    );
    let expression = (col("_alpha083_range_rank") * col("_alpha083_nested_volume_rank"))
        / (col("_alpha083_range_ratio") / (col("vwap") - col("close")));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha083"))
}

/// Alpha101 — Alpha#84。
///
/// 公式：SignedPower(Ts_Rank((vwap - ts_max(vwap, 15.3217)), 20.7127),
///                   delta(close, 4.96796))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、close。
/// vwap 相对十五日最高价的偏离取二十日时序名次，作为带符号幂的底数；
/// 指数为收盘价四日变化；小数周期向下取整，至少需要 34 行数据。
pub(super) fn alpha084(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "close"]);
    let data = data.with_column(
        op::ts_max(col("vwap"), 15.3217)?
            .over(security())?
            .alias("_alpha084_vwap_max"),
    );
    let data = data.with_column(
        op::ts_rank(col("vwap") - col("_alpha084_vwap_max"), 20.7127)?
            .over(security())?
            .alias("_alpha084_vwap_rank"),
    );
    let data = data.with_column(
        op::delta(col("close"), 4.96796)?
            .over(security())?
            .alias("_alpha084_close_delta"),
    );
    let expression = op::signed_power(col("_alpha084_vwap_rank"), col("_alpha084_close_delta"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha084"))
}

/// Alpha101 — Alpha#85。
///
/// 公式：(rank(correlation(((high * 0.876703) + (close * (1 - 0.876703))),
///                        adv30, 9.61331))
///        ^ rank(correlation(Ts_Rank(((high + low) / 2), 3.70596),
///                           Ts_Rank(volume, 10.1595), 7.11408)))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、low、close、volume。
/// adv30 为成交量 30 日均值；小数周期向下取整为 9、3、10、7 日。
/// 两个截面排名按幂次组合；至少需要 38 行数据。
pub(super) fn alpha085(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "low", "close", "volume"]);
    let data = data.with_column(
        ((col("high") * lit(0.876703)) + (col("close") * (lit(1.0) - lit(0.876703))))
            .alias("_alpha085_weighted_price"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 30.0)?
            .over(security())?
            .alias("_alpha085_adv30"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha085_weighted_price"),
            col("_alpha085_adv30"),
            9.61331,
        )?
        .over(security())?
        .alias("_alpha085_price_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha085_price_correlation"))
            .over([col("date")])?
            .alias("_alpha085_price_rank"),
    );
    let data = data.with_column(
        op::ts_rank((col("high") + col("low")) / lit(2.0), 3.70596)?
            .over(security())?
            .alias("_alpha085_mid_rank"),
    );
    let data = data.with_column(
        op::ts_rank(col("volume"), 10.1595)?
            .over(security())?
            .alias("_alpha085_volume_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha085_mid_rank"),
            col("_alpha085_volume_rank"),
            7.11408,
        )?
        .over(security())?
        .alias("_alpha085_volume_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha085_volume_correlation"))
            .over([col("date")])?
            .alias("_alpha085_volume_rank_cs"),
    );
    let expression = col("_alpha085_price_rank").pow(col("_alpha085_volume_rank_cs"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha085"))
}

/// Alpha101 — Alpha#86。
///
/// 公式：(Ts_Rank(correlation(close, sum(adv20, 14.7444), 6.00049), 20.4195)
///        < rank(((open + close) - (vwap + open)))) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume、open、vwap。
/// adv20 为成交量 20 日均值；小数周期向下取整为 14、6、20 日。
/// 条件成立返回 -1，否则返回 0；至少需要 57 行数据。
pub(super) fn alpha086(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume", "open", "vwap"]);
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha086_adv20"),
    );
    let data = data.with_column(
        op::sum(col("_alpha086_adv20"), 14.7444)?
            .over(security())?
            .alias("_alpha086_adv20_sum"),
    );
    let data = data.with_column(
        op::correlation(col("close"), col("_alpha086_adv20_sum"), 6.00049)?
            .over(security())?
            .alias("_alpha086_correlation"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha086_correlation"), 20.4195)?
            .over(security())?
            .alias("_alpha086_left"),
    );
    let data = data.with_column(
        op::rank((col("open") + col("close")) - (col("vwap") + col("open")))
            .over([col("date")])?
            .alias("_alpha086_right"),
    );
    let condition = col("_alpha086_left").lt(col("_alpha086_right"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(-1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha086"))
}

/// Alpha101 — Alpha#87。
///
/// 公式：(max(rank(decay_linear(delta(
///           ((close * 0.369701) + (vwap * (1 - 0.369701))), 1.91233), 2.65461)),
///         Ts_Rank(decay_linear(abs(correlation(
///           IndNeutralize(adv81, IndClass.industry), close, 13.4132)),
///           4.89768), 14.4535)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、vwap、volume、industry_l1。
/// industry 使用一级行业 industry_l1；adv81 为成交量 81 日均值。
/// 小数周期向下取整为 1、2、13、4、14 日；两项取逐行最大值后取负。
/// 至少需要 109 行数据，默认两个月预热不足。
pub(super) fn alpha087(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "vwap", "volume", "industry_l1"]);
    let data = data.with_column(
        ((col("close") * lit(0.369701)) + (col("vwap") * (lit(1.0) - lit(0.369701))))
            .alias("_alpha087_weighted_price"),
    );
    let data = data.with_column(
        op::delta(col("_alpha087_weighted_price"), 1.91233)?
            .over(security())?
            .alias("_alpha087_weighted_delta"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha087_weighted_delta"), 2.65461)?
            .over(security())?
            .alias("_alpha087_weighted_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha087_weighted_decay"))
            .over([col("date")])?
            .alias("_alpha087_left"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 81.0)?
            .over(security())?
            .alias("_alpha087_adv81"),
    );
    let data = data.with_column(
        op::indneutralize(col("_alpha087_adv81"), &[col("date"), col("industry_l1")])?
            .alias("_alpha087_neutralized_adv81"),
    );
    let data = data.with_column(
        op::correlation(col("_alpha087_neutralized_adv81"), col("close"), 13.4132)?
            .over(security())?
            .alias("_alpha087_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha087_correlation").abs(), 4.89768)?
            .over(security())?
            .alias("_alpha087_correlation_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha087_correlation_decay"), 14.4535)?
            .over(security())?
            .alias("_alpha087_right"),
    );
    let expression = when(
        col("_alpha087_left")
            .is_not_null()
            .and(col("_alpha087_right").is_not_null()),
    )
    .then(
        when(col("_alpha087_left").gt(col("_alpha087_right")))
            .then(col("_alpha087_left"))
            .otherwise(col("_alpha087_right")),
    )
    .otherwise(lit(NULL));
    let expression = lit(-1.0) * expression;
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha087"))
}

/// Alpha101 — Alpha#88。
///
/// 公式：min(rank(decay_linear(((rank(open) + rank(low))
///                              - (rank(high) + rank(close))), 8.06882)),
///             Ts_Rank(decay_linear(correlation(
///               Ts_Rank(close, 8.44728), Ts_Rank(adv60, 20.6966), 8.01266),
///               6.65053), 2.61957))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、high、low、close、volume。
/// adv60 为成交量 60 日均值；小数周期向下取整为 8、8、20、8、6、2 日。
/// 两项取逐行最小值；至少需要 92 行数据，默认两个月预热不足。
pub(super) fn alpha088(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "high", "low", "close", "volume"]);
    let data = data.with_column(
        op::rank(col("open"))
            .over([col("date")])?
            .alias("_alpha088_open_rank"),
    );
    let data = data.with_column(
        op::rank(col("low"))
            .over([col("date")])?
            .alias("_alpha088_low_rank"),
    );
    let data = data.with_column(
        op::rank(col("high"))
            .over([col("date")])?
            .alias("_alpha088_high_rank"),
    );
    let data = data.with_column(
        op::rank(col("close"))
            .over([col("date")])?
            .alias("_alpha088_close_rank"),
    );
    let data = data.with_column(
        ((col("_alpha088_open_rank") + col("_alpha088_low_rank"))
            - (col("_alpha088_high_rank") + col("_alpha088_close_rank")))
        .alias("_alpha088_rank_spread"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha088_rank_spread"), 8.06882)?
            .over(security())?
            .alias("_alpha088_rank_spread_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha088_rank_spread_decay"))
            .over([col("date")])?
            .alias("_alpha088_left"),
    );
    let data = data.with_column(
        op::ts_rank(col("close"), 8.44728)?
            .over(security())?
            .alias("_alpha088_close_rank_ts"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 60.0)?
            .over(security())?
            .alias("_alpha088_adv60"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha088_adv60"), 20.6966)?
            .over(security())?
            .alias("_alpha088_adv60_rank_ts"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha088_close_rank_ts"),
            col("_alpha088_adv60_rank_ts"),
            8.01266,
        )?
        .over(security())?
        .alias("_alpha088_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha088_correlation"), 6.65053)?
            .over(security())?
            .alias("_alpha088_correlation_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha088_correlation_decay"), 2.61957)?
            .over(security())?
            .alias("_alpha088_right"),
    );
    let expression = when(
        col("_alpha088_left")
            .is_not_null()
            .and(col("_alpha088_right").is_not_null()),
    )
    .then(
        when(col("_alpha088_left").lt(col("_alpha088_right")))
            .then(col("_alpha088_left"))
            .otherwise(col("_alpha088_right")),
    )
    .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha088"))
}

/// Alpha101 — Alpha#89。
///
/// 公式：(Ts_Rank(decay_linear(correlation(
///           ((low * 0.967285) + (low * (1 - 0.967285))), adv10, 6.94279),
///           5.51607), 3.79744)
///        - Ts_Rank(decay_linear(delta(
///           IndNeutralize(vwap, IndClass.industry), 3.48158), 10.1466), 15.3012))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、low、vwap、volume、industry_l1。
/// industry 使用一级行业 industry_l1；adv10 为成交量 10 日均值。
/// 小数周期向下取整为 6、5、3、3、10、15 日；两项时序名次相减。
/// 至少需要 27 行数据；窗口不完整或行业缺失时结果为空。
pub(super) fn alpha089(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["low", "vwap", "volume", "industry_l1"]);
    let data = data.with_column(
        ((col("low") * lit(0.967285)) + (col("low") * (lit(1.0) - lit(0.967285))))
            .alias("_alpha089_weighted_low"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 10.0)?
            .over(security())?
            .alias("_alpha089_adv10"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha089_weighted_low"),
            col("_alpha089_adv10"),
            6.94279,
        )?
        .over(security())?
        .alias("_alpha089_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha089_correlation"), 5.51607)?
            .over(security())?
            .alias("_alpha089_correlation_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha089_correlation_decay"), 3.79744)?
            .over(security())?
            .alias("_alpha089_left"),
    );
    let data = data.with_column(
        op::indneutralize(col("vwap"), &[col("date"), col("industry_l1")])?
            .alias("_alpha089_neutralized_vwap"),
    );
    let data = data.with_column(
        op::delta(col("_alpha089_neutralized_vwap"), 3.48158)?
            .over(security())?
            .alias("_alpha089_vwap_delta"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha089_vwap_delta"), 10.1466)?
            .over(security())?
            .alias("_alpha089_vwap_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha089_vwap_decay"), 15.3012)?
            .over(security())?
            .alias("_alpha089_right"),
    );
    let expression = col("_alpha089_left") - col("_alpha089_right");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha089"))
}

/// Alpha101 — Alpha#90。
///
/// 公式：(rank((close - ts_max(close, 4.66719)))
///        ^ Ts_Rank(correlation(
///          IndNeutralize(adv40, IndClass.subindustry), low, 5.38375), 3.21856)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、low、volume、industry_l2。
/// subindustry 使用二级行业 industry_l2；adv40 为成交量 40 日均值。
/// 小数周期向下取整为 4、5、3 日；排名幂次组合后取负，至少需要 46 行数据。
pub(super) fn alpha090(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "low", "volume", "industry_l2"]);
    let data = data.with_column(
        op::ts_max(col("close"), 4.66719)?
            .over(security())?
            .alias("_alpha090_close_max"),
    );
    let data = data.with_column(
        op::rank(col("close") - col("_alpha090_close_max"))
            .over([col("date")])?
            .alias("_alpha090_price_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 40.0)?
            .over(security())?
            .alias("_alpha090_adv40"),
    );
    let data = data.with_column(
        op::indneutralize(col("_alpha090_adv40"), &[col("date"), col("industry_l2")])?
            .alias("_alpha090_neutralized_adv40"),
    );
    let data = data.with_column(
        op::correlation(col("_alpha090_neutralized_adv40"), col("low"), 5.38375)?
            .over(security())?
            .alias("_alpha090_correlation"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha090_correlation"), 3.21856)?
            .over(security())?
            .alias("_alpha090_correlation_rank"),
    );
    let expression = lit(-1.0) * col("_alpha090_price_rank").pow(col("_alpha090_correlation_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha090"))
}

/// Alpha101 — Alpha#91。
///
/// 公式：(Ts_Rank(decay_linear(decay_linear(correlation(
///           IndNeutralize(close, IndClass.industry), volume, 9.74928),
///           16.398), 3.83219), 4.8667)
///        - rank(decay_linear(correlation(vwap, adv30, 4.01303), 2.6809))) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、volume、vwap、industry_l1。
/// industry 使用一级行业 industry_l1；adv30 为成交量 30 日均值。
/// 小数周期向下取整为 9、16、3、4、4、2 日；两项相减后取负。
/// 至少需要 34 行数据；行业缺失或窗口不完整时结果为空。
pub(super) fn alpha091(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "volume", "vwap", "industry_l1"]);
    let data = data.with_column(
        op::indneutralize(col("close"), &[col("date"), col("industry_l1")])?
            .alias("_alpha091_neutralized_close"),
    );
    let data = data.with_column(
        op::correlation(col("_alpha091_neutralized_close"), col("volume"), 9.74928)?
            .over(security())?
            .alias("_alpha091_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha091_correlation"), 16.398)?
            .over(security())?
            .alias("_alpha091_correlation_decay"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha091_correlation_decay"), 3.83219)?
            .over(security())?
            .alias("_alpha091_nested_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha091_nested_decay"), 4.8667)?
            .over(security())?
            .alias("_alpha091_left"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 30.0)?
            .over(security())?
            .alias("_alpha091_adv30"),
    );
    let data = data.with_column(
        op::correlation(col("vwap"), col("_alpha091_adv30"), 4.01303)?
            .over(security())?
            .alias("_alpha091_volume_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha091_volume_correlation"), 2.6809)?
            .over(security())?
            .alias("_alpha091_volume_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha091_volume_decay"))
            .over([col("date")])?
            .alias("_alpha091_right"),
    );
    let expression = lit(-1.0) * (col("_alpha091_left") - col("_alpha091_right"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha091"))
}

/// Alpha101 — Alpha#92。
///
/// 公式：min(Ts_Rank(decay_linear(((((high + low) / 2) + close) < (low + open)),
///                               14.7221), 18.8683),
///             Ts_Rank(decay_linear(correlation(
///               rank(low), rank(adv30), 7.58555), 6.94024), 6.80584))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、low、close、open、volume。
/// adv30 为成交量 30 日均值；小数周期向下取整为 14、18、7、6、6 日。
/// 左侧对布尔比较做衰减和时序排名；右侧对最低价与 adv30 排名相关做衰减和时序排名。
/// 两项取逐行最小值，至少需要 46 行数据。
pub(super) fn alpha092(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "low", "close", "open", "volume"]);
    let condition =
        (((col("high") + col("low")) / lit(2.0)) + col("close")).lt(col("low") + col("open"));
    let data = data.with_column(
        op::decay_linear(condition, 14.7221)?
            .over(security())?
            .alias("_alpha092_condition_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha092_condition_decay"), 18.8683)?
            .over(security())?
            .alias("_alpha092_left"),
    );
    let data = data.with_column(
        op::rank(col("low"))
            .over([col("date")])?
            .alias("_alpha092_low_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 30.0)?
            .over(security())?
            .alias("_alpha092_adv30"),
    );
    let data = data.with_column(
        op::rank(col("_alpha092_adv30"))
            .over([col("date")])?
            .alias("_alpha092_adv30_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha092_low_rank"),
            col("_alpha092_adv30_rank"),
            7.58555,
        )?
        .over(security())?
        .alias("_alpha092_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha092_correlation"), 6.94024)?
            .over(security())?
            .alias("_alpha092_correlation_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha092_correlation_decay"), 6.80584)?
            .over(security())?
            .alias("_alpha092_right"),
    );
    let expression = when(
        col("_alpha092_left")
            .is_not_null()
            .and(col("_alpha092_right").is_not_null()),
    )
    .then(
        when(col("_alpha092_left").lt(col("_alpha092_right")))
            .then(col("_alpha092_left"))
            .otherwise(col("_alpha092_right")),
    )
    .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha092"))
}

/// Alpha101 — Alpha#93。
///
/// 公式：Ts_Rank(decay_linear(correlation(
///           IndNeutralize(vwap, IndClass.industry), adv81, 17.4193),
///           19.848), 7.54455)
///       / rank(decay_linear(delta(
///           ((close * 0.524434) + (vwap * (1 - 0.524434))), 2.77377), 16.2664))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、close、volume、industry_l1。
/// industry 使用一级行业 industry_l1；adv81 为成交量 81 日均值。
/// 小数周期向下取整为 17、19、7、2、16 日；分子为时序名次，分母为截面排名。
/// 至少需要 121 行数据，默认两个月预热不足；分母为零时结果为空。
pub(super) fn alpha093(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "close", "volume", "industry_l1"]);
    let data = data.with_column(
        op::indneutralize(col("vwap"), &[col("date"), col("industry_l1")])?
            .alias("_alpha093_neutralized_vwap"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 81.0)?
            .over(security())?
            .alias("_alpha093_adv81"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha093_neutralized_vwap"),
            col("_alpha093_adv81"),
            17.4193,
        )?
        .over(security())?
        .alias("_alpha093_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha093_correlation"), 19.848)?
            .over(security())?
            .alias("_alpha093_correlation_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha093_correlation_decay"), 7.54455)?
            .over(security())?
            .alias("_alpha093_numerator"),
    );
    let data = data.with_column(
        ((col("close") * lit(0.524434)) + (col("vwap") * (lit(1.0) - lit(0.524434))))
            .alias("_alpha093_weighted_price"),
    );
    let data = data.with_column(
        op::delta(col("_alpha093_weighted_price"), 2.77377)?
            .over(security())?
            .alias("_alpha093_weighted_delta"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha093_weighted_delta"), 16.2664)?
            .over(security())?
            .alias("_alpha093_weighted_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha093_weighted_decay"))
            .over([col("date")])?
            .alias("_alpha093_denominator"),
    );
    let expression = col("_alpha093_numerator") / col("_alpha093_denominator");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha093"))
}

/// Alpha101 — Alpha#94。
///
/// 公式：(rank((vwap - ts_min(vwap, 11.5783)))
///        ^ Ts_Rank(correlation(Ts_Rank(vwap, 19.6462),
///                              Ts_Rank(adv60, 4.02992), 18.0926), 2.70756)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、volume。
/// adv60 为成交量 60 日均值；小数周期向下取整为 11、19、4、18、2 日。
/// 偏离最低价的截面排名为底数，时序名次为指数，组合后取负。
/// 至少需要 81 行数据，默认两个月预热不足。
pub(super) fn alpha094(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "volume"]);
    let data = data.with_column(
        op::ts_min(col("vwap"), 11.5783)?
            .over(security())?
            .alias("_alpha094_vwap_min"),
    );
    let data = data.with_column(
        op::rank(col("vwap") - col("_alpha094_vwap_min"))
            .over([col("date")])?
            .alias("_alpha094_vwap_rank"),
    );
    let data = data.with_column(
        op::ts_rank(col("vwap"), 19.6462)?
            .over(security())?
            .alias("_alpha094_vwap_ts_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 60.0)?
            .over(security())?
            .alias("_alpha094_adv60"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha094_adv60"), 4.02992)?
            .over(security())?
            .alias("_alpha094_adv60_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha094_vwap_ts_rank"),
            col("_alpha094_adv60_rank"),
            18.0926,
        )?
        .over(security())?
        .alias("_alpha094_correlation"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha094_correlation"), 2.70756)?
            .over(security())?
            .alias("_alpha094_correlation_rank"),
    );
    let expression = lit(-1.0) * col("_alpha094_vwap_rank").pow(col("_alpha094_correlation_rank"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha094"))
}

/// Alpha101 — Alpha#95。
///
/// 公式：(rank((open - ts_min(open, 12.4105)))
///        < Ts_Rank((rank(correlation(
///          sum(((high + low) / 2), 19.1351), sum(adv40, 19.1351), 12.8742))^5),
///          11.7584))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、high、low、volume。
/// adv40 为成交量 40 日均值；小数周期向下取整为 12、19、19、12、11 日。
/// 条件成立返回 1，否则返回 0；至少需要 79 行数据。
pub(super) fn alpha095(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "high", "low", "volume"]);
    let data = data.with_column(
        op::ts_min(col("open"), 12.4105)?
            .over(security())?
            .alias("_alpha095_open_min"),
    );
    let data = data.with_column(
        op::rank(col("open") - col("_alpha095_open_min"))
            .over([col("date")])?
            .alias("_alpha095_open_rank"),
    );
    let data = data.with_column(
        op::sum((col("high") + col("low")) / lit(2.0), 19.1351)?
            .over(security())?
            .alias("_alpha095_mid_sum"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 40.0)?
            .over(security())?
            .alias("_alpha095_adv40"),
    );
    let data = data.with_column(
        op::sum(col("_alpha095_adv40"), 19.1351)?
            .over(security())?
            .alias("_alpha095_adv40_sum"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha095_mid_sum"),
            col("_alpha095_adv40_sum"),
            12.8742,
        )?
        .over(security())?
        .alias("_alpha095_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha095_correlation"))
            .over([col("date")])?
            .alias("_alpha095_correlation_rank"),
    );
    let data = data.with_column(
        col("_alpha095_correlation_rank")
            .pow(lit(5.0))
            .alias("_alpha095_correlation_power"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha095_correlation_power"), 11.7584)?
            .over(security())?
            .alias("_alpha095_right"),
    );
    let condition = col("_alpha095_open_rank").lt(col("_alpha095_right"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha095"))
}

/// Alpha101 — Alpha#96。
///
/// 公式：(max(Ts_Rank(decay_linear(correlation(rank(vwap), rank(volume), 3.83878),
///                                  4.16783), 8.38151),
///             Ts_Rank(decay_linear(Ts_ArgMax(correlation(
///               Ts_Rank(close, 7.45404), Ts_Rank(adv60, 4.13242), 3.65459),
///               12.6556), 14.0365), 13.4143)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、volume、close。
/// adv60 为成交量 60 日均值；小数周期向下取整为 3、4、8、7、4、3、12、14、13 日。
/// 两项取逐行最大值后取负；至少需要 101 行数据，默认两个月预热不足。
pub(super) fn alpha096(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "volume", "close"]);
    let data = data.with_column(
        op::rank(col("vwap"))
            .over([col("date")])?
            .alias("_alpha096_vwap_rank"),
    );
    let data = data.with_column(
        op::rank(col("volume"))
            .over([col("date")])?
            .alias("_alpha096_volume_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha096_vwap_rank"),
            col("_alpha096_volume_rank"),
            3.83878,
        )?
        .over(security())?
        .alias("_alpha096_volume_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha096_volume_correlation"), 4.16783)?
            .over(security())?
            .alias("_alpha096_volume_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha096_volume_decay"), 8.38151)?
            .over(security())?
            .alias("_alpha096_left"),
    );
    let data = data.with_column(
        op::ts_rank(col("close"), 7.45404)?
            .over(security())?
            .alias("_alpha096_close_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 60.0)?
            .over(security())?
            .alias("_alpha096_adv60"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha096_adv60"), 4.13242)?
            .over(security())?
            .alias("_alpha096_adv60_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha096_close_rank"),
            col("_alpha096_adv60_rank"),
            3.65459,
        )?
        .over(security())?
        .alias("_alpha096_correlation"),
    );
    let data = data.with_column(
        op::ts_argmax(col("_alpha096_correlation"), 12.6556)?
            .over(security())?
            .alias("_alpha096_correlation_argmax"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha096_correlation_argmax"), 14.0365)?
            .over(security())?
            .alias("_alpha096_argmax_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha096_argmax_decay"), 13.4143)?
            .over(security())?
            .alias("_alpha096_right"),
    );
    let expression = when(
        col("_alpha096_left")
            .is_not_null()
            .and(col("_alpha096_right").is_not_null()),
    )
    .then(
        when(col("_alpha096_left").gt(col("_alpha096_right")))
            .then(col("_alpha096_left"))
            .otherwise(col("_alpha096_right")),
    )
    .otherwise(lit(NULL));
    let expression = lit(-1.0) * expression;
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha096"))
}

/// Alpha101 — Alpha#97。
///
/// 公式：(rank(decay_linear(delta(
///           IndNeutralize(((low * 0.721001) + (vwap * (1 - 0.721001))),
///                         IndClass.industry), 3.3705), 20.4523))
///        - Ts_Rank(decay_linear(Ts_Rank(correlation(
///            Ts_Rank(low, 7.87871), Ts_Rank(adv60, 17.255), 4.97547),
///            18.5925), 15.7152), 6.71659)) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、low、vwap、volume、industry_l1。
/// industry 使用一级行业 industry_l1；adv60 为成交量 60 日均值。
/// 小数周期向下取整为 3、20、7、17、4、18、15、6 日；两项相减后取负。
/// 至少需要 115 行数据，默认两个月预热不足。
pub(super) fn alpha097(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["low", "vwap", "volume", "industry_l1"]);
    let data = data.with_column(
        ((col("low") * lit(0.721001)) + (col("vwap") * (lit(1.0) - lit(0.721001))))
            .alias("_alpha097_weighted_price"),
    );
    let data = data.with_column(
        op::indneutralize(
            col("_alpha097_weighted_price"),
            &[col("date"), col("industry_l1")],
        )?
        .alias("_alpha097_neutralized_price"),
    );
    let data = data.with_column(
        op::delta(col("_alpha097_neutralized_price"), 3.3705)?
            .over(security())?
            .alias("_alpha097_price_delta"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha097_price_delta"), 20.4523)?
            .over(security())?
            .alias("_alpha097_price_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha097_price_decay"))
            .over([col("date")])?
            .alias("_alpha097_left"),
    );
    let data = data.with_column(
        op::ts_rank(col("low"), 7.87871)?
            .over(security())?
            .alias("_alpha097_low_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 60.0)?
            .over(security())?
            .alias("_alpha097_adv60"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha097_adv60"), 17.255)?
            .over(security())?
            .alias("_alpha097_adv60_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha097_low_rank"),
            col("_alpha097_adv60_rank"),
            4.97547,
        )?
        .over(security())?
        .alias("_alpha097_correlation"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha097_correlation"), 18.5925)?
            .over(security())?
            .alias("_alpha097_correlation_rank"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha097_correlation_rank"), 15.7152)?
            .over(security())?
            .alias("_alpha097_correlation_decay"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha097_correlation_decay"), 6.71659)?
            .over(security())?
            .alias("_alpha097_right"),
    );
    let expression = lit(-1.0) * (col("_alpha097_left") - col("_alpha097_right"));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha097"))
}

/// Alpha101 — Alpha#98。
///
/// 公式：(rank(decay_linear(correlation(vwap, sum(adv5, 26.4719), 4.58418), 7.18088))
///        - rank(decay_linear(Ts_Rank(Ts_ArgMin(correlation(
///            rank(open), rank(adv15), 20.8187), 8.62571), 6.95668), 8.07206)))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、vwap、volume、open。
/// adv5、adv15 为成交量 5 日、15 日均值；小数周期向下取整为 26、4、7、20、8、6、8 日。
/// 两项截面排名相减；至少需要 53 行数据。
pub(super) fn alpha098(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["vwap", "volume", "open"]);
    let data = data.with_column(
        op::ts_mean(col("volume"), 5.0)?
            .over(security())?
            .alias("_alpha098_adv5"),
    );
    let data = data.with_column(
        op::sum(col("_alpha098_adv5"), 26.4719)?
            .over(security())?
            .alias("_alpha098_adv5_sum"),
    );
    let data = data.with_column(
        op::correlation(col("vwap"), col("_alpha098_adv5_sum"), 4.58418)?
            .over(security())?
            .alias("_alpha098_left_correlation"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha098_left_correlation"), 7.18088)?
            .over(security())?
            .alias("_alpha098_left_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha098_left_decay"))
            .over([col("date")])?
            .alias("_alpha098_left"),
    );
    let data = data.with_column(
        op::rank(col("open"))
            .over([col("date")])?
            .alias("_alpha098_open_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 15.0)?
            .over(security())?
            .alias("_alpha098_adv15"),
    );
    let data = data.with_column(
        op::rank(col("_alpha098_adv15"))
            .over([col("date")])?
            .alias("_alpha098_adv15_rank"),
    );
    let data = data.with_column(
        op::correlation(
            col("_alpha098_open_rank"),
            col("_alpha098_adv15_rank"),
            20.8187,
        )?
        .over(security())?
        .alias("_alpha098_correlation"),
    );
    let data = data.with_column(
        op::ts_argmin(col("_alpha098_correlation"), 8.62571)?
            .over(security())?
            .alias("_alpha098_correlation_argmin"),
    );
    let data = data.with_column(
        op::ts_rank(col("_alpha098_correlation_argmin"), 6.95668)?
            .over(security())?
            .alias("_alpha098_argmin_rank"),
    );
    let data = data.with_column(
        op::decay_linear(col("_alpha098_argmin_rank"), 8.07206)?
            .over(security())?
            .alias("_alpha098_right_decay"),
    );
    let data = data.with_column(
        op::rank(col("_alpha098_right_decay"))
            .over([col("date")])?
            .alias("_alpha098_right"),
    );
    let expression = col("_alpha098_left") - col("_alpha098_right");
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha098"))
}

/// Alpha101 — Alpha#99。
///
/// 公式：(rank(correlation(sum(((high + low) / 2), 19.8975),
///                        sum(adv60, 19.8975), 8.8136))
///        < rank(correlation(low, volume, 6.28259))) * -1
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、high、low、volume。
/// adv60 为成交量 60 日均值；小数周期向下取整为 19、19、8、6 日。
/// 条件成立返回 -1，否则返回 0；至少需要 85 行数据。
pub(super) fn alpha099(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["high", "low", "volume"]);
    let data = data.with_column(
        op::sum((col("high") + col("low")) / lit(2.0), 19.8975)?
            .over(security())?
            .alias("_alpha099_mid_sum"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 60.0)?
            .over(security())?
            .alias("_alpha099_adv60"),
    );
    let data = data.with_column(
        op::sum(col("_alpha099_adv60"), 19.8975)?
            .over(security())?
            .alias("_alpha099_adv60_sum"),
    );
    let data = data.with_column(
        op::correlation(col("_alpha099_mid_sum"), col("_alpha099_adv60_sum"), 8.8136)?
            .over(security())?
            .alias("_alpha099_left_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha099_left_correlation"))
            .over([col("date")])?
            .alias("_alpha099_left"),
    );
    let data = data.with_column(
        op::correlation(col("low"), col("volume"), 6.28259)?
            .over(security())?
            .alias("_alpha099_right_correlation"),
    );
    let data = data.with_column(
        op::rank(col("_alpha099_right_correlation"))
            .over([col("date")])?
            .alias("_alpha099_right"),
    );
    let condition = col("_alpha099_left").lt(col("_alpha099_right"));
    let expression = when(condition.clone().is_not_null())
        .then(when(condition).then(lit(-1.0)).otherwise(lit(0.0)))
        .otherwise(lit(NULL));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha099"))
}

/// Alpha101 — Alpha#100。
///
/// 公式：0 - (1 * (((1.5 * scale(indneutralize(indneutralize(
///           rank(((((close - low) - (high - close)) / (high - low)) * volume)),
///           IndClass.subindustry), IndClass.subindustry)))
///         - scale(indneutralize((correlation(close, rank(adv20), 5)
///                                - rank(ts_argmin(close, 30))),
///                               IndClass.subindustry)))
///         * (volume / adv20)))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、close、low、high、volume、industry_l2。
/// subindustry 使用二级行业 industry_l2；adv20 为成交量 20 日均值。
/// 第一项为区间量价排名经两次行业中性化及截面缩放后乘 1.5；
/// 第二项为相关与时序最小值排名之差经行业中性化及缩放；两项相减后乘以量比并取负。
/// 至少需要 30 行数据；行业缺失或截面缩放无效时结果为空。
pub(super) fn alpha100(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["close", "low", "high", "volume", "industry_l2"]);
    let data = data.with_column(
        ((((col("close") - col("low")) - (col("high") - col("close")))
            / (col("high") - col("low")))
            * col("volume"))
        .alias("_alpha100_volume_weighted_range"),
    );
    let data = data.with_column(
        op::rank(col("_alpha100_volume_weighted_range"))
            .over([col("date")])?
            .alias("_alpha100_range_rank"),
    );
    let data = data.with_column(
        op::indneutralize(
            col("_alpha100_range_rank"),
            &[col("date"), col("industry_l2")],
        )?
        .alias("_alpha100_neutralized_range_rank"),
    );
    let data = data.with_column(
        op::indneutralize(
            col("_alpha100_neutralized_range_rank"),
            &[col("date"), col("industry_l2")],
        )?
        .alias("_alpha100_nested_neutralized_range_rank"),
    );
    let data = data.with_column(
        op::scale(col("_alpha100_nested_neutralized_range_rank"), 1.0)?
            .over([col("date")])?
            .alias("_alpha100_scaled_range_rank"),
    );
    let data = data.with_column(
        op::ts_mean(col("volume"), 20.0)?
            .over(security())?
            .alias("_alpha100_adv20"),
    );
    let data = data.with_column(
        op::rank(col("_alpha100_adv20"))
            .over([col("date")])?
            .alias("_alpha100_adv20_rank"),
    );
    let data = data.with_column(
        op::correlation(col("close"), col("_alpha100_adv20_rank"), 5.0)?
            .over(security())?
            .alias("_alpha100_correlation"),
    );
    let data = data.with_column(
        op::ts_argmin(col("close"), 30.0)?
            .over(security())?
            .alias("_alpha100_close_argmin"),
    );
    let data = data.with_column(
        op::rank(col("_alpha100_close_argmin"))
            .over([col("date")])?
            .alias("_alpha100_argmin_rank"),
    );
    let data = data.with_column(
        (col("_alpha100_correlation") - col("_alpha100_argmin_rank")).alias("_alpha100_difference"),
    );
    let data = data.with_column(
        op::indneutralize(
            col("_alpha100_difference"),
            &[col("date"), col("industry_l2")],
        )?
        .alias("_alpha100_neutralized_difference"),
    );
    let data = data.with_column(
        op::scale(col("_alpha100_neutralized_difference"), 1.0)?
            .over([col("date")])?
            .alias("_alpha100_scaled_difference"),
    );
    let expression =
        (lit(1.5) * col("_alpha100_scaled_range_rank")) - col("_alpha100_scaled_difference");
    let expression =
        lit(0.0) - (lit(1.0) * (expression * (col("volume") / col("_alpha100_adv20"))));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha100"))
}

/// Alpha101 — Alpha#101。
///
/// 公式：((close - open) / ((high - low) + 0.001))
/// 来源：<https://arxiv.org/pdf/1601.00991>，附录 A.1。
///
/// 输入列：date、symbol_id、market、instrument_type、open、high、low、close。
/// 当日实体涨跌幅度除以振幅加 0.001，无时序窗口或截面排名；分母始终为正。
pub(super) fn alpha101(data: LazyFrame) -> PolarsResult<LazyFrame> {
    let data = prepare(data, &["open", "high", "low", "close"]);
    let expression = (col("close") - col("open")) / ((col("high") - col("low")) + lit(0.001));
    let expression = when(expression.clone().is_finite())
        .then(expression)
        .otherwise(lit(NULL));
    Ok(finish(data, expression, "alpha101"))
}
