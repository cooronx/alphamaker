//! 单因子运行编排：面板 -> 因子 -> 标签 -> backtest::run -> 结果与审计文本。
//! run 是纯函数，不写盘；execute 负责数据库加载；write 负责落盘。

use std::{
    collections::HashSet,
    fs::{self, File},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use chrono::{Datelike, NaiveDate};
use polars::prelude::{
    ChunkAgg, CsvWriter, DataFrame, DataType, IntoLazy, PolarsResult, SerWriter, UnionArgs, col,
    concat, lit,
};

use crate::{
    backtest::{self, FactorBacktestInput, FactorBacktestOutput, PREDICTION_HORIZONS},
    common::{config::DatabaseConfig, types::StockStEvent},
};

use super::{config::ResearchConfig, during, factors, labels, panel};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceStats {
    pub source_rows: usize,
    pub securities: usize,
    pub off_calendar: usize,
    pub securities_without_events: usize,
}

pub struct YearlyRun {
    pub year: i32,
    pub output: FactorBacktestOutput,
}

pub struct RunResult {
    pub overall: FactorBacktestOutput,
    pub yearly: Vec<YearlyRun>,
    pub yearly_summary: Option<DataFrame>,
    pub st_exclusions: DataFrame,
    pub audit: String,
}

#[derive(Debug, Clone, Copy)]
struct RunStats {
    excluded_count: u64,
    star_securities: usize,
    star_factor_rows: usize,
}

/// 从数据库加载并完成一次运行；结果留在内存，由调用方决定是否 write。
pub async fn execute(config: &ResearchConfig, db: &DatabaseConfig) -> Result<RunResult> {
    let loaded = panel::load(config, db)
        .await
        .context("failed to load research data")?;
    let source_rows = loaded.bars.len();
    let (frame, stats) = panel::build(&loaded.calendar, loaded.bars, loaded.adjustments)
        .context("failed to build research panel")?;
    let source = SourceStats {
        source_rows,
        securities: stats.securities,
        off_calendar: stats.off_calendar,
        securities_without_events: stats.securities_without_events,
    };
    run(config, &frame, &loaded.st_events, &source)
        .with_context(|| format!("failed to run factor {}", config.factor))
}

/// 在给定面板上运行一个因子；不访问数据库、不写盘。
pub fn run(
    config: &ResearchConfig,
    panel: &DataFrame,
    st_events: &[StockStEvent],
    source: &SourceStats,
) -> Result<RunResult> {
    config.validate()?;
    let spec = factors::lookup(&config.factor).with_context(|| {
        format!(
            "unknown factor: {} (available: {})",
            config.factor,
            factors::names().join(", ")
        )
    })?;
    for column in spec.required_columns {
        ensure!(
            panel.column(column).is_ok(),
            "factor {} requires panel column {}",
            spec.name,
            column
        );
    }
    let masked = if config.universe.exclude_st {
        panel::apply_st_mask(panel.clone(), st_events)?
    } else {
        panel::mark_unexcluded(panel.clone())?
    };
    let universe = masked
        .clone()
        .lazy()
        .filter(during("date", config.start, config.end).and(panel::eligible()))
        .select([
            col("date").alias("signal_date"),
            col("symbol_id"),
            col("market"),
        ])
        .collect()?;
    ensure!(universe.height() > 0, "empty universe");
    let factor_frame = (spec.compute)(masked.clone().lazy())?
        .filter(during("date", config.start, config.end))
        .select([
            col("date").alias("signal_date"),
            col("symbol_id"),
            col("market"),
            col(spec.name).alias("value"),
        ])
        .collect()?;
    if let Some(check) = spec.check {
        check(&factor_frame)?;
    }
    let forward_returns = concat(
        PREDICTION_HORIZONS
            .into_iter()
            .map(|horizon| {
                labels::labels(&masked, horizon, config.label_lag, config.start, config.end)
                    .map(|frame| frame.lazy())
            })
            .collect::<PolarsResult<Vec<_>>>()?,
        UnionArgs::default(),
    )?
    .collect()?;
    ensure!(
        forward_returns.height() == universe.height() * PREDICTION_HORIZONS.len(),
        "incomplete forward calendar: {} labels for {} universe rows",
        forward_returns.height(),
        universe.height()
    );
    let st_exclusions = masked
        .lazy()
        .filter(during("date", config.start, config.end))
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
    let excluded_count = st_exclusions
        .column("excluded_count")?
        .u64()?
        .sum()
        .unwrap_or(0);
    let star_securities = universe
        .column("symbol_id")?
        .str()?
        .iter()
        .flatten()
        .filter(|symbol| symbol.starts_with("68"))
        .collect::<HashSet<_>>()
        .len();
    let star_factor_rows = factor_frame
        .column("symbol_id")?
        .str()?
        .iter()
        .zip(factor_frame.column("value")?.f64()?.iter())
        .filter(|(symbol, value)| {
            symbol.is_some_and(|s| s.starts_with("68")) && value.is_some_and(f64::is_finite)
        })
        .count();
    let input = FactorBacktestInput::new(factor_frame, forward_returns, universe);
    let overall = backtest::run(&input)?;
    let (yearly, yearly_summary) = if config.yearly {
        run_yearly(config, &input)?
    } else {
        (Vec::new(), None)
    };
    let audit = audit_text(
        config,
        source,
        panel,
        spec.required_columns,
        &input,
        &RunStats {
            excluded_count,
            star_securities,
            star_factor_rows,
        },
    )?;
    Ok(RunResult {
        overall,
        yearly,
        yearly_summary,
        st_exclusions,
        audit,
    })
}

fn run_yearly(
    config: &ResearchConfig,
    input: &FactorBacktestInput,
) -> PolarsResult<(Vec<YearlyRun>, Option<DataFrame>)> {
    let mut yearly = Vec::new();
    let mut summaries = Vec::new();
    for year in config.start.year()..=config.end.year() {
        let select = |frame: &DataFrame| -> PolarsResult<DataFrame> {
            frame
                .clone()
                .lazy()
                .filter(during(
                    "signal_date",
                    NaiveDate::from_ymd_opt(year, 1, 1).unwrap(),
                    NaiveDate::from_ymd_opt(year, 12, 31).unwrap(),
                ))
                .collect()
        };
        let output = backtest::run(&FactorBacktestInput::new(
            select(&input.factor_values)?,
            select(&input.forward_returns)?,
            select(&input.universe)?,
        ))?;
        summaries.push(
            output
                .summary
                .clone()
                .lazy()
                .with_column(lit(year).alias("year")),
        );
        yearly.push(YearlyRun { year, output });
    }
    let summary = concat(summaries, UnionArgs::default())?.collect()?;
    Ok((yearly, Some(summary)))
}

fn audit_text(
    config: &ResearchConfig,
    source: &SourceStats,
    panel: &DataFrame,
    factor_inputs: &[&str],
    input: &FactorBacktestInput,
    stats: &RunStats,
) -> PolarsResult<String> {
    let calendar_days = panel.column("date")?.n_unique()?;
    let st_policy = if config.universe.exclude_st {
        "mask open/close/volume/returns before cross-sectional ranks; retain calendar rows and all label prices"
    } else {
        "no ST masking"
    };
    let lines = vec![
        "source=common database queries; no local market files".to_owned(),
        format!("factor={}", config.factor),
        format!("signal_period={}..{}", config.start, config.end),
        format!("warmup_start={}", config.warmup_start()),
        format!("label_data_end={}", config.label_data_end()),
        format!("source_rows={}", source.source_rows),
        format!("securities={}", source.securities),
        format!(
            "securities_without_adjustment_events={}",
            source.securities_without_events
        ),
        format!("calendar_days={calendar_days}"),
        format!("off_calendar_rows={}", source.off_calendar),
        format!("universe_rows={}", input.universe.height()),
        format!("st_excluded_stock_days={}", stats.excluded_count),
        "st_source=LC_SpecialTrade; effective date and publication date <= signal date".to_owned(),
        format!("st_policy={st_policy}"),
        format!("factor_inputs={}", factor_inputs.join(" + ")),
        "label_adjustment=asof cumulative factor / warmup-start factor".to_owned(),
        format!("label_lag={}", config.label_lag),
        "return=adjusted open(K+lag) -> adjusted open(K+lag+horizon)".to_owned(),
        "adjustment_sources=QT_StockAdjustFactor.AdjustingFactor + LC_STIBAdjustingFactor.RatioAdjustingFactor".to_owned(),
        format!("universe_prefixes={}", config.universe.active_prefixes().join(",")),
        format!("include_star={}", config.universe.include_star),
        format!(
            "star_securities_in_signal_period={}",
            stats.star_securities
        ),
        format!("star_valid_factor_rows={}", stats.star_factor_rows),
        "missing_prices=null; no skipping calendar sessions".to_owned(),
        "costs_and_execution_constraints=not modeled".to_owned(),
        "rank_icir=rank_ic_mean / rank_ic_std; ddof=1; nonannualized".to_owned(),
        "regression=return ~ intercept + factor; OLS; no controls or weights".to_owned(),
        "regression_t_mean=signed mean of valid daily slope t statistics".to_owned(),
    ];
    Ok(lines.join("\n") + "\n")
}

/// 落盘：总目录五个标准表 + ST 排除表 + 审计文本；yearly 时逐年份子目录并写 yearly_summary.csv。
pub fn write(result: &mut RunResult, output_dir: &Path) -> Result<()> {
    fs::create_dir_all(output_dir)
        .with_context(|| format!("failed to create output directory {}", output_dir.display()))?;
    write_output(&mut result.overall, output_dir)?;
    write_csv(
        &mut result.st_exclusions,
        &output_dir.join("st_exclusions.csv"),
    )?;
    let audit_path = output_dir.join("data_audit.txt");
    fs::write(&audit_path, &result.audit)
        .with_context(|| format!("failed to write {}", audit_path.display()))?;
    for run in &mut result.yearly {
        let dir = output_dir.join(run.year.to_string());
        fs::create_dir_all(&dir)
            .with_context(|| format!("failed to create output directory {}", dir.display()))?;
        write_output(&mut run.output, &dir)?;
    }
    if let Some(summary) = result.yearly_summary.as_mut() {
        write_csv(summary, &output_dir.join("yearly_summary.csv"))?;
    }
    Ok(())
}

fn write_output(output: &mut FactorBacktestOutput, dir: &Path) -> Result<()> {
    for (name, frame) in [
        ("summary", &mut output.summary),
        ("ic", &mut output.ic),
        ("quantile_returns", &mut output.quantile_returns),
        ("quantile_summary", &mut output.quantile_summary),
        ("coverage", &mut output.coverage),
    ] {
        write_csv(frame, &dir.join(format!("{name}.csv")))?;
    }
    Ok(())
}

fn write_csv(frame: &mut DataFrame, path: &Path) -> Result<()> {
    let file =
        File::create(path).with_context(|| format!("failed to create {}", path.display()))?;
    CsvWriter::new(file)
        .finish(frame)
        .with_context(|| format!("failed to write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        common::types::{DailyBar, InstrumentType, Market},
        research::config::UniversePolicy,
    };

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn sample_panel(securities: usize, days: usize) -> DataFrame {
        let calendar: Vec<_> = (0..days)
            .map(|i| date(2025, 1, 1) + chrono::Duration::days(i as i64))
            .collect();
        let mut bars = Vec::new();
        for j in 0..securities {
            for (i, &day) in calendar.iter().enumerate() {
                let price = 10.0 + ((i * 7 + j * 5) % 13) as f64;
                bars.push(DailyBar {
                    symbol_id: format!("0000{:02}", j + 1),
                    market: Market::Shenzhen,
                    instrument_type: InstrumentType::Stock,
                    date: day,
                    open: price,
                    close: price,
                    high: price,
                    low: price,
                    prev_close: price,
                    volume: 100.0 + ((i * 5 + j * 3) % 7) as f64,
                    turnover: 1000.0 + i as f64,
                    limit_up: None,
                    limit_down: None,
                    trade_count: None,
                });
            }
        }
        let (panel, stats) = panel::build(&calendar, bars, Vec::new()).unwrap();
        assert_eq!(stats.securities, securities);
        panel
    }

    #[test]
    fn run_produces_summary_and_yearly_without_touching_disk() -> Result<()> {
        let days = 40;
        let panel = sample_panel(3, days);
        let config = ResearchConfig {
            factor: "alpha003".into(),
            start: date(2025, 1, 12),
            end: date(2025, 1, 29),
            warmup_months: 2,
            label_months: 1,
            label_lag: 1,
            universe: UniversePolicy::default(),
            yearly: true,
            output_dir: None,
        };
        let source = SourceStats {
            source_rows: 3 * days,
            securities: 3,
            off_calendar: 0,
            securities_without_events: 3,
        };
        let result = run(&config, &panel, &[], &source)?;
        assert_eq!(result.overall.summary.height(), 3);
        let count = result
            .overall
            .summary
            .column("rank_ic_count")?
            .u64()?
            .get(0)
            .unwrap();
        assert!(count > 0);
        assert_eq!(result.yearly.len(), 1);
        assert_eq!(result.yearly[0].year, 2025);
        assert!(result.yearly_summary.is_some());
        assert!(result.st_exclusions.height() > 0);
        assert!(result.audit.contains("factor=alpha003"));
        assert!(result.audit.contains("label_lag=1"));
        Ok(())
    }

    #[test]
    fn unknown_factor_is_rejected() {
        let panel = sample_panel(1, 15);
        let config = ResearchConfig {
            factor: "alpha999".into(),
            start: date(2025, 1, 2),
            end: date(2025, 1, 10),
            warmup_months: 2,
            label_months: 1,
            label_lag: 1,
            universe: UniversePolicy::default(),
            yearly: false,
            output_dir: None,
        };
        let source = SourceStats {
            source_rows: 15,
            securities: 1,
            off_calendar: 0,
            securities_without_events: 1,
        };
        let error = run(&config, &panel, &[], &source).err().unwrap();
        assert!(error.to_string().contains("unknown factor: alpha999"));
    }

    #[test]
    fn csv_errors_keep_path_and_io_cause() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"));
        let error = write_csv(&mut DataFrame::empty(), path).unwrap_err();
        assert!(error.to_string().contains(&path.display().to_string()));
        assert!(error.downcast_ref::<std::io::Error>().is_some());
    }
}
