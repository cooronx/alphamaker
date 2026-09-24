//! 直接通过 common 查询数据库到内存，回测 Alpha#3 的 2015–2019 年。
//! POLARS_MAX_THREADS=8 cargo run --example backtest_alpha003
//! 配置：config.local.toml；结果写入 .data/backtests/alpha003_2015_2019_ex_st。

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File},
    io::Write,
};

use chrono::NaiveDate;
use polars::prelude::*;
use prismalpha::{
    alpha101::alpha003,
    backtest::{self, FactorBacktestInput, FactorBacktestOutput, PREDICTION_HORIZONS},
    common::{
        adjusting_factor_query::query_adjusting_factors,
        config::DatabaseConfig,
        stock_daily_query::{query_stock_daily, query_stock_symbols},
        stock_risk_query::query_stock_st_history,
        trading_day_query::query_trading_days,
        types::{AdjustingFactor, DailyBar, Market, StockStEvent},
    },
};

const OUTPUT: &str = ".data/backtests/alpha003_2015_2019_ex_st";

fn date(year: i32, month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(year, month, day).unwrap()
}

fn during(column: &str, start: NaiveDate, end: NaiveDate) -> Expr {
    col(column)
        .gt_eq(lit(start))
        .and(col(column).lt_eq(lit(end)))
}

fn suffix(market: Market) -> &'static str {
    match market {
        Market::Shanghai => "XSHG",
        Market::Shenzhen => "XSHE",
        Market::Beijing => "BJ",
    }
}

fn adjustment(events: &[(NaiveDate, f64)], day: NaiveDate) -> f64 {
    let index = events.partition_point(|&(date, _)| date <= day);
    if index == 0 { 1.0 } else { events[index - 1].1 }
}

/// 因子输入使用原始开盘价和原始成交量，复权只用于未来收益标签。
fn panel(
    calendar: &[NaiveDate],
    bars: Vec<DailyBar>,
    events: Vec<AdjustingFactor>,
) -> PolarsResult<(DataFrame, usize, usize)> {
    polars_ensure!(!calendar.is_empty() && calendar.windows(2).all(|w| w[0] < w[1]), InvalidOperation: "invalid calendar");
    let day_index: HashMap<_, _> = calendar
        .iter()
        .enumerate()
        .map(|(i, &day)| (day, i))
        .collect();
    let mut adjustments: HashMap<(String, Market), Vec<(NaiveDate, f64)>> = HashMap::new();
    for event in events {
        polars_ensure!(event.factor.is_finite() && event.factor > 0.0, InvalidOperation: "invalid adjustment");
        let records = adjustments
            .entry((event.symbol_id, event.market))
            .or_default();
        polars_ensure!(records.last().is_none_or(|&(day, _)| day < event.date), Duplicate: "duplicate/unsorted adjustment events");
        records.push((event.date, event.factor));
    }
    let mut stocks: BTreeMap<(String, &'static str), Vec<DailyBar>> = BTreeMap::new();
    let mut off_calendar = 0;
    for bar in bars {
        if !day_index.contains_key(&bar.date) {
            off_calendar += 1;
            continue;
        }
        stocks
            .entry((bar.symbol_id.clone(), suffix(bar.market)))
            .or_default()
            .push(bar);
    }
    let mut days = Vec::new();
    let mut symbols = Vec::new();
    let mut markets = Vec::new();
    let mut opens = Vec::new();
    let mut volumes = Vec::new();
    let mut adjusted = Vec::new();
    let mut no_events = 0;
    let stock_count = stocks.len();
    for ((symbol, market), rows) in stocks {
        let events = adjustments
            .get(&(symbol.clone(), rows[0].market))
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        if events.is_empty() {
            no_events += 1;
        }
        let anchor = adjustment(events, calendar[0]);
        let mut prices = vec![None; calendar.len()];
        let mut volume = vec![None; calendar.len()];
        let mut adjusted_open = vec![None; calendar.len()];
        let mut seen = vec![false; calendar.len()];
        for row in rows {
            let i = day_index[&row.date];
            polars_ensure!(!seen[i], Duplicate: "duplicate bar for {} on {}", symbol, row.date);
            seen[i] = true;
            if row.volume.is_finite()
                && row.volume > 0.0
                && row.open.is_finite()
                && row.open > 0.0
                && row.close.is_finite()
                && row.close > 0.0
            {
                prices[i] = Some(row.open);
                volume[i] = Some(row.volume);
                adjusted_open[i] = Some(row.open * adjustment(events, row.date) / anchor);
            }
        }
        for (i, &day) in calendar.iter().enumerate() {
            days.push(day);
            symbols.push(symbol.clone());
            markets.push(market);
            opens.push(prices[i]);
            volumes.push(volume[i]);
            adjusted.push(adjusted_open[i]);
        }
    }
    println!(
        "Panel: {stock_count} securities, {} calendar days; {off_calendar} off-calendar records excluded; {no_events} securities without adjustment events",
        calendar.len()
    );
    let count = days.len();
    Ok((
        df!(
            "date" => days, "symbol_id" => symbols, "market" => markets,
            "instrument_type" => vec![1u32; count], "open" => opens,
            "volume" => volumes, "adjusted_open" => adjusted,
        )?,
        stock_count,
        off_calendar,
    ))
}

/// 只屏蔽当日因子输入；保留日历行与收益价格，不根据未来风险状态删除样本。
fn filter_st(mut data: DataFrame, events: &[StockStEvent]) -> PolarsResult<DataFrame> {
    let mut history: HashMap<(&str, &str), Vec<&StockStEvent>> = HashMap::new();
    for event in events {
        history
            .entry((&event.symbol_id, suffix(event.market)))
            .or_default()
            .push(event);
    }
    let symbols = data.column("symbol_id")?.str()?;
    let markets = data.column("market")?.str()?;
    let opens = data.column("open")?.f64()?;
    let excluded: Vec<bool> = data
        .column("date")?
        .date()?
        .as_date_iter()
        .enumerate()
        .map(|(i, day)| {
            let day = day.unwrap();
            opens.get(i).is_some()
                && history
                    .get(&(symbols.get(i).unwrap(), markets.get(i).unwrap()))
                    .and_then(|events| {
                        events
                            .iter()
                            .rev()
                            .find(|e| e.date <= day && e.published_date <= day)
                    })
                    .is_some_and(|e| e.is_st || e.is_star_st)
        })
        .collect();
    data.with_column(Series::new("excluded_st".into(), excluded).into())?;
    data.lazy()
        .with_columns(["open", "volume"].map(|name| {
            when(col("excluded_st"))
                .then(lit(NULL))
                .otherwise(col(name))
                .alias(name)
        }))
        .collect()
}

fn labels(data: LazyFrame, horizon: u32) -> PolarsResult<LazyFrame> {
    let keys = [col("symbol_id"), col("market")];
    Ok(data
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
        .filter(during("date", date(2015, 1, 1), date(2019, 12, 31)).and(col("open").is_not_null()))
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

fn save(output: &mut FactorBacktestOutput, path: &str) -> PolarsResult<()> {
    fs::create_dir_all(path)?;
    for (name, frame) in [
        ("summary", &mut output.summary),
        ("ic", &mut output.ic),
        ("quantile_returns", &mut output.quantile_returns),
        ("quantile_summary", &mut output.quantile_summary),
        ("coverage", &mut output.coverage),
    ] {
        CsvWriter::new(File::create(format!("{path}/{name}.csv"))?).finish(frame)?;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = DatabaseConfig::load("config.local.toml")?;
    let mut conn = mysql::Conn::new(config.gildata_opts())?;
    let client = config.cquote_client();
    let start = date(2014, 11, 1);
    let end = date(2020, 1, 31);
    println!("Querying trading days and adjustment events through common...");
    let calendar = query_trading_days(&mut conn, Market::Shanghai, start, end)?;
    let shenzhen = query_trading_days(&mut conn, Market::Shenzhen, start, end)?;
    if calendar != shenzhen || calendar.is_empty() {
        return Err("Shanghai/Shenzhen calendars disagree or are empty".into());
    }
    let events = query_adjusting_factors(&mut conn, end)?;
    let st_events = query_stock_st_history(&mut conn, end)?;
    println!(
        "Loaded {} historical ST status events through common",
        st_events.len()
    );
    drop(conn);
    let symbols = query_stock_symbols(&client, start, end).await?;
    // 沪深主板、创业板和科创板；包含历史证券，不按当前上市状态过滤。
    let symbols: Vec<_> = symbols
        .into_iter()
        .filter(|s| {
            [
                "000", "001", "002", "003", "300", "301", "600", "601", "603", "605", "688", "689",
            ]
            .iter()
            .any(|prefix| s.starts_with(prefix))
        })
        .collect();
    println!(
        "Querying {} historical stock symbols through common::query_stock_daily...",
        symbols.len()
    );
    let mut bars = Vec::new();
    for (i, chunk) in symbols.chunks(256).enumerate() {
        let ids: Vec<_> = chunk.iter().map(String::as_str).collect();
        bars.extend(query_stock_daily(&client, &ids, start, end).await?);
        println!(
            "Loaded batch {}/{}, {} daily bars in memory",
            i + 1,
            symbols.len().div_ceil(256),
            bars.len()
        );
    }
    let source_rows = bars.len();
    let (panel, securities, off_calendar) = panel(&calendar, bars, events)?;
    let panel = filter_st(panel, &st_events)?;
    let mut exclusions = panel
        .clone()
        .lazy()
        .filter(during("date", date(2015, 1, 1), date(2019, 12, 31)))
        .group_by([col("date")])
        .agg([
            col("excluded_st")
                .cast(DataType::UInt64)
                .sum()
                .alias("excluded_count"),
            col("open")
                .count()
                .cast(DataType::UInt64)
                .alias("eligible_count"),
        ])
        .sort(["date"], Default::default())
        .collect()?;
    let excluded_count = exclusions
        .column("excluded_count")?
        .u64()?
        .sum()
        .unwrap_or(0);
    println!("Excluded {excluded_count} quoted ST/*ST stock-days from the signal period");
    let universe = panel
        .clone()
        .lazy()
        .filter(during("date", date(2015, 1, 1), date(2019, 12, 31)).and(col("open").is_not_null()))
        .select([
            col("date").alias("signal_date"),
            col("symbol_id"),
            col("market"),
        ])
        .collect()?;
    println!("Computing alpha101::alpha003...");
    let factors = alpha003(panel.clone().lazy())?
        .filter(during("date", date(2015, 1, 1), date(2019, 12, 31)))
        .select([
            col("date").alias("signal_date"),
            col("symbol_id"),
            col("market"),
            col("alpha003").alias("value"),
        ])
        .collect()?;
    let returns = concat(
        PREDICTION_HORIZONS
            .into_iter()
            .map(|h| labels(panel.clone().lazy(), h))
            .collect::<PolarsResult<Vec<_>>>()?,
        UnionArgs::default(),
    )?
    .collect()?;
    if universe.height() == 0 || returns.height() != universe.height() * 3 {
        return Err("empty universe or incomplete forward calendar".into());
    }
    drop(panel);
    let star_securities = universe
        .column("symbol_id")?
        .str()?
        .iter()
        .flatten()
        .filter(|symbol| symbol.starts_with("68"))
        .collect::<HashSet<_>>()
        .len();
    let star_factor_rows = factors
        .column("symbol_id")?
        .str()?
        .iter()
        .zip(factors.column("value")?.f64()?.iter())
        .filter(|(symbol, value)| {
            symbol.is_some_and(|s| s.starts_with("68")) && value.is_some_and(f64::is_finite)
        })
        .count();
    println!(
        "STAR in signal period: {star_securities} securities, {star_factor_rows} valid factor rows"
    );
    let input = FactorBacktestInput::new(factors, returns, universe);
    println!("Running backtest::run for 2015–2019...");
    let mut overall = backtest::run(&input)?;
    save(&mut overall, OUTPUT)?;
    CsvWriter::new(File::create(format!("{OUTPUT}/st_exclusions.csv"))?).finish(&mut exclusions)?;
    let mut yearly = Vec::new();
    for year in 2015..=2019 {
        println!("Running backtest::run for {year}...");
        let select = |frame: &DataFrame| {
            frame
                .clone()
                .lazy()
                .filter(during("signal_date", date(year, 1, 1), date(year, 12, 31)))
                .collect()
        };
        let mut output = backtest::run(&FactorBacktestInput::new(
            select(&input.factor_values)?,
            select(&input.forward_returns)?,
            select(&input.universe)?,
        ))?;
        save(&mut output, &format!("{OUTPUT}/{year}"))?;
        yearly.push(output.summary.lazy().with_column(lit(year).alias("year")));
    }
    let mut yearly = concat(yearly, UnionArgs::default())?.collect()?;
    CsvWriter::new(File::create(format!("{OUTPUT}/yearly_summary.csv"))?).finish(&mut yearly)?;
    let mut audit = File::create(format!("{OUTPUT}/data_audit.txt"))?;
    writeln!(
        audit,
        "source=common database queries; no local market files\nsignal_period=2015-01-01..2019-12-31\nwarmup_start={start}\nlabel_data_end={end}\nsource_rows={source_rows}\nsecurities={securities}\nstar_securities_in_signal_period={star_securities}\nstar_valid_factor_rows={star_factor_rows}\ncalendar_days={}\noff_calendar_rows={off_calendar}\nuniverse_rows={}\nst_excluded_stock_days={excluded_count}\nst_source=LC_SpecialTrade; effective date and publication date <= signal date\nst_policy=mask open/volume before cross-sectional ranks; retain calendar rows and all label prices\nfactor_inputs=raw open and raw share volume\nlabel_adjustment=asof cumulative factor / warmup-start factor\nadjustment_sources=QT_StockAdjustFactor.AdjustingFactor + LC_STIBAdjustingFactor.RatioAdjustingFactor\nuniverse=historical positive-price positive-volume quotes, new/STAR included\nexcluded=ST/*ST on signal date, Beijing\nmissing_prices=null; no skipping calendar sessions\ncosts_and_execution_constraints=not modeled",
        calendar.len(),
        input.universe.height()
    )?;
    println!(
        "Overall summary:\n{}",
        fs::read_to_string(format!("{OUTPUT}/summary.csv"))?
    );
    println!(
        "Yearly summary:\n{}",
        fs::read_to_string(format!("{OUTPUT}/yearly_summary.csv"))?
    );
    println!(
        "Group returns:\n{}",
        fs::read_to_string(format!("{OUTPUT}/quantile_summary.csv"))?
    );
    println!("Results: {OUTPUT}");
    Ok(())
}

#[test]
fn st_filter_preserves_calendar_labels_and_reentry_window() -> PolarsResult<()> {
    let days: Vec<_> = (1..=25).map(|d| date(2015, 1, d)).collect();
    let mut dates = Vec::new();
    let mut symbols = Vec::new();
    let mut opens = Vec::new();
    let mut volumes = Vec::new();
    for j in 0..3 {
        for (i, &day) in days.iter().enumerate() {
            dates.push(day);
            symbols.push(format!("00000{}", j + 1));
            opens.push(10.0 + ((i + j) % 3) as f64);
            volumes.push(20.0 + ((2 * i + j) % 3) as f64);
        }
    }
    let original = df!(
        "date" => dates, "symbol_id" => symbols, "market" => vec!["XSHE"; 75],
        "instrument_type" => vec![1u32; 75], "open" => opens.clone(),
        "volume" => volumes, "adjusted_open" => opens,
    )?;
    let events: Vec<_> = [
        (10, 9, true, false),
        (11, 10, false, true),
        (12, 14, false, false),
    ]
    .into_iter()
    .map(|(effective, published, is_st, is_star_st)| StockStEvent {
        symbol_id: "000001".into(),
        market: Market::Shenzhen,
        date: days[effective],
        published_date: days[published],
        is_st,
        is_star_st,
    })
    .collect();
    let filtered = filter_st(original.clone(), &events)?;
    assert_eq!(filtered.height(), original.height());
    assert_eq!(filtered.column("date")?, original.column("date")?);
    assert_eq!(
        filtered.column("adjusted_open")?,
        original.column("adjusted_open")?
    );
    assert!(filtered.column("open")?.f64()?.get(9).is_some());
    for i in 10..14 {
        assert_eq!(filtered.column("open")?.f64()?.get(i), None);
        assert_eq!(filtered.column("volume")?.f64()?.get(i), None);
    }
    assert!(filtered.column("open")?.f64()?.get(14).is_some());
    let ranks = filtered
        .clone()
        .lazy()
        .with_column(
            prismalpha::operators::rank(col("open"))
                .over([col("date")])?
                .alias("rank"),
        )
        .collect()?;
    assert_eq!(ranks.column("rank")?.f64()?.get(60), Some(0.5));
    let factors = alpha003(filtered.clone().lazy())?.collect()?;
    let values = factors.column("alpha003")?.f64()?;
    assert!(values.get(9).is_some());
    for i in 10..23 {
        assert_eq!(values.get(i), None);
    }
    assert!(values.get(23).is_some());
    let signal = during("signal_date", days[9], days[9]).and(col("symbol_id").eq(lit("000001")));
    let before = labels(original.lazy(), 1)?
        .filter(signal.clone())
        .collect()?;
    let after = labels(filtered.lazy(), 1)?.filter(signal).collect()?;
    assert_eq!(before.height(), 1);
    assert_eq!(before.column("return")?, after.column("return")?);
    assert!(after.column("return")?.f64()?.get(0).is_some());
    Ok(())
}

#[test]
fn labels_respect_calendar_gaps_adjustments_and_missing_quotes() -> PolarsResult<()> {
    use prismalpha::common::types::InstrumentType;
    let days = [2, 5, 6, 7, 8, 9, 12].map(|d| date(2015, 1, d));
    let bars = days
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != 3)
        .map(|(i, &day)| DailyBar {
            symbol_id: "000001".into(),
            market: Market::Shenzhen,
            instrument_type: InstrumentType::Stock,
            date: day,
            open: if i >= 2 { 5.0 + i as f64 } else { 10.0 },
            close: 10.0,
            high: 10.0,
            low: 10.0,
            prev_close: 10.0,
            volume: 100.0,
            turnover: 1000.0,
            limit_up: None,
            limit_down: None,
            trade_count: None,
        })
        .collect();
    let events = vec![AdjustingFactor {
        symbol_id: "000001".into(),
        market: Market::Shenzhen,
        date: days[2],
        factor: 2.0,
    }];
    let (data, _, _) = panel(&days, bars, events)?;
    assert_eq!(data.column("open")?.f64()?.get(2), Some(7.0));
    assert_eq!(data.column("adjusted_open")?.f64()?.get(2), Some(14.0));
    let one = labels(data.clone().lazy(), 1)?.collect()?;
    assert!((one.column("return")?.f64()?.get(0).unwrap() - 0.4).abs() < 1e-12);
    assert_eq!(one.column("return")?.f64()?.get(1), None);
    assert_eq!(one.column("return")?.f64()?.get(2), None);
    assert_eq!(
        one.column("exit_date")?
            .date()?
            .as_date_iter()
            .next()
            .unwrap(),
        Some(days[2])
    );
    let five = labels(data.lazy(), 5)?.collect()?;
    assert_eq!(five.height(), 1);
    assert!((five.column("return")?.f64()?.get(0).unwrap() - 1.2).abs() < 1e-12);
    assert_eq!(adjustment(&[(days[2], 2.0)], days[1]), 1.0);
    Ok(())
}
