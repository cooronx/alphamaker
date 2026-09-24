use polars::prelude::*;
use prismalpha::backtest::{FactorBacktestInput, PREDICTION_HORIZONS, run};

#[test]
fn input_contract_accepts_sparse_data_and_rejects_invalid_records() -> PolarsResult<()> {
    let universe = df!(
        "signal_date" => [20_000, 20_000],
        "symbol_id" => ["000001", "000001"],
        "market" => ["XSHG", "XSHE"],
    )?
    .lazy()
    .with_column(col("signal_date").cast(DataType::Date))
    .collect()?;
    let mut factors = universe.clone();
    factors.with_column(Series::new("value".into(), [Some(1.0), None]).into())?;
    let returns = universe
        .clone()
        .lazy()
        .with_columns([
            lit(1u32).cast(DataType::UInt32).alias("horizon"),
            lit(20_001).cast(DataType::Date).alias("entry_date"),
            lit(20_002).cast(DataType::Date).alias("exit_date"),
            lit(0.01).alias("return"),
        ])
        .collect()?;
    let input = FactorBacktestInput {
        factor_values: factors,
        forward_returns: returns,
        universe,
        quantiles: 5,
    };
    input.validate()?;

    let mut changed = input.clone();
    changed.forward_returns = changed.forward_returns.slice(0, 1);
    changed.validate()?; // 缺少未来收益不能使输入无效。
    changed.factor_values = changed.factor_values.clear();
    changed.forward_returns = changed.forward_returns.clear();
    changed.universe = changed.universe.clear();
    changed.validate()?;

    let mut changed = input.clone();
    changed
        .forward_returns
        .with_column(Series::new("horizon".into(), [1u32, 5]).into())?;
    changed
        .forward_returns
        .with_column(Series::new("market".into(), ["XSHG"; 2]).into())?;
    changed.forward_returns.with_column(
        Series::new("exit_date".into(), [20_002, 20_006])
            .cast(&DataType::Date)?
            .into(),
    )?;
    changed.validate()?; // 同一证券同一天允许多个持有期。

    let mut changed = input.clone();
    changed.quantiles = 1;
    assert!(changed.validate().is_err());
    for table in ["factor_values", "forward_returns", "universe"] {
        let mut changed = input.clone();
        let frame = match table {
            "factor_values" => &mut changed.factor_values,
            "forward_returns" => &mut changed.forward_returns,
            _ => &mut changed.universe,
        };
        frame.vstack_mut(&frame.slice(0, 1))?;
        assert!(changed.validate().is_err(), "{table}");
    }
    for replacement in [
        Series::new("value".into(), [f64::NAN, 1.0]),
        Series::new("value".into(), [f64::INFINITY, 1.0]),
        Series::new("value".into(), [1i32, 2]),
        Series::new("symbol_id".into(), [Some("000001"), None]),
        Series::new("market".into(), ["XSHG", " "]),
    ] {
        let mut changed = input.clone();
        changed.factor_values.with_column(replacement.into())?;
        assert!(changed.validate().is_err());
    }
    for replacement in [
        Series::new("horizon".into(), [0u32, 1]),
        Series::new("entry_date".into(), [20_000, 20_001]).cast(&DataType::Date)?,
        Series::new("exit_date".into(), [20_001, 20_002]).cast(&DataType::Date)?,
        Series::new("return".into(), [f64::NEG_INFINITY, 0.01]),
    ] {
        let mut changed = input.clone();
        changed.forward_returns.with_column(replacement.into())?;
        assert!(changed.validate().is_err());
    }
    let mut changed = input;
    changed.factor_values.drop_in_place("value")?;
    assert!(changed.validate().is_err());
    Ok(())
}

fn close(frame: &DataFrame, column: &str, row: usize, expected: f64) -> PolarsResult<()> {
    let actual = frame.column(column)?.f64()?.get(row).unwrap();
    assert!(
        (actual - expected).abs() < 1e-10,
        "{column}[{row}]: {actual} != {expected}"
    );
    Ok(())
}

#[test]
fn metrics_match_hand_calculated_three_day_example() -> PolarsResult<()> {
    let factors = df!(
        "signal_date" => (20_000..20_003).flat_map(|d| [d; 10]).collect::<Vec<_>>(),
        // 同代码不同市场，确保按复合键对齐。
        "symbol_id" => (0..30).map(|i| format!("{:06}", (i % 10) / 2)).collect::<Vec<_>>(),
        "market" => (0..30).map(|i| if i % 2 == 0 { "XSHG" } else { "XSHE" }).collect::<Vec<_>>(),
        "value" => (0..30).map(|i| (i % 10 + 1) as f64).collect::<Vec<_>>()
    )?
    .lazy()
    .with_column(col("signal_date").cast(DataType::Date))
    .collect()?;
    let mut labels = Vec::new();
    for horizon in PREDICTION_HORIZONS {
        let daily_return = when(col("signal_date").cast(DataType::Int32).eq(lit(20_001)))
            .then(-col("value") * lit(0.01))
            .otherwise(col("value") * lit(0.01));
        let returns = match horizon {
            1 => daily_return,
            5 => daily_return * lit(-2.0),
            _ => lit(0.02),
        };
        labels.push(
            factors.clone().lazy().with_columns([
                lit(horizon).cast(DataType::UInt32).alias("horizon"),
                (col("signal_date").cast(DataType::Int32) + lit(1))
                    .cast(DataType::Date)
                    .alias("entry_date"),
                (col("signal_date").cast(DataType::Int32) + lit(1 + horizon as i32))
                    .cast(DataType::Date)
                    .alias("exit_date"),
                returns.alias("return"),
            ]),
        );
    }
    let returns = concat(labels, UnionArgs::default())?
        .sort(
            ["signal_date", "symbol_id", "market"],
            SortMultipleOptions::default().with_order_descending(true),
        )
        .collect()?;
    let universe = factors.select(["signal_date", "symbol_id", "market"])?;
    let mut input = FactorBacktestInput::new(factors, returns, universe);
    assert_eq!(input.quantiles, 10);
    let output = run(&input)?;
    assert_eq!(output.summary.height(), 3);
    assert_eq!(output.ic.height(), 9);
    assert_eq!(output.quantile_returns.height(), 90);
    assert_eq!(output.quantile_summary.height(), 30);
    for (row, sign) in [(0, 1.0), (1, -1.0)] {
        close(&output.summary, "rank_ic_mean", row, sign / 3.0)?;
        close(&output.summary, "rank_ic_std", row, (4.0_f64 / 3.0).sqrt())?;
        close(
            &output.summary,
            "rank_ic_positive_ratio",
            row,
            if sign > 0.0 { 2.0 / 3.0 } else { 1.0 / 3.0 },
        )?;
        close(&output.summary, "rank_icir", row, sign / 12.0_f64.sqrt())?;
        assert_eq!(
            output.summary.column("regression_t_mean")?.f64()?.get(row),
            None
        );
        close(
            &output.summary,
            "rank_ic_same_direction_ratio",
            row,
            2.0 / 3.0,
        )?;
        close(&output.summary, "monotonicity", row, sign)?;
        assert_eq!(
            output.summary.column("rank_ic_count")?.u64()?.get(row),
            Some(3)
        );
    }
    for column in [
        "rank_ic_mean",
        "rank_ic_std",
        "rank_ic_positive_ratio",
        "rank_icir",
        "regression_t_mean",
        "rank_ic_same_direction_ratio",
        "monotonicity",
    ] {
        assert_eq!(
            output.summary.column(column)?.f64()?.get(2),
            None,
            "{column}"
        );
    }
    assert_eq!(
        output.summary.column("rank_ic_count")?.u64()?.get(2),
        Some(0)
    );
    for group in 0..10 {
        close(
            &output.quantile_summary,
            "mean_return",
            group,
            (group + 1) as f64 / 300.0,
        )?;
        close(
            &output.quantile_summary,
            "mean_return",
            10 + group,
            -(group as f64 + 1.0) / 150.0,
        )?;
        close(&output.quantile_summary, "mean_return", 20 + group, 0.02)?;
    }
    assert!(
        output
            .coverage
            .column("paired_count")?
            .u64()?
            .into_no_null_iter()
            .all(|n| n == 10)
    );

    // 只有正向的两天，Rank IC 标准差为零；完全拟合的回归 t 也为空。
    input.universe = input
        .universe
        .lazy()
        .filter(col("signal_date").cast(DataType::Int32).neq(lit(20_001)))
        .collect()?;
    let output = run(&input)?;
    close(&output.summary, "rank_ic_mean", 0, 1.0)?;
    assert_eq!(output.summary.column("rank_icir")?.f64()?.get(0), None);
    assert_eq!(
        output.summary.column("regression_t_mean")?.f64()?.get(0),
        None
    );
    Ok(())
}

#[test]
fn ties_missing_labels_and_empty_inputs_preserve_research_population() -> PolarsResult<()> {
    let factors = df!(
        "signal_date" => [20_000; 6],
        "symbol_id" => ["a", "b", "c", "d", "e", "outside"],
        "market" => ["XSHE"; 6],
        "value" => [Some(1.0), Some(1.0), Some(3.0), Some(4.0), None, Some(999.0)]
    )?
    .lazy()
    .with_column(col("signal_date").cast(DataType::Date))
    .collect()?;
    let mut returns = factors
        .clone()
        .lazy()
        .with_columns([
            lit(1).cast(DataType::UInt32).alias("horizon"),
            lit(20_001).cast(DataType::Date).alias("entry_date"),
            lit(20_002).cast(DataType::Date).alias("exit_date"),
        ])
        .collect()?;
    returns.with_column(
        Series::new(
            "return".into(),
            [
                Some(0.01),
                Some(0.02),
                Some(0.04),
                None,
                Some(9.99),
                Some(-9.99),
            ],
        )
        .into(),
    )?;
    let universe = factors
        .select(["signal_date", "symbol_id", "market"])?
        .slice(0, 5);
    let mut input = FactorBacktestInput::new(factors, returns, universe);
    input.quantiles = 4;
    let output = run(&input)?;
    close(&output.summary, "rank_ic_mean", 0, 3.0_f64.sqrt() / 2.0)?;
    close(&output.summary, "monotonicity", 0, 1.0)?;
    close(&output.summary, "rank_ic_same_direction_ratio", 0, 1.0)?;
    close(&output.summary, "rank_ic_positive_ratio", 0, 1.0)?;
    assert_eq!(output.summary.column("rank_ic_std")?.f64()?.get(0), None);
    close(
        &output.summary,
        "regression_t_mean",
        0,
        5.0 / 3.0_f64.sqrt(),
    )?;
    assert_eq!(
        output.coverage.column("universe_count")?.u64()?.get(0),
        Some(5)
    );
    assert_eq!(
        output.coverage.column("factor_count")?.u64()?.get(0),
        Some(4)
    );
    assert_eq!(
        output.coverage.column("paired_count")?.u64()?.get(0),
        Some(3)
    );
    close(&output.quantile_returns, "mean_return", 0, 0.015)?;
    close(&output.quantile_returns, "mean_return", 2, 0.04)?;
    for row in [1, 3] {
        assert_eq!(
            output
                .quantile_returns
                .column("mean_return")?
                .f64()?
                .get(row),
            None
        );
        assert_eq!(
            output
                .quantile_returns
                .column("sample_count")?
                .u64()?
                .get(row),
            Some(0)
        );
    }
    // 没有 5/10 日标签时保留期限，不能重复使用 1 日收益。
    for row in [1, 2] {
        assert_eq!(
            output.summary.column("rank_ic_count")?.u64()?.get(row),
            Some(0)
        );
        assert_eq!(output.summary.column("monotonicity")?.f64()?.get(row), None);
    }
    input
        .factor_values
        .with_column(Series::new("value".into(), [None::<f64>; 6]).into())?;
    let output = run(&input)?;
    assert_eq!(output.ic.column("rank_ic")?.null_count(), 3);
    assert_eq!(
        output.quantile_returns.column("mean_return")?.null_count(),
        12
    );
    input.factor_values = input.factor_values.clear();
    input.forward_returns = input.forward_returns.clear();
    input.universe = input.universe.clear();
    let output = run(&input)?;
    assert_eq!(output.ic.height(), 0);
    assert_eq!(output.quantile_returns.height(), 0);
    assert_eq!(output.summary.height(), 3);
    assert_eq!(output.summary.column("rank_ic_mean")?.null_count(), 3);
    assert_eq!(output.summary.column("rank_ic_std")?.null_count(), 3);
    assert_eq!(
        output
            .summary
            .column("rank_ic_positive_ratio")?
            .null_count(),
        3
    );
    assert_eq!(output.quantile_summary.height(), 12);
    assert_eq!(
        output.quantile_summary.column("mean_return")?.null_count(),
        12
    );
    Ok(())
}

#[test]
fn daily_regression_t_matches_ols_and_averages_dates_equally() -> PolarsResult<()> {
    let factors = df!(
        "signal_date" => (20_000..20_006).flat_map(|d| [d; 4]).collect::<Vec<_>>(),
        "symbol_id" => (0..24).map(|i| (i % 4).to_string()).collect::<Vec<_>>(),
        "market" => ["XSHE"; 24],
        "value" => [
            Some(0.0), Some(1.0), Some(2.0), Some(3.0),
            Some(0.0), Some(1.0), Some(2.0), Some(100.0),
            Some(0.0), Some(1.0), None, Some(100.0),
            Some(1.0), Some(1.0), Some(1.0), Some(1.0),
            Some(0.0), Some(1.0), Some(2.0), Some(3.0),
            Some(0.0), Some(1.0), Some(2.0), Some(3.0),
        ]
    )?
    .lazy()
    .with_column(col("signal_date").cast(DataType::Date))
    .collect()?;
    let mut returns = factors
        .clone()
        .lazy()
        .with_columns([
            lit(1u32).cast(DataType::UInt32).alias("horizon"),
            (col("signal_date").cast(DataType::Int32) + lit(1))
                .cast(DataType::Date)
                .alias("entry_date"),
            (col("signal_date").cast(DataType::Int32) + lit(2))
                .cast(DataType::Date)
                .alias("exit_date"),
        ])
        .collect()?;
    returns.with_column(
        Series::new(
            "return".into(),
            [
                Some(1.0),
                Some(2.0),
                Some(2.0),
                Some(4.0),
                Some(3.0),
                Some(1.0),
                Some(2.0),
                None,
                Some(0.0),
                Some(1.0),
                Some(100.0),
                None,
                Some(0.0),
                Some(1.0),
                Some(2.0),
                Some(3.0),
                Some(1.0),
                Some(1.0),
                Some(1.0),
                Some(1.0),
                Some(1.0),
                Some(3.0),
                Some(5.0),
                Some(7.0),
            ],
        )
        .into(),
    )?;
    let universe = factors.select(["signal_date", "symbol_id", "market"])?;
    let output = run(&FactorBacktestInput::new(factors, returns, universe))?;
    let daily = output
        .ic
        .clone()
        .lazy()
        .filter(col("horizon").eq(lit(1u32)))
        .collect()?;
    // 第一天 OLS: beta=0.9, intercept=0.9, SSE=0.7, SE(beta)=sqrt(0.07)。
    // 第二天 OLS: beta=-0.5, intercept=2.5, SSE=1.5, SE(beta)=sqrt(0.75)。
    let first_t = 9.0 / 7.0_f64.sqrt();
    let second_t = -1.0 / 3.0_f64.sqrt();
    close(&daily, "regression_t", 0, first_t)?;
    close(&daily, "regression_t", 1, second_t)?;
    for row in 2..6 {
        assert_eq!(daily.column("regression_t")?.f64()?.get(row), None);
    }
    close(
        &output.summary,
        "regression_t_mean",
        0,
        (first_t + second_t) / 2.0,
    )?;
    assert_eq!(
        output.summary.column("regression_t_count")?.u64()?.get(0),
        Some(2)
    );
    // 第一天秩相关为 3/sqrt(10)，不同于原值的 Pearson 相关。
    close(&daily, "rank_ic", 0, 3.0 / 10.0_f64.sqrt())?;
    assert!(output.ic.column("ic").is_err());
    for removed in [
        "ic_mean",
        "ic_std",
        "icir",
        "ic_t_stat",
        "ic_positive_ratio",
    ] {
        assert!(output.summary.column(removed).is_err());
    }
    Ok(())
}
