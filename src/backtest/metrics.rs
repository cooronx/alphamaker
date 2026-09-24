use polars::prelude::*;

use super::{FactorBacktestInput, FactorBacktestOutput, PREDICTION_HORIZONS};

fn finite(value: Expr) -> Expr {
    when(value.clone().is_finite())
        .then(value)
        .otherwise(lit(NULL))
}

fn rank(value: Expr) -> Expr {
    value.rank(
        RankOptions {
            method: RankMethod::Average,
            descending: false,
        },
        None,
    )
}

fn correlation(x: Expr, y: Expr, ranked: bool) -> Expr {
    let paired = x.clone().is_not_null().and(y.clone().is_not_null());
    let (x, y) = (x.filter(paired.clone()), y.filter(paired));
    let (x, y) = if ranked { (rank(x), rank(y)) } else { (x, y) };
    finite(pearson_corr(x, y))
}

/// 校验输入后计算研究指标；不访问数据源、不调用因子算子、不修改输入。
pub fn run(input: &FactorBacktestInput) -> PolarsResult<FactorBacktestOutput> {
    input.validate()?;
    let keys = [col("signal_date"), col("symbol_id"), col("market")];
    let base = input
        .universe
        .select(["signal_date", "symbol_id", "market"])?
        .lazy()
        .join(
            input
                .factor_values
                .select(["signal_date", "symbol_id", "market", "value"])?
                .lazy(),
            keys.clone(),
            keys.clone(),
            JoinArgs::new(JoinType::Left),
        )
        .with_column(
            (((rank(col("value")).over([col("signal_date")])? - lit(1.0))
                * lit(input.quantiles as f64)
                / col("value").count().over([col("signal_date")])?)
            .cast(DataType::UInt32)
                + lit(1u32))
            .cast(DataType::UInt32)
            .alias("quantile"),
        )
        .collect()?;

    let mut daily_frames = Vec::new();
    let mut group_frames = Vec::new();
    let mut summaries = Vec::new();
    for horizon in PREDICTION_HORIZONS {
        let joined = base
            .clone()
            .lazy()
            .join(
                input
                    .forward_returns
                    .clone()
                    .lazy()
                    .filter(col("horizon").eq(lit(horizon)))
                    .select([
                        col("signal_date"),
                        col("symbol_id"),
                        col("market"),
                        col("return"),
                    ]),
                keys.clone(),
                keys.clone(),
                JoinArgs::new(JoinType::Left),
            )
            .collect()?;
        let paired = col("value").is_not_null().and(col("return").is_not_null());
        let daily = joined
            .clone()
            .lazy()
            .group_by([col("signal_date")])
            .agg([
                correlation(col("value"), col("return"), false).alias("ic"),
                correlation(col("value"), col("return"), true).alias("rank_ic"),
                len().cast(DataType::UInt64).alias("universe_count"),
                col("value")
                    .count()
                    .cast(DataType::UInt64)
                    .alias("factor_count"),
                paired.cast(DataType::UInt64).sum().alias("paired_count"),
            ])
            .with_column(lit(horizon).cast(DataType::UInt32).alias("horizon"))
            .collect()?;

        // 保留每天所有组，包括没有样本的组；null 不会被当作零收益。
        let mut dates = Vec::new();
        let mut quantiles = Vec::new();
        for date in daily
            .column("signal_date")?
            .date()?
            .physical()
            .into_no_null_iter()
        {
            for quantile in 1..=input.quantiles as u32 {
                dates.push(date);
                quantiles.push(quantile);
            }
        }
        let grid = df!("signal_date" => dates, "quantile" => quantiles)?
            .lazy()
            .with_column(col("signal_date").cast(DataType::Date));
        let groups = joined
            .lazy()
            .filter(col("quantile").is_not_null())
            .group_by([col("signal_date"), col("quantile")])
            .agg([
                finite(col("return").mean()).alias("mean_return"),
                col("return")
                    .count()
                    .cast(DataType::UInt64)
                    .alias("sample_count"),
            ]);
        let groups = grid
            .join(
                groups,
                [col("signal_date"), col("quantile")],
                [col("signal_date"), col("quantile")],
                JoinArgs::new(JoinType::Left),
            )
            .with_columns([
                col("sample_count")
                    .fill_null(lit(0u64))
                    .cast(DataType::UInt64),
                lit(horizon).cast(DataType::UInt32).alias("horizon"),
            ])
            .collect()?;

        summaries.push(summarize(daily.clone().lazy(), horizon));
        daily_frames.push(daily.lazy());
        group_frames.push(groups.lazy());
    }

    let daily = concat(daily_frames, UnionArgs::default())?
        .sort(["signal_date", "horizon"], Default::default())
        .collect()?;
    let quantile_returns = concat(group_frames, UnionArgs::default())?
        .sort(["signal_date", "horizon", "quantile"], Default::default())
        .collect()?;
    let averages = quantile_returns
        .clone()
        .lazy()
        .group_by([col("horizon"), col("quantile")])
        .agg([
            finite(col("mean_return").mean()).alias("mean_return"),
            col("mean_return")
                .count()
                .cast(DataType::UInt64)
                .alias("period_count"),
        ]);
    // 即使输入完全为空，汇总也保留三个期限和所有组。
    let grid = df!(
        "horizon" => PREDICTION_HORIZONS.into_iter()
            .flat_map(|h| std::iter::repeat_n(h, input.quantiles)).collect::<Vec<_>>(),
        "quantile" => PREDICTION_HORIZONS.into_iter()
            .flat_map(|_| 1..=input.quantiles as u32).collect::<Vec<_>>()
    )?
    .lazy();
    let quantile_summary = grid
        .join(
            averages,
            [col("horizon"), col("quantile")],
            [col("horizon"), col("quantile")],
            JoinArgs::new(JoinType::Left),
        )
        .with_column(
            col("period_count")
                .fill_null(lit(0u64))
                .cast(DataType::UInt64),
        )
        .sort(["horizon", "quantile"], Default::default())
        .collect()?;
    let monotonicity = quantile_summary
        .clone()
        .lazy()
        .group_by([col("horizon")])
        .agg([correlation(col("quantile"), col("mean_return"), true).alias("monotonicity")]);
    let summary = concat(summaries, UnionArgs::default())?
        .join(
            monotonicity,
            [col("horizon")],
            [col("horizon")],
            JoinArgs::new(JoinType::Left),
        )
        .sort(["horizon"], Default::default())
        .collect()?;
    Ok(FactorBacktestOutput {
        summary,
        ic: daily
            .clone()
            .lazy()
            .select([
                col("signal_date"),
                col("horizon"),
                col("ic"),
                col("rank_ic"),
                col("paired_count").alias("sample_count"),
            ])
            .collect()?,
        coverage: daily.select([
            "signal_date",
            "horizon",
            "universe_count",
            "factor_count",
            "paired_count",
        ])?,
        quantile_returns,
        quantile_summary,
    })
}

fn summarize(daily: LazyFrame, horizon: u32) -> LazyFrame {
    let ic = col("ic");
    let same_direction = when(ic.clone().mean().gt(lit(0.0)))
        .then(ic.clone().gt(lit(0.0)).cast(DataType::Float64).mean())
        .when(ic.clone().mean().lt(lit(0.0)))
        .then(ic.clone().lt(lit(0.0)).cast(DataType::Float64).mean())
        .otherwise(lit(NULL));
    daily
        .select([
            ic.clone().mean().alias("ic_mean"),
            col("rank_ic").mean().alias("rank_ic_mean"),
            ic.clone().std(1).alias("ic_std"),
            ic.count().cast(DataType::UInt64).alias("ic_count"),
            col("rank_ic")
                .count()
                .cast(DataType::UInt64)
                .alias("rank_ic_count"),
            same_direction.alias("ic_same_direction_ratio"),
        ])
        .with_columns([
            lit(horizon).cast(DataType::UInt32).alias("horizon"),
            finite(col("ic_mean") / col("ic_std")).alias("icir"),
        ])
        .with_column(
            // ponytail: 普通 t 检验假设各期独立；需要稳健显著性时加入 HAC 标准误。
            finite(col("icir") * col("ic_count").cast(DataType::Float64).sqrt()).alias("ic_t_stat"),
        )
}
