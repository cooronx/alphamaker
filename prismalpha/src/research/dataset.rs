//! Python 训练与 Rust 回测共用的只读快照；不复制数据库连接配置。

use std::{fs, fs::File, path::Path};

use anyhow::{Context, Result, ensure};
use chrono::{NaiveDate, Utc};
use polars::prelude::*;
use serde::{Deserialize, Serialize};

use crate::{
    backtest::{self, FactorBacktestInput},
    domain::{DailyQuote, InstrumentType, SecurityId, TradingLimits},
};

use super::{ResearchConfig, config::SELL_STAMP_TAX_RATE, during, portfolio};

#[derive(Serialize, Deserialize)]
struct Manifest {
    format_version: u32,
    created_at: String,
    research: ResearchConfig,
}

pub fn export(
    config: &ResearchConfig,
    panel: &DataFrame,
    universe: &DataFrame,
    forward_returns: &DataFrame,
    benchmark: &[DailyQuote],
    output_dir: &Path,
) -> Result<()> {
    ensure!(
        !output_dir.exists() || fs::read_dir(output_dir)?.next().is_none(),
        "snapshot directory must be empty: {}",
        output_dir.display()
    );
    fs::create_dir_all(output_dir)?;
    let mut prices = panel
        .clone()
        .lazy()
        .filter(during("date", config.start, config.end))
        .select([
            col("date"),
            col("symbol_id"),
            col("market"),
            col("execution_open"),
            col("adjusted_close"),
            col("can_buy"),
            col("can_sell"),
        ])
        .collect()?;
    let mut benchmark = df!(
        "date" => benchmark.iter().map(|q| q.date).collect::<Vec<_>>(),
        "symbol" => benchmark.iter().map(|q| q.security.full_code()).collect::<Vec<_>>(),
        "open" => benchmark.iter().map(|q| q.open).collect::<Vec<_>>(),
        "close" => benchmark.iter().map(|q| q.close).collect::<Vec<_>>()
    )?;
    for (name, frame) in [
        ("universe", &mut universe.clone()),
        ("forward_returns", &mut forward_returns.clone()),
        ("prices", &mut prices),
        ("benchmark", &mut benchmark),
    ] {
        eprintln!("[export] {name}: {} rows", frame.height());
        ParquetWriter::new(File::create(output_dir.join(format!("{name}.parquet")))?)
            .finish(frame)?;
    }
    // 最后写 manifest；没有它的目录是未完成的快照，不能用于训练。
    fs::write(
        output_dir.join("snapshot.toml"),
        toml::to_string(&Manifest {
            format_version: 1,
            created_at: Utc::now().to_rfc3339(),
            research: config.clone(),
        })?,
    )?;
    Ok(())
}

fn read_parquet(dir: &Path, name: &str) -> Result<DataFrame> {
    Ok(ParquetReader::new(File::open(dir.join(format!("{name}.parquet")))?).finish()?)
}

/// CSV 的日期和代码先按字符串读取，避免证券代码丢失前导零。
pub fn read_scores(path: &Path) -> Result<DataFrame> {
    let rows = CsvReadOptions::default()
        .with_infer_schema_length(Some(0))
        .try_into_reader_with_file_path(Some(path.to_path_buf()))?
        .finish()?;
    ensure!(rows.height() > 0, "scores CSV is empty");
    let dates = rows.column("signal_date")?.str()?;
    let symbols = rows.column("symbol")?.str()?;
    let scores = rows.column("score")?.str()?;
    let mut signal_dates = Vec::new();
    let mut codes = Vec::new();
    let mut markets = Vec::new();
    let mut values = Vec::new();
    for i in 0..rows.height() {
        signal_dates.push(NaiveDate::parse_from_str(
            dates.get(i).context("null score date")?,
            "%Y-%m-%d",
        )?);
        let security = SecurityId::parse_with_type(
            symbols.get(i).context("null score symbol")?,
            InstrumentType::Stock,
        )?;
        codes.push(security.code);
        markets.push(security.market.code());
        let value: f64 = scores.get(i).context("null score")?.parse()?;
        ensure!(value.is_finite(), "scores must be finite");
        values.push(value);
    }
    Ok(df!("signal_date" => signal_dates, "symbol_id" => codes,
        "market" => markets, "value" => values)?)
}

/// 仅使用导出的快照回测；执行、费用和分组逻辑均调用现有引擎。
pub fn backtest_scores(
    data_dir: &Path,
    scores_path: &Path,
    output_dir: &Path,
    horizon: u32,
) -> Result<()> {
    ensure!(
        horizon == 5,
        "the multifactor model uses a 5-session horizon"
    );
    ensure!(
        !output_dir.exists(),
        "output directory already exists: {}",
        output_dir.display()
    );
    let manifest: Manifest = toml::from_str(&fs::read_to_string(data_dir.join("snapshot.toml"))?)?;
    ensure!(manifest.format_version == 1, "unsupported snapshot version");
    let mut config = manifest.research;
    let factors = read_scores(scores_path)?;
    let dates = factors.column("signal_date")?.date()?;
    let start = dates
        .as_date_iter()
        .flatten()
        .min()
        .context("empty scores")?;
    let end = dates
        .as_date_iter()
        .flatten()
        .max()
        .context("empty scores")?;
    ensure!(
        start >= config.start && end <= config.end,
        "scores outside snapshot period"
    );
    config.start = start;
    config.end = end;
    config.industry_neutralization = None;
    config.market_cap_neutralization = false;
    config.validate()?;
    let universe = read_parquet(data_dir, "universe")?
        .lazy()
        .filter(during("signal_date", start, end))
        .collect()?;
    let keys = [col("signal_date"), col("symbol_id"), col("market")];
    let matched = factors
        .clone()
        .lazy()
        .join(
            universe.clone().lazy(),
            keys.clone(),
            keys,
            JoinArgs::new(JoinType::Inner),
        )
        .collect()?;
    ensure!(
        matched.height() == factors.height(),
        "scores contain securities outside the signal-day universe"
    );
    let expected_dates: std::collections::BTreeSet<_> = universe
        .column("signal_date")?
        .date()?
        .as_date_iter()
        .flatten()
        .collect();
    let actual_dates: std::collections::BTreeSet<_> = dates.as_date_iter().flatten().collect();
    ensure!(
        expected_dates == actual_dates,
        "scores are missing entire trading dates"
    );
    let returns = read_parquet(data_dir, "forward_returns")?
        .lazy()
        .filter(during("signal_date", start, end))
        .collect()?;
    let input = FactorBacktestInput::new(factors, returns, universe);
    input.validate()?;
    let prices = read_parquet(data_dir, "prices")?;
    let benchmark_frame = read_parquet(data_dir, "benchmark")?;
    let mut benchmark = Vec::new();
    for (i, date) in benchmark_frame
        .column("date")?
        .date()?
        .as_date_iter()
        .enumerate()
    {
        benchmark.push(DailyQuote {
            date: date.context("null benchmark date")?,
            security: SecurityId::parse_with_type(
                benchmark_frame
                    .column("symbol")?
                    .str()?
                    .get(i)
                    .context("null benchmark symbol")?,
                InstrumentType::Index,
            )?,
            open: benchmark_frame.column("open")?.f64()?.get(i),
            close: benchmark_frame.column("close")?.f64()?.get(i),
            high: None,
            low: None,
            volume: None,
            amount: None,
            vwap: None,
            outside_universe: false,
            limits: TradingLimits::default(),
        });
    }
    let mut metrics = backtest::run(&input)?;
    let mut portfolios = portfolio::run_horizons(&config, &prices, &input, &benchmark, &[horizon])?;
    fs::create_dir_all(output_dir)?;
    for (name, frame) in [
        ("summary", &mut metrics.summary),
        ("ic", &mut metrics.ic),
        ("quantile_returns", &mut metrics.quantile_returns),
        ("quantile_summary", &mut metrics.quantile_summary),
        ("coverage", &mut metrics.coverage),
        ("portfolio_daily", &mut portfolios.daily),
        ("portfolio_summary", &mut portfolios.summary),
        ("benchmark_daily", &mut portfolios.benchmark),
    ] {
        CsvWriter::new(File::create(output_dir.join(format!("{name}.csv")))?).finish(frame)?;
    }
    if config.write_trades && portfolios.rebalance.height() > 0 {
        CsvWriter::new(File::create(output_dir.join("rebalance.csv"))?)
            .finish(&mut portfolios.rebalance)?;
    }
    fs::write(
        output_dir.join("data_audit.txt"),
        format!(
            "factor=lightgbm\nsignal_period={start}..{end}\nlabel_lag={}\nportfolio_fee_rate={}\nportfolio_sell_stamp_tax_rate={}\nportfolio_benchmark={}\nindustry_neutralization=none\nmarket_cap_neutralization=none\nrebalance_horizon={horizon}\nsnapshot={}\nscores={}\n",
            config.label_lag,
            config.fee_rate,
            SELL_STAMP_TAX_RATE,
            config.benchmark,
            data_dir.display(),
            scores_path.display(),
        ),
    )?;
    Ok(())
}
