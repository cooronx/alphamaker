use anyhow::Result;
use chrono::NaiveDate;
use polars::prelude::*;
use prismalpha::{
    backtest::FactorBacktestInput,
    domain::{DailyQuote, InstrumentType, Market, SecurityId, TradingLimits},
    research::{ResearchConfig, portfolio},
};

fn fixture(
    days: usize,
) -> Result<(
    ResearchConfig,
    DataFrame,
    FactorBacktestInput,
    Vec<DailyQuote>,
)> {
    let dates: Vec<_> = (0..days)
        .map(|i| NaiveDate::from_ymd_opt(2025, 1, 1).unwrap() + chrono::Duration::days(i as i64))
        .collect();
    let config: ResearchConfig = toml::from_str(&format!(
        "factor='alpha101.alpha003'\nstart='{}'\nend='{}'\nwrite_trades=true",
        dates[0],
        dates[days - 1]
    ))?;
    let calendar: Vec<_> = dates.iter().flat_map(|d| [*d; 3]).collect();
    let symbols: Vec<_> = dates.iter().flat_map(|_| ["A", "B", "C"]).collect();
    let prices = df!("date" => calendar.clone(), "symbol_id" => symbols.clone(), "market" => vec!["XSHE"; days * 3],
        "execution_open" => vec![100.0; days * 3], "adjusted_close" => vec![100.0; days * 3],
        "can_buy" => vec![true; days * 3], "can_sell" => vec![true; days * 3])?;
    let factors = df!("signal_date" => calendar.clone(), "symbol_id" => symbols.clone(), "market" => vec!["XSHE"; days * 3],
        "value" => dates.iter().flat_map(|_| [1.0, 1.0, 3.0]).collect::<Vec<_>>())?;
    let universe = factors.select(["signal_date", "symbol_id", "market"])?;
    let returns = df!("signal_date" => Vec::<NaiveDate>::new(), "symbol_id" => Vec::<String>::new(),
        "market" => Vec::<String>::new(), "horizon" => Vec::<u32>::new(),
        "entry_date" => Vec::<NaiveDate>::new(), "exit_date" => Vec::<NaiveDate>::new(), "return" => Vec::<f64>::new())?;
    let mut input = FactorBacktestInput::new(factors, returns, universe);
    input.quantiles = 2;
    let benchmark = dates
        .iter()
        .map(|&date| DailyQuote {
            date,
            security: SecurityId::new("000300", Market::Shanghai, InstrumentType::Index),
            open: Some(100.0),
            close: Some(100.0),
            high: Some(100.0),
            low: Some(100.0),
            volume: Some(1.0),
            amount: Some(100.0),
            vwap: None,
            outside_universe: false,
            limits: TradingLimits::default(),
        })
        .collect();
    Ok((config, prices, input, benchmark))
}

fn select(frame: &DataFrame, horizon: u32, quantile: u32) -> Result<DataFrame> {
    Ok(frame
        .clone()
        .lazy()
        .filter(
            col("horizon")
                .eq(lit(horizon))
                .and(col("quantile").eq(lit(quantile))),
        )
        .collect()?)
}

fn near(actual: f64, expected: f64) {
    assert!((actual - expected).abs() < 1e-10, "{actual} != {expected}");
}

#[test]
fn training_snapshot_roundtrips_scores_and_rejects_invalid_inputs() -> Result<()> {
    use prismalpha::research::dataset;
    use std::{
        fs,
        time::{SystemTime, UNIX_EPOCH},
    };
    let (config, mut prices, mut input, benchmark) = fixture(8)?;
    let symbols: Vec<_> = (0..8)
        .flat_map(|_| ["000001", "000002", "000003"])
        .collect();
    for frame in [&mut prices, &mut input.universe, &mut input.factor_values] {
        frame.with_column(Series::new("symbol_id".into(), symbols.clone()).into())?;
    }
    let root = std::env::temp_dir().join(format!(
        "prismalpha-scores-{}-{}",
        std::process::id(),
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
    ));
    let snapshot = root.join("snapshot");
    dataset::export(
        &config,
        &prices,
        &input.universe,
        &input.forward_returns,
        &benchmark,
        &snapshot,
    )?;
    let manifest = fs::read_to_string(snapshot.join("snapshot.toml"))?;
    assert!(!manifest.contains("ckdb") && !manifest.contains("pass"));
    assert!(
        dataset::export(
            &config,
            &prices,
            &input.universe,
            &input.forward_returns,
            &benchmark,
            &snapshot
        )
        .is_err()
    );
    let header = "signal_date,symbol,score,model_id\n";
    let rows: String = input
        .universe
        .column("signal_date")?
        .date()?
        .as_date_iter()
        .enumerate()
        .map(|(i, day)| format!("{},{}.XSHE,{},fixture\n", day.unwrap(), symbols[i], i % 3))
        .collect();
    let scores = root.join("scores.csv");
    fs::write(&scores, format!("{header}{rows}"))?;
    let values = dataset::read_scores(&scores)?;
    assert_eq!(values.column("symbol_id")?.str()?.get(0), Some("000001"));
    let output = root.join("backtest");
    dataset::backtest_scores(&snapshot, &scores, &output, 5)?;
    let summary = CsvReadOptions::default()
        .try_into_reader_with_file_path(Some(output.join("portfolio_summary.csv")))?
        .finish()?;
    assert_eq!(summary.height(), 10);
    assert!(
        summary
            .column("horizon")?
            .i64()?
            .into_no_null_iter()
            .all(|h| h == 5)
    );
    let mut duplicate = rows.clone();
    duplicate.push_str(rows.lines().next().unwrap());
    duplicate.push('\n');
    fs::write(&scores, format!("{header}{duplicate}"))?;
    assert!(dataset::backtest_scores(&snapshot, &scores, &root.join("duplicate"), 5).is_err());
    let missing: String = rows
        .lines()
        .filter(|r| !r.starts_with("2025-01-03"))
        .map(|r| format!("{r}\n"))
        .collect();
    fs::write(&scores, format!("{header}{missing}"))?;
    assert!(dataset::backtest_scores(&snapshot, &scores, &root.join("missing"), 5).is_err());
    fs::write(
        &scores,
        format!("{header}2025-01-01,000001.XSHE,NaN,fixture\n"),
    )?;
    assert!(dataset::read_scores(&scores).is_err());
    fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn fixed_shares_calendar_rebalances_and_benchmark_match_hand_calculation() -> Result<()> {
    let (mut config, mut prices, input, mut benchmark) = fixture(8)?;
    let mut open = vec![100.0; 24];
    let mut close = open.clone();
    close[3] = 110.0;
    for i in 2..8 {
        open[i * 3] = 120.0;
        close[i * 3] = 120.0;
    }
    prices.with_column(Series::new("execution_open".into(), open).into())?;
    prices.with_column(Series::new("adjusted_close".into(), close).into())?;
    benchmark[0].close = Some(999.0); // 建仓前的价格不参与收益。
    benchmark[1].open = Some(200.0);
    benchmark[1].close = Some(220.0);
    for bar in &mut benchmark[2..] {
        bar.close = Some(240.0);
    }
    let output = portfolio::run(&config, &prices, &input, &benchmark)?;
    let five = select(&output.daily, 5, 1)?;
    let nav = five.column("nav")?.f64()?;
    near(nav.get(0).unwrap(), 1.0);
    near(nav.get(1).unwrap(), 1.05);
    near(nav.get(2).unwrap(), 1.10);
    near(
        five.column("daily_return")?.f64()?.get(2).unwrap(),
        1.10 / 1.05 - 1.0,
    );
    let trades = select(&output.rebalance, 5, 1)?;
    let trade_dates: Vec<_> = trades
        .column("date")?
        .date()?
        .as_date_iter()
        .flatten()
        .collect();
    assert_eq!(
        trade_dates,
        [
            benchmark[1].date,
            benchmark[1].date,
            benchmark[6].date,
            benchmark[6].date
        ]
    );
    near(
        trades.column("before_weight")?.f64()?.get(2).unwrap(),
        0.6 / 1.1,
    );
    near(trades.column("after_weight")?.f64()?.get(2).unwrap(), 0.5);
    assert_eq!(select(&output.rebalance, 10, 1)?.height(), 2);
    near(output.benchmark.column("nav")?.f64()?.get(0).unwrap(), 1.0);
    near(output.benchmark.column("nav")?.f64()?.get(1).unwrap(), 1.1);
    near(output.benchmark.column("nav")?.f64()?.get(2).unwrap(), 1.2);
    let summary = select(&output.summary, 5, 1)?;
    // 第六日卖出 A 的超配部分恢复等权，印花税也会降低目标净资产。
    let final_nav = (1.1 - 0.6 * 0.0005) / (1.0 - 0.0005 / 2.0);
    near(
        summary.column("total_return")?.f64()?.get(0).unwrap(),
        final_nav - 1.0,
    );
    near(
        summary.column("relative_return")?.f64()?.get(0).unwrap(),
        final_nav / 1.2 - 1.0,
    );
    config.fee_rate = 0.01;
    let with_fees = portfolio::run(&config, &prices, &input, &benchmark)?;
    let trades = select(&with_fees.rebalance, 5, 1)?;
    for weight in trades.column("after_weight")?.f64()?.into_no_null_iter() {
        near(weight, 0.5);
    }
    Ok(())
}

#[test]
fn lag_fees_blocked_sales_and_stale_marks_preserve_cash_and_positions() -> Result<()> {
    let (mut config, mut prices, mut input, benchmark) = fixture(5)?;
    let factors: Vec<_> = (0..5)
        .flat_map(|i| {
            if i == 0 {
                [1.0, 1.0, 3.0]
            } else {
                [3.0, 3.0, 1.0]
            }
        })
        .collect();
    input
        .factor_values
        .with_column(Series::new("value".into(), factors).into())?;
    config.fee_rate = 0.01;
    let output = portfolio::run(&config, &prices, &input, &benchmark)?;
    let top = select(&output.daily, 1, 2)?;
    near(top.column("nav")?.f64()?.get(1).unwrap(), 1.0 / 1.01);
    near(
        top.column("nav")?.f64()?.get(2).unwrap(),
        0.9895 / 1.01_f64.powi(2),
    );
    let paid = top.column("fee")?.f64()?.sum().unwrap();
    near(top.column("nav")?.f64()?.get(4).unwrap() + paid, 1.0);
    near(top.column("turnover")?.f64()?.get(3).unwrap(), 0.0);
    assert_eq!(top.column("holding_count")?.u64()?.get(1), Some(1));
    assert_eq!(top.column("holding_count")?.u64()?.get(2), Some(2));
    let summary = select(&output.summary, 1, 2)?;
    near(
        summary.column("max_drawdown")?.f64()?.get(0).unwrap(),
        1.0 - 0.9895 / 1.01_f64.powi(2),
    );

    config.fee_rate = 0.0;
    let mut open = vec![Some(100.0); 15];
    let mut close = open.clone();
    open[8] = None;
    close[8] = None; // 卖出 C 的当天停牌，不能把它删除或当成零市值。
    open[11] = Some(110.0);
    close[11] = Some(110.0);
    prices.with_column(Series::new("execution_open".into(), open).into())?;
    prices.with_column(Series::new("adjusted_close".into(), close).into())?;
    let output = portfolio::run(&config, &prices, &input, &benchmark)?;
    let top = select(&output.daily, 1, 2)?;
    near(top.column("nav")?.f64()?.get(2).unwrap(), 1.0);
    near(top.column("fee")?.f64()?.get(2).unwrap(), 0.0); // 未成交不纳税。
    near(top.column("nav")?.f64()?.get(3).unwrap(), 1.1 * 0.9995);
    near(top.column("fee")?.f64()?.get(3).unwrap(), 1.1 * 0.0005);
    assert_eq!(top.column("stale_price_count")?.u64()?.get(2), Some(1));
    assert_eq!(top.column("holding_count")?.u64()?.get(2), Some(1));
    let trades = select(&output.rebalance, 1, 2)?;
    assert!(
        trades
            .column("status")?
            .str()?
            .iter()
            .any(|s| s == Some("blocked_sell"))
    );
    assert!(
        trades
            .column("status")?
            .str()?
            .iter()
            .any(|s| s == Some("partial"))
    );

    config.label_lag = 2;
    let delayed = portfolio::run(&config, &prices, &input, &benchmark)?;
    let top = select(&delayed.daily, 1, 2)?;
    near(top.column("nav")?.f64()?.get(1).unwrap(), 1.0);
    assert_eq!(top.column("holding_count")?.u64()?.get(1), Some(0));
    Ok(())
}

#[test]
fn sell_stamp_tax_applies_on_liquidation_but_not_buys_or_unchanged_holdings() -> Result<()> {
    let (mut config, prices, mut input, benchmark) = fixture(4)?;
    // 首日买入，下一日不换仓，再下一日信号为空而清仓。
    input.factor_values.with_column(
        Series::new(
            "value".into(),
            vec![
                Some(1.0),
                Some(1.0),
                Some(3.0),
                Some(1.0),
                Some(1.0),
                Some(3.0),
                None,
                None,
                None,
                None,
                None,
                None,
            ],
        )
        .into(),
    )?;
    for commission in [0.0, 0.0001] {
        config.fee_rate = commission;
        let output = portfolio::run(&config, &prices, &input, &benchmark)?;
        let top = select(&output.daily, 1, 2)?;
        let invested = 1.0 / (1.0 + commission);
        let final_nav = invested * (1.0 - commission - 0.0005);
        near(
            top.column("fee")?.f64()?.get(1).unwrap(),
            invested * commission,
        );
        near(top.column("fee")?.f64()?.get(2).unwrap(), 0.0);
        near(
            top.column("fee")?.f64()?.get(3).unwrap(),
            invested * (commission + 0.0005),
        );
        near(top.column("nav")?.f64()?.get(3).unwrap(), final_nav);
        near(top.column("cash_weight")?.f64()?.get(3).unwrap(), 1.0);
        assert_eq!(top.column("holding_count")?.u64()?.get(3), Some(0));
        let trades = select(&output.rebalance, 1, 2)?;
        near(trades.column("fee")?.f64()?.sum().unwrap() + final_nav, 1.0);
        let summary = select(&output.summary, 1, 2)?;
        near(
            summary.column("total_fees")?.f64()?.get(0).unwrap(),
            1.0 - final_nav,
        );
        near(output.benchmark.column("nav")?.f64()?.get(3).unwrap(), 1.0);
    }
    Ok(())
}

#[test]
fn empty_groups_blocked_buys_and_invalid_inputs_are_explicit() -> Result<()> {
    let (mut config, mut prices, mut input, mut benchmark) = fixture(4)?;
    let mut buy = vec![true; 12];
    buy[5] = false;
    prices.with_column(Series::new("can_buy".into(), buy).into())?;
    let output = portfolio::run(&config, &prices, &input, &benchmark)?;
    let top = select(&output.daily, 5, 2)?;
    assert!(
        top.column("cash_weight")?
            .f64()?
            .into_no_null_iter()
            .all(|x| x == 1.0)
    );
    assert!(
        select(&output.rebalance, 5, 2)?
            .column("status")?
            .str()?
            .iter()
            .all(|s| s == Some("blocked_buy"))
    );
    input
        .factor_values
        .with_column(Series::new("value".into(), vec![None::<f64>; 12]).into())?;
    let output = portfolio::run(&config, &prices, &input, &benchmark)?;
    assert_eq!(output.rebalance.height(), 0);
    assert!(
        output
            .daily
            .column("nav")?
            .f64()?
            .into_no_null_iter()
            .all(|x| x == 1.0)
    );
    assert_eq!(output.summary.column("sharpe")?.null_count(), 6);
    config.fee_rate = f64::NAN;
    assert!(portfolio::run(&config, &prices, &input, &benchmark).is_err());
    config.fee_rate = 0.0;
    benchmark.pop();
    let error = portfolio::run(&config, &prices, &input, &benchmark)
        .err()
        .unwrap();
    assert!(error.to_string().contains("missing benchmark close"));
    Ok(())
}

#[test]
fn multiple_benchmarks_keep_independent_nav_and_primary_summary() -> Result<()> {
    let (config, prices, input, mut bars) = fixture(3)?;
    let original = bars.clone();
    for (code, close) in [("000905", 110.0), ("000852", 90.0)] {
        bars.extend(original.iter().cloned().map(|mut bar| {
            bar.security.code = code.into();
            bar.close = Some(close);
            bar
        }));
    }
    let output = portfolio::run(&config, &prices, &input, &bars)?;
    assert_eq!(output.benchmark.height(), 9);
    for (code, expected) in [
        ("000300.XSHG", 1.0),
        ("000905.XSHG", 1.1),
        ("000852.XSHG", 0.9),
    ] {
        let series = output
            .benchmark
            .clone()
            .lazy()
            .filter(col("benchmark").eq(lit(code)))
            .collect()?;
        near(series.column("nav")?.f64()?.get(0).unwrap(), 1.0);
        near(series.column("nav")?.f64()?.get(1).unwrap(), expected);
        near(
            series.column("daily_return")?.f64()?.get(1).unwrap(),
            expected - 1.0,
        );
    }
    for value in output
        .summary
        .column("benchmark_return")?
        .f64()?
        .into_no_null_iter()
    {
        near(value, 0.0);
    }
    bars.pop();
    assert!(portfolio::run(&config, &prices, &input, &bars).is_err());
    Ok(())
}
