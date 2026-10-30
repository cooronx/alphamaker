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

/// 选出因子需要的列，并按证券、日期排序；时序窗和截面分组都依赖这个顺序。
fn prepare(data: LazyFrame, columns: &[&str]) -> LazyFrame {
    let mut selection = identity();
    selection.extend(columns.iter().map(|column| col(*column)));
    data.select(selection).sort(
        ["symbol_id", "market", "instrument_type", "date"],
        Default::default(),
    )
}

/// 只保留标识列和因子列，保持所有因子输出结构一致。
fn finish(data: LazyFrame, expression: Expr, name: &'static str) -> LazyFrame {
    let mut selection = identity();
    selection.push(expression.alias(name));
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
pub fn alpha001(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha002(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha003(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha004(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha005(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha006(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
/// 60 日时序排名需要约 3 个月预热；默认 2 个月预热会返回空值。
pub fn alpha007(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha008(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha009(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha010(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha011(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha012(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha013(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha014(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha015(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha016(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha017(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha018(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha019(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
pub fn alpha020(data: LazyFrame) -> PolarsResult<LazyFrame> {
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
