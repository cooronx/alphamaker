//! Alpha101 算子。四则运算、比较、`when`、`abs`、`sign`、`log`、
//! `pow` 以及同一行不同列之间的最小值、最大值计算，直接使用 Polars 提供的接口。
//!
//! 数值输入和输出统一使用 Float64，NaN 和无穷大按空值处理。
//! 窗口包含当前行，小数周期向下取整；只有窗口内样本齐全且都有效时才计算结果。
//! 标准差和协方差使用 ddof=1。
//!
//! 这些函数不会自动识别日期列或证券代码。调用前需按交易日对齐数据并排序。
//! 时序算子使用 `.over([col("symbol_id"), col("market"), col("instrument_type")])?`
//! 按证券分组；截面算子 `rank`、`scale` 使用 `.over([col("date")])?` 按日期分组。
//! 缺失的交易日需补一行空值，否则窗口只按已有的数据行计数。
//! 时序计算与截面计算交替进行时，先把上一步结果保存为中间列。
//!
//! ```
//! use polars::prelude::*;
//! use prismalpha::operators as op;
//!
//! # fn example(df: DataFrame) -> PolarsResult<DataFrame> {
//! df.lazy()
//!     .sort(["symbol_id", "market", "instrument_type", "date"], Default::default())
//!     .with_column(op::delta(col("close"), 1.0)?
//!         .over([col("symbol_id"), col("market"), col("instrument_type")])?
//!         .alias("change"))
//!     .with_column(op::rank(col("change")).over([col("date")])?.alias("factor"))
//!     .collect()
//! # }
//! ```

use polars::prelude::*;

fn finite(x: Expr) -> Expr {
    let x = x.cast(DataType::Float64);
    when(x.clone().is_finite()).then(x).otherwise(lit(NULL))
}

fn periods(days: f64, minimum: u32) -> PolarsResult<usize> {
    polars_ensure!(
        days.is_finite() && days.floor() >= minimum as f64 && days.floor() <= IdxSize::MAX as f64,
        InvalidOperation: "periods must be finite and floor to an integer in {}..={}", minimum, IdxSize::MAX
    );
    Ok(days.floor() as usize)
}

fn window(days: f64) -> PolarsResult<RollingOptionsFixedWindow> {
    let size = periods(days, 1)?;
    Ok(RollingOptionsFixedWindow {
        window_size: size,
        min_periods: size,
        center: false,
        ..Default::default()
    })
}

/// 并列值取平均名次，再除以有效值数量，结果范围为 (0, 1]。
/// 按日期分组后用于截面排名；空值仍返回空值。
pub fn rank(x: Expr) -> Expr {
    finite(x)
        .rank(
            RankOptions {
                method: RankMethod::Average,
                descending: false,
            },
            None,
        )
        .apply(
            |column| {
                let ranks = column.f64()?;
                let count = (ranks.len() - ranks.null_count()) as f64;
                // Polars 的标量除法会改成乘倒数，导致最高秩在 1 与 1-eps 间波动。
                // 直接逐值除法保证相同分数一致，避免制造虚假的时序方差。
                let values: Vec<_> = ranks.iter().map(|v| v.map(|rank| rank / count)).collect();
                Ok(Series::new(column.name().clone(), values).into())
            },
            |_, field| Ok(field.clone()),
        )
}

/// 取指定周期之前的值；周期为零时返回当天的值，不接受负数周期。
pub fn delay(x: Expr, days: f64) -> PolarsResult<Expr> {
    Ok(finite(x).shift(lit(periods(days, 0)? as i64)))
}

pub fn delta(x: Expr, days: f64) -> PolarsResult<Expr> {
    Ok(finite(finite(x.clone()) - delay(x, days)?))
}

/// 缩放截面内的数值，使其绝对值之和等于 a；截面内的值全为零时返回空值。
pub fn scale(x: Expr, a: f64) -> PolarsResult<Expr> {
    polars_ensure!(a.is_finite() && a >= 0.0, InvalidOperation: "scale must be finite and nonnegative");
    let x = finite(x);
    Ok(finite(x.clone() / x.abs().sum() * lit(a)))
}

/// 保留原值符号的幂运算，支持负底数和小数指数。
/// 此处约定使用 sign(x) * abs(x)^a，与普通的 x^a 不同。
pub fn signed_power(x: Expr, a: Expr) -> Expr {
    let x = finite(x);
    finite(x.clone().sign() * x.abs().pow(finite(a)))
}

/// 按指定列分组后减去组内均值，通常按 [日期, 行业] 分组。
/// 按 [日期, 行业] 分组时，结果等价于对行业哑变量加截距做 OLS 的残差；
/// 需要同时控制市值时使用 `research::neutralize` 的联合截面回归。
/// 分组列有空值时返回空值，不将这些行归为一个“未知行业”组。
pub fn indneutralize(x: Expr, groups: &[Expr]) -> PolarsResult<Expr> {
    polars_ensure!(!groups.is_empty(), InvalidOperation: "neutralization needs grouping keys");
    let x = finite(x);
    let known = all_horizontal(
        groups
            .iter()
            .cloned()
            .map(Expr::is_not_null)
            .collect::<Vec<_>>(),
    )?;
    Ok(finite(
        when(known)
            .then(x.clone() - x.mean().over(groups)?)
            .otherwise(lit(NULL)),
    ))
}

pub fn ts_min(x: Expr, days: f64) -> PolarsResult<Expr> {
    Ok(finite(x).rolling_min(window(days)?))
}

pub fn ts_max(x: Expr, days: f64) -> PolarsResult<Expr> {
    Ok(finite(x).rolling_max(window(days)?))
}

pub fn sum(x: Expr, days: f64) -> PolarsResult<Expr> {
    Ok(finite(finite(x).rolling_sum(window(days)?)))
}

pub fn ts_mean(x: Expr, days: f64) -> PolarsResult<Expr> {
    Ok(finite(finite(x).rolling_mean(window(days)?)))
}

pub fn stddev(x: Expr, days: f64) -> PolarsResult<Expr> {
    let mut options = window(days)?;
    options.fn_params = Some(RollingFnParams::Var(RollingVarParams { ddof: 1 }));
    Ok(finite(finite(x).rolling_std(options)))
}

/// 当天数值在窗口内的名次，并列值取平均名次，范围为 [1, floor(days)]。
/// 返回名次，不除以窗口长度。
pub fn ts_rank(x: Expr, days: f64) -> PolarsResult<Expr> {
    let mut options = window(days)?;
    options.fn_params = Some(RollingFnParams::Rank {
        method: RollingRankMethod::Average,
        seed: None,
    });
    Ok(finite(x).rolling_rank(options))
}

fn cov_options(days: f64) -> PolarsResult<RollingCovOptions> {
    let size = periods(days, 1)? as IdxSize;
    Ok(RollingCovOptions {
        window_size: size,
        min_periods: size,
        ddof: 1,
    })
}

pub fn correlation(x: Expr, y: Expr, days: f64) -> PolarsResult<Expr> {
    Ok(finite(rolling_corr(
        finite(x),
        finite(y),
        cov_options(days)?,
    )))
}

pub fn covariance(x: Expr, y: Expr, days: f64) -> PolarsResult<Expr> {
    Ok(finite(rolling_cov(
        finite(x),
        finite(y),
        cov_options(days)?,
    )))
}

/// 从最早到最近一天的权重依次为 1 到 d，归一化后权重之和为 1。
pub fn decay_linear(x: Expr, days: f64) -> PolarsResult<Expr> {
    let mut options = window(days)?;
    let size = options.window_size;
    options.weights = Some((1..=size).map(|i| i as f64).collect());
    let x = finite(x);
    // Polars 0.55.2 计算含空值的加权滚动均值时会触发 panic。
    // 计算时临时将空值填为零，原本含空值的窗口仍返回空值。
    let valid = x
        .clone()
        .is_not_null()
        .cast(DataType::Float64)
        .rolling_sum(window(days)?)
        .eq(lit(size as f64));
    Ok(finite(
        when(valid)
            .then(x.fill_null(lit(0.0)).rolling_mean(options))
            .otherwise(lit(NULL)),
    ))
}

fn rolling_custom(
    x: Expr,
    days: f64,
    f: impl Fn(Series) -> PolarsResult<Series> + Send + Sync + 'static,
) -> PolarsResult<Expr> {
    Ok(finite(
        finite(x).rolling_map(PlanCallback::new(f), window(days)?),
    ))
}

/// 返回最大值在窗口内的位置，从最早一行开始按 1 编号；并列时取最早出现的位置。
pub fn ts_argmax(x: Expr, days: f64) -> PolarsResult<Expr> {
    rolling_custom(x, days, |s| {
        Ok(Series::new(
            s.name().clone(),
            [s.arg_max().map(|i| (i + 1) as f64)],
        ))
    })
}

/// 返回最小值在窗口内的位置，从最早一行开始按 1 编号；并列时取最早出现的位置。
pub fn ts_argmin(x: Expr, days: f64) -> PolarsResult<Expr> {
    rolling_custom(x, days, |s| {
        Ok(Series::new(
            s.name().clone(),
            [s.arg_min().map(|i| (i + 1) as f64)],
        ))
    })
}

/// 窗口内各值连乘，支持零和负数，不通过对数转换计算。
pub fn product(x: Expr, days: f64) -> PolarsResult<Expr> {
    rolling_custom(x, days, |s| {
        let value: f64 = s.f64()?.into_no_null_iter().product();
        Ok(Series::new(s.name().clone(), [value]))
    })
}
