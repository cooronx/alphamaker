//! 本地行情 -> alpha101::alpha001 -> backtest::run；2025 年研究回测。
//! 运行：POLARS_MAX_THREADS=8 cargo run --example backtest_alpha001

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    sync::Arc,
};

use chrono::NaiveDate;
use polars::prelude::*;
use prismalpha::{
    alpha101::alpha001,
    backtest::{self, FactorBacktestInput, PREDICTION_HORIZONS},
};

const OUTPUT: &str = ".data/backtests/alpha001_2025";

fn sample_dates() -> Expr {
    col("date")
        .gt_eq(lit(NaiveDate::from_ymd_opt(2025, 1, 1).unwrap()))
        .and(col("date").lt_eq(lit(NaiveDate::from_ymd_opt(2025, 12, 31).unwrap())))
}

fn adjustment(events: &[(i32, f64)], date: i32) -> f64 {
    let end = events.partition_point(|(day, _)| *day <= date);
    if end == 0 { 1.0 } else { events[end - 1].1 }
}

/// 使用完整交易日网格移位；价格缺失保留 null，不跨过停牌日寻找成交价。
fn labels(panel: LazyFrame, horizon: u32) -> PolarsResult<LazyFrame> {
    let keys = [col("symbol_id"), col("market")];
    Ok(panel
        .with_columns([
            col("adjusted_open")
                .shift(lit(-1i64))
                .over(keys.clone())?
                .alias("entry_open"),
            col("adjusted_open")
                .shift(lit(-i64::from(horizon) - 1))
                .over(keys.clone())?
                .alias("exit_open"),
            col("date")
                .shift(lit(-1i64))
                .over(keys.clone())?
                .alias("entry_date"),
            col("date")
                .shift(lit(-i64::from(horizon) - 1))
                .over(keys)?
                .alias("exit_date"),
        ])
        .filter(sample_dates().and(col("eligible")))
        .filter(
            col("entry_date")
                .is_not_null()
                .and(col("exit_date").is_not_null()),
        )
        .select([
            col("date").alias("signal_date"),
            col("symbol_id"),
            col("market"),
            lit(horizon).cast(DataType::UInt32).alias("horizon"),
            col("entry_date"),
            col("exit_date"),
            (col("exit_open") / col("entry_open") - lit(1.0)).alias("return"),
        ]))
}

fn main() -> PolarsResult<()> {
    fs::create_dir_all(OUTPUT)?;
    let scans = [
        ".data/stock_daily/2024/stock_daily_distributed_202411.parquet",
        ".data/stock_daily/2024/stock_daily_distributed_202412.parquet",
        ".data/stock_daily/2025/stock_daily_distributed_2025*.parquet",
        ".data/stock_daily/2026/stock_daily_distributed_202601.parquet",
    ]
    .into_iter()
    .map(|path| LazyFrame::scan_parquet(path.into(), ScanArgsParquet::default()))
    .collect::<PolarsResult<Vec<_>>>()?;
    let raw = concat(scans, UnionArgs::default())?
        .select([
            col("symbol_id"),
            col("date"),
            col("open").cast(DataType::Float64),
            col("close").cast(DataType::Float64),
            col("volume").cast(DataType::Float64),
        ])
        .collect()?;
    polars_ensure!(!raw.select(["symbol_id", "date"])?.is_duplicated()?.any(), Duplicate: "duplicate daily bars");
    polars_ensure!(raw.columns().iter().all(|c| c.null_count() == 0), InvalidOperation: "source bars contain nulls");
    let symbols = raw.column("symbol_id")?.str()?;
    let dates = raw.column("date")?.date()?.physical();
    // ponytail: 本地无独立日历，三个活跃参考证券的日期必须一致；正式数据接入时改用交易日表。
    let calendar_for = |symbol| -> BTreeSet<i32> {
        (0..raw.height())
            .filter(|&i| symbols.get(i) == Some(symbol))
            .map(|i| dates.get(i).unwrap())
            .collect()
    };
    let calendar = calendar_for("000001.XSHE");
    polars_ensure!(!calendar.is_empty() && calendar == calendar_for("600000.XSHG")
        && calendar == calendar_for("601398.XSHG"), InvalidOperation: "reference trading calendars disagree");
    let calendar: Vec<_> = calendar.into_iter().collect();
    let calendar_index: BTreeMap<_, _> =
        calendar.iter().enumerate().map(|(i, &d)| (d, i)).collect();

    let schema = Schema::from_iter([
        ("name".into(), DataType::String),
        ("symbol_id".into(), DataType::String),
        ("market".into(), DataType::Int64),
        ("factor_date".into(), DataType::String),
        ("factor".into(), DataType::Float64),
    ]);
    let events = LazyCsvReader::new(".data/adjusting_factor.csv".into())
        .with_has_header(false)
        .with_schema(Some(Arc::new(schema)))
        .finish()?
        .with_column(
            col("factor_date")
                .str()
                .to_datetime(
                    None,
                    None,
                    StrptimeOptions {
                        format: Some("%Y-%m-%d %H:%M:%S".into()),
                        ..Default::default()
                    },
                    lit("raise"),
                )
                .dt()
                .date()
                .alias("date"),
        )
        .sort(["symbol_id", "date"], Default::default())
        .collect()?;
    let mut adjustments: BTreeMap<&str, Vec<(i32, f64)>> = BTreeMap::new();
    for i in 0..events.height() {
        let symbol = events.column("symbol_id")?.str()?.get(i).unwrap();
        let day = events.column("date")?.date()?.physical().get(i).unwrap();
        let factor = events.column("factor")?.f64()?.get(i).unwrap();
        polars_ensure!(factor.is_finite() && factor > 0.0, InvalidOperation: "invalid adjustment factor");
        let records = adjustments.entry(symbol).or_default();
        polars_ensure!(records.last().is_none_or(|&(date, _)| date < day), Duplicate: "duplicate adjustment date");
        records.push((day, factor));
    }

    let opens = raw.column("open")?.f64()?;
    let closes = raw.column("close")?.f64()?;
    let volumes = raw.column("volume")?.f64()?;
    let mut stocks: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    let mut noncalendar = 0usize;
    let mut unsupported = 0usize;
    for i in 0..raw.height() {
        if !calendar_index.contains_key(&dates.get(i).unwrap()) {
            noncalendar += 1;
            continue;
        }
        let symbol = symbols.get(i).unwrap();
        // 复权源不含科创板/北交所；只纳入已覆盖的沪深主板和创业板常规代码。
        if ![
            "000", "001", "002", "003", "300", "301", "600", "601", "603", "605",
        ]
        .iter()
        .any(|prefix| symbol.starts_with(prefix))
            || !(symbol.ends_with(".XSHG") || symbol.ends_with(".XSHE"))
        {
            unsupported += 1;
            continue;
        }
        stocks.entry(symbol).or_default().push(i);
    }
    let mut panel_dates = Vec::new();
    let mut panel_symbols = Vec::new();
    let mut panel_markets = Vec::new();
    let mut panel_closes = Vec::new();
    let mut panel_opens = Vec::new();
    let mut panel_returns = Vec::new();
    let mut eligible = Vec::new();
    let mut no_adjustment = 0usize;
    for (&symbol, rows) in &stocks {
        let (code, market) = symbol.split_once('.').unwrap();
        let records = adjustments.get(symbol).map(Vec::as_slice).unwrap_or(&[]);
        if records.is_empty() {
            no_adjustment += 1;
        }
        // 仅以预热起点已知的累计因子归一化，禁止使用回测末日或未来复权因子。
        let anchor = adjustment(records, calendar[0]);
        let mut close = vec![None; calendar.len()];
        let mut open = vec![None; calendar.len()];
        for &row in rows {
            let date = dates.get(row).unwrap();
            let day = calendar_index[&date];
            let (o, c, v) = (
                opens.get(row).unwrap(),
                closes.get(row).unwrap(),
                volumes.get(row).unwrap(),
            );
            if v.is_finite() && v > 0.0 && o.is_finite() && o > 0.0 && c.is_finite() && c > 0.0 {
                let ratio = adjustment(records, date) / anchor;
                open[day] = Some(o * ratio);
                close[day] = Some(c * ratio);
            }
        }
        for (day, &date) in calendar.iter().enumerate() {
            panel_dates.push(date);
            panel_symbols.push(code);
            panel_markets.push(market);
            panel_closes.push(close[day]);
            panel_opens.push(open[day]);
            panel_returns.push(if day == 0 {
                None
            } else {
                close[day]
                    .zip(close[day - 1])
                    .map(|(current, previous)| current / previous - 1.0)
            });
            eligible.push(close[day].is_some());
        }
    }
    let row_count = panel_dates.len();
    let panel = df!(
        "date" => panel_dates, "symbol_id" => panel_symbols, "market" => panel_markets,
        "instrument_type" => vec![1u32; row_count], "close" => panel_closes,
        "adjusted_open" => panel_opens, "returns" => panel_returns, "eligible" => eligible,
    )?
    .lazy()
    .with_column(col("date").cast(DataType::Date))
    .collect()?;
    let universe = panel
        .clone()
        .lazy()
        .filter(sample_dates().and(col("eligible")))
        .select([
            col("date").alias("signal_date"),
            col("symbol_id"),
            col("market"),
        ])
        .collect()?;
    let audit = format!(
        "signal_period=2025-01-01..2025-12-31\nwarmup_start=2024-11-01\nlabel_data_end=2026-01-30\nsource_rows={}\ncalendar_days={}\nsecurities={}\nuniverse_rows={}\nnoncalendar_rows_removed={}\nunsupported_code_rows_removed={}\nsecurities_without_adjustment_events={}\nprice_adjustment=asof cumulative factor / factor at warmup start\nuniverse=historical daily quoted stocks with positive prices and volume; ST/new stocks included\nreturns=next open to open after 1/5/10 trading sessions; missing endpoints stay null\ncosts_and_execution_constraints=not modeled\n",
        raw.height(),
        calendar.len(),
        stocks.len(),
        universe.height(),
        noncalendar,
        unsupported,
        no_adjustment
    );
    fs::write(format!("{OUTPUT}/data_audit.txt"), &audit)?;
    println!("{audit}");
    println!("Calculating alpha101::alpha001...");
    let factor_values = alpha001(panel.clone().lazy())?
        .filter(sample_dates())
        .select([
            col("date").alias("signal_date"),
            col("symbol_id"),
            col("market"),
            col("alpha001").alias("value"),
        ])
        .collect()?;
    let forward_returns = concat(
        PREDICTION_HORIZONS
            .into_iter()
            .map(|h| labels(panel.clone().lazy(), h))
            .collect::<PolarsResult<Vec<_>>>()?,
        UnionArgs::default(),
    )?
    .collect()?;
    polars_ensure!(forward_returns.height() == universe.height() * 3, InvalidOperation: "insufficient future calendar coverage");
    println!("Running backtest::run...");
    let mut output = backtest::run(&FactorBacktestInput::new(
        factor_values,
        forward_returns,
        universe,
    ))?;
    for (name, frame) in [
        ("summary", &mut output.summary),
        ("ic", &mut output.ic),
        ("quantile_returns", &mut output.quantile_returns),
        ("quantile_summary", &mut output.quantile_summary),
        ("coverage", &mut output.coverage),
    ] {
        CsvWriter::new(File::create(format!("{OUTPUT}/{name}.csv"))?).finish(frame)?;
    }
    println!("{}", fs::read_to_string(format!("{OUTPUT}/summary.csv"))?);
    println!(
        "{}",
        fs::read_to_string(format!("{OUTPUT}/quantile_summary.csv"))?
    );
    println!("Results: {OUTPUT}");
    Ok(())
}

#[test]
fn adjustment_and_labels_use_calendar_days_without_filling_missing_prices() -> PolarsResult<()> {
    assert_eq!(adjustment(&[(3, 2.0), (8, 4.0)], 2), 1.0);
    assert_eq!(adjustment(&[(3, 2.0), (8, 4.0)], 3), 2.0);
    assert_eq!(adjustment(&[(3, 2.0), (8, 4.0)], 7), 2.0);
    let dates = [2, 3, 6, 7, 8, 9, 10].map(|d| NaiveDate::from_ymd_opt(2025, 1, d).unwrap());
    let panel = df!(
        "date" => dates, "symbol_id" => ["000001"; 7], "market" => ["XSHE"; 7],
        "eligible" => [true; 7],
        "adjusted_open" => [Some(8.0), Some(10.0), Some(11.0), None, Some(13.0), Some(14.0), Some(15.0)]
    )?;
    let one = labels(panel.clone().lazy(), 1)?.collect()?;
    assert!((one.column("return")?.f64()?.get(0).unwrap() - 0.1).abs() < 1e-12);
    assert_eq!(one.column("return")?.f64()?.get(1), None);
    assert_eq!(one.column("return")?.f64()?.get(2), None);
    assert_eq!(
        one.column("exit_date")?
            .date()?
            .as_date_iter()
            .next()
            .unwrap(),
        Some(dates[2])
    );
    let five = labels(panel.lazy(), 5)?.collect()?;
    assert_eq!(five.height(), 1);
    assert_eq!(five.column("return")?.f64()?.get(0), Some(0.5));
    Ok(())
}
