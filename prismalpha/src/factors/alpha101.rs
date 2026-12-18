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
/// 函数按证券和日期排序，输出四个标识列及 Float64 的 alpha001 列。
/// 时序按 (symbol_id, market, instrument_type) 分组，截面按 date 分组。
/// 使用现有算子口径：标准差 ddof=1，最大值并列取最早位置，截面并列取平均秩/N。
/// returns 缺失或非有限时不选择价格分支；所选分支或五日窗口不完整时结果为空。
pub(crate) fn alpha001_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha002_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha003_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha004_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha005_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha006_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha007_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha008_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha009_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha010_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha011_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha012_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha013_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha014_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha015_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha016_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha017_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha018_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha019_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha020_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha021_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha022_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha023_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha024_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha025_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha026_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha027_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha028_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha029_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha030_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha031_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha032_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha033_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha034_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha035_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha036_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha037_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha038_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha039_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha040_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha041_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha042_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha043_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha044_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha045_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha046_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha047_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha048_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha049_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub(crate) fn alpha050_sorted(data: LazyFrame) -> PolarsResult<LazyFrame> {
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

macro_rules! public_factor {
    ($name:ident, $sorted:ident) => {
        /// 计算 Alpha 因子；独立调用时自动按证券、日期排序。
        pub fn $name(data: LazyFrame) -> PolarsResult<LazyFrame> {
            $sorted(data.sort(
                ["symbol_id", "market", "instrument_type", "date"],
                Default::default(),
            ))
        }
    };
}

public_factor!(alpha001, alpha001_sorted);
public_factor!(alpha002, alpha002_sorted);
public_factor!(alpha003, alpha003_sorted);
public_factor!(alpha004, alpha004_sorted);
public_factor!(alpha005, alpha005_sorted);
public_factor!(alpha006, alpha006_sorted);
public_factor!(alpha007, alpha007_sorted);
public_factor!(alpha008, alpha008_sorted);
public_factor!(alpha009, alpha009_sorted);
public_factor!(alpha010, alpha010_sorted);
public_factor!(alpha011, alpha011_sorted);
public_factor!(alpha012, alpha012_sorted);
public_factor!(alpha013, alpha013_sorted);
public_factor!(alpha014, alpha014_sorted);
public_factor!(alpha015, alpha015_sorted);
public_factor!(alpha016, alpha016_sorted);
public_factor!(alpha017, alpha017_sorted);
public_factor!(alpha018, alpha018_sorted);
public_factor!(alpha019, alpha019_sorted);
public_factor!(alpha020, alpha020_sorted);
public_factor!(alpha021, alpha021_sorted);
public_factor!(alpha022, alpha022_sorted);
public_factor!(alpha023, alpha023_sorted);
public_factor!(alpha024, alpha024_sorted);
public_factor!(alpha025, alpha025_sorted);
public_factor!(alpha026, alpha026_sorted);
public_factor!(alpha027, alpha027_sorted);
public_factor!(alpha028, alpha028_sorted);
public_factor!(alpha029, alpha029_sorted);
public_factor!(alpha030, alpha030_sorted);
public_factor!(alpha031, alpha031_sorted);
public_factor!(alpha032, alpha032_sorted);
public_factor!(alpha033, alpha033_sorted);
public_factor!(alpha034, alpha034_sorted);
public_factor!(alpha035, alpha035_sorted);
public_factor!(alpha036, alpha036_sorted);
public_factor!(alpha037, alpha037_sorted);
public_factor!(alpha038, alpha038_sorted);
public_factor!(alpha039, alpha039_sorted);
public_factor!(alpha040, alpha040_sorted);
public_factor!(alpha041, alpha041_sorted);
public_factor!(alpha042, alpha042_sorted);
public_factor!(alpha043, alpha043_sorted);
public_factor!(alpha044, alpha044_sorted);
public_factor!(alpha045, alpha045_sorted);
public_factor!(alpha046, alpha046_sorted);
public_factor!(alpha047, alpha047_sorted);
public_factor!(alpha048, alpha048_sorted);
public_factor!(alpha049, alpha049_sorted);
public_factor!(alpha050, alpha050_sorted);
