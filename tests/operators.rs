use polars::prelude::*;
use prismalpha::operators as op;

fn values(df: &DataFrame, name: &str, expected: &[Option<f64>]) -> PolarsResult<()> {
    let column = df.column(name)?.f64()?;
    let actual: Vec<_> = (0..column.len()).map(|i| column.get(i)).collect();
    assert_eq!(actual.len(), expected.len(), "{name}");
    for (i, (actual, expected)) in actual.iter().zip(expected).enumerate() {
        match (actual, expected) {
            (Some(a), Some(b)) => assert!((a - b).abs() < 1e-10, "{name}[{i}]: {a} != {b}"),
            _ => assert_eq!(actual, expected, "{name}[{i}]"),
        }
    }
    Ok(())
}

#[test]
fn normalized_top_rank_is_exactly_one() -> PolarsResult<()> {
    for n in [49, 98, 2302, 2311] {
        let data = df!("x" => (1..=n).map(|v| v as f64).collect::<Vec<_>>())?
            .lazy()
            .select([op::rank(col("x")).alias("rank")])
            .collect()?;
        assert_eq!(data.column("rank")?.f64()?.get(n - 1), Some(1.0), "n={n}");
    }
    Ok(())
}

#[test]
fn rolling_correlation_constant_tail_is_independent_of_earlier_history() -> PolarsResult<()> {
    for step in 1..=40 {
        let mut x: Vec<_> = (0..2000)
            .map(|i| {
                if i == 0 {
                    None
                } else {
                    Some((i * step % 3137) as f64 / 3137.0)
                }
            })
            .collect();
        let y: Vec<_> = (0..2000).map(|i| (i * 53 % 3571) as f64 / 3571.0).collect();
        x[1990..].fill(Some(1.0));
        let data = df!("x" => x, "y" => y)?;
        let calc = |data: DataFrame| {
            data.lazy()
                .select([op::correlation(col("x"), col("y"), 10.0)?.alias("corr")])
                .collect()
        };
        let full = calc(data.clone())?;
        let tail = calc(data.slice(1990, 10))?;
        assert_eq!(tail.column("corr")?.f64()?.get(9), None);
        assert_eq!(full.column("corr")?.f64()?.get(1999), None, "step {step}");
    }
    Ok(())
}

#[test]
fn rolling_operators_match_hand_calculated_windows() -> PolarsResult<()> {
    let df = df!("x" => [3, 1, 3, -2, 0, 4], "y" => [6, 2, 6, -4, 0, 8])?
        .lazy()
        .select([
            op::delay(col("x"), 1.9)?.alias("lag"),
            op::delta(col("x"), 1.9)?.alias("delta"),
            op::ts_min(col("x"), 3.9)?.alias("min"),
            op::ts_max(col("x"), 3.9)?.alias("max"),
            op::sum(col("x"), 3.9)?.alias("sum"),
            op::ts_mean(col("x"), 3.9)?.alias("mean"),
            op::stddev(col("x"), 3.9)?.alias("std"),
            op::ts_rank(col("x"), 3.9)?.alias("rank"),
            op::ts_argmax(col("x"), 3.9)?.alias("argmax"),
            op::ts_argmin(col("x"), 3.9)?.alias("argmin"),
            op::product(col("x"), 3.9)?.alias("product"),
            op::decay_linear(col("x"), 3.9)?.alias("decay"),
            op::correlation(col("x"), col("y"), 3.9)?.alias("corr"),
            op::covariance(col("x"), col("y"), 3.9)?.alias("cov"),
        ])
        .collect()?;
    values(
        &df,
        "lag",
        &[None, Some(3.), Some(1.), Some(3.), Some(-2.), Some(0.)],
    )?;
    values(
        &df,
        "delta",
        &[None, Some(-2.), Some(2.), Some(-5.), Some(2.), Some(4.)],
    )?;
    for (name, tail) in [
        ("min", [1., -2., -2., -2.]),
        ("max", [3., 3., 3., 4.]),
        ("sum", [7., 2., 1., 2.]),
        ("mean", [7. / 3., 2. / 3., 1. / 3., 2. / 3.]),
        (
            "std",
            [
                (4_f64 / 3.).sqrt(),
                (19_f64 / 3.).sqrt(),
                (19_f64 / 3.).sqrt(),
                (28_f64 / 3.).sqrt(),
            ],
        ),
        ("rank", [2.5, 1., 2., 3.]),
        ("argmax", [1., 2., 1., 3.]),
        ("argmin", [2., 3., 2., 1.]),
        ("product", [9., -6., 0., 0.]),
        ("decay", [14. / 6., 1. / 6., -1. / 6., 10. / 6.]),
        ("corr", [1., 1., 1., 1.]),
        ("cov", [8. / 3., 38. / 3., 38. / 3., 56. / 3.]),
    ] {
        let expected: Vec<_> = [None, None].into_iter().chain(tail.map(Some)).collect();
        values(&df, name, &expected)?;
    }
    Ok(())
}

#[test]
fn cross_sections_exclude_invalid_values_and_unknown_industries() -> PolarsResult<()> {
    let df = df!(
        "date" => [1, 1, 1, 1, 2, 2, 2, 2, 3, 3],
        "industry" => [Some("a"), Some("a"), Some("b"), None, Some("a"), Some("a"), Some("b"), Some("b"), Some("a"), Some("a")],
        "x" => [1., 1., 4., 100., -2., 0., 2., f64::NAN, 0., 0.]
    )?.lazy().select([
        op::rank(col("x")).over([col("date")])?.alias("rank"),
        op::scale(col("x"), 1.)?.over([col("date")])?.alias("scale"),
        op::indneutralize(col("x"), &[col("date"), col("industry")])?.alias("neutral"),
        op::signed_power(col("x"), lit(0.5)).alias("power"),
    ]).collect()?;
    values(
        &df,
        "rank",
        &[
            Some(0.375),
            Some(0.375),
            Some(0.75),
            Some(1.),
            Some(1. / 3.),
            Some(2. / 3.),
            Some(1.),
            None,
            Some(0.75),
            Some(0.75),
        ],
    )?;
    values(
        &df,
        "scale",
        &[
            Some(1. / 106.),
            Some(1. / 106.),
            Some(4. / 106.),
            Some(100. / 106.),
            Some(-0.5),
            Some(0.),
            Some(0.5),
            None,
            None,
            None,
        ],
    )?;
    values(
        &df,
        "neutral",
        &[
            Some(0.),
            Some(0.),
            Some(0.),
            None,
            Some(-1.),
            Some(1.),
            Some(0.),
            None,
            Some(0.),
            Some(0.),
        ],
    )?;
    values(
        &df,
        "power",
        &[
            Some(1.),
            Some(1.),
            Some(2.),
            Some(10.),
            Some(-2_f64.sqrt()),
            Some(0.),
            Some(2_f64.sqrt()),
            None,
            Some(0.),
            Some(0.),
        ],
    )?;
    Ok(())
}

#[test]
fn missing_windows_recover_and_undefined_results_stay_null() -> PolarsResult<()> {
    let df = df!(
        "x" => [None, Some(2.), Some(f64::NAN), Some(4.), Some(f64::INFINITY), Some(-2.), Some(3.), Some(4.)],
        "constant" => [1.; 8]
    )?.lazy().select([
        op::sum(col("x"), 3.)?.alias("sum"),
        op::ts_rank(col("x"), 3.)?.alias("rank"),
        op::ts_argmax(col("x"), 3.)?.alias("argmax"),
        op::ts_argmin(col("x"), 3.)?.alias("argmin"),
        op::product(col("x"), 3.)?.alias("product"),
        op::decay_linear(col("x"), 3.)?.alias("decay"),
        op::correlation(col("x"), col("constant"), 3.)?.alias("constant_corr"),
        op::covariance(col("x"), col("constant"), 3.)?.alias("cov"),
        op::stddev(col("x"), 1.)?.alias("singleton_std"),
        op::product(col("x"), 20.)?.alias("short"),
    ]).collect()?;
    for (name, value) in [
        ("sum", 5.),
        ("rank", 3.),
        ("argmax", 3.),
        ("argmin", 1.),
        ("product", -24.),
        ("decay", 16. / 6.),
        ("cov", 0.),
    ] {
        let mut expected = vec![None; 8];
        expected[7] = Some(value);
        values(&df, name, &expected)?;
    }
    for name in ["constant_corr", "singleton_std", "short"] {
        values(&df, name, &[None; 8])?;
    }
    for days in [
        f64::NAN,
        f64::INFINITY,
        -1.,
        0.,
        0.9,
        IdxSize::MAX as f64 + 1.,
    ] {
        assert!(op::sum(col("x"), days).is_err());
        assert!(op::product(col("x"), days).is_err());
        assert!(op::correlation(col("x"), col("x"), days).is_err());
    }
    assert!(op::delay(col("x"), -1.).is_err());
    assert!(op::delay(col("x"), 0.).is_ok());
    assert!(op::scale(col("x"), f64::NAN).is_err());
    assert!(op::indneutralize(col("x"), &[]).is_err());
    Ok(())
}

#[test]
fn staged_formula_preserves_security_boundaries_and_warmup() -> PolarsResult<()> {
    // Same local code on two exchanges, interleaved and reverse chronological.
    let df = df!(
        "symbol_id" => ["000001"; 8],
        "market" => ["SH", "SZ", "SH", "SZ", "SH", "SZ", "SH", "SZ"],
        "instrument_type" => [1; 8],
        "date" => [4, 4, 3, 3, 2, 2, 1, 1],
        "close" => [8., 10., 4., 13., 2., 15., 1., 16.]
    )?
    .lazy()
    .sort(["date"], Default::default())
    .with_column(
        op::delta(col("close"), 1.)?
            .over([col("symbol_id"), col("market"), col("instrument_type")])?
            .alias("change"),
    )
    .with_column(op::rank(col("change")).over([col("date")])?.alias("rank"))
    .with_column(
        op::decay_linear(col("rank"), 2.)?
            .over([col("symbol_id"), col("market"), col("instrument_type")])?
            .alias("decay"),
    )
    .sort(["market", "date"], Default::default())
    .collect()?;
    values(
        &df,
        "change",
        &[
            None,
            Some(1.),
            Some(2.),
            Some(4.),
            None,
            Some(-1.),
            Some(-2.),
            Some(-3.),
        ],
    )?;
    values(
        &df,
        "decay",
        &[
            None,
            None,
            Some(1.),
            Some(1.),
            None,
            None,
            Some(0.5),
            Some(0.5),
        ],
    )?;
    Ok(())
}
