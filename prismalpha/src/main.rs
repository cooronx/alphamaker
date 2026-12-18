//! prismalpha 命令行：计算因子、导出快照和回测信号。

mod results;

use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::NaiveDate;
use clap::{Args, Parser, Subcommand};
use prismalpha::{
    factors::ResolvedSelection,
    research::{self, ResearchConfig},
    sources::config::DatabaseConfig,
};

#[derive(Parser)]
#[command(name = "prismalpha", about = "因子研究命令行")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 只计算原始因子，写入因子库或导出 Parquet
    Compute(ComputeArgs),
    /// 运行因子回测并写入 DuckDB
    Backtest(BacktestArgs),
    /// 导出 Python 训练/回测共用的 Parquet 快照（不重新计算因子）
    ExportTrainingData(ExportArgs),
    /// 使用快照回测 Python 输出的选股分数，不访问数据库
    BacktestScores(ScoresArgs),
}

#[derive(Args)]
struct ExportArgs {
    #[arg(long, default_value = "config.local.toml")]
    config: PathBuf,
    #[arg(long)]
    start: Option<NaiveDate>,
    #[arg(long)]
    end: Option<NaiveDate>,
    #[arg(long)]
    output_dir: PathBuf,
}

#[derive(Args)]
struct ScoresArgs {
    #[arg(long)]
    data_dir: PathBuf,
    #[arg(long)]
    scores: PathBuf,
    #[arg(long)]
    output_dir: PathBuf,
    #[arg(long, default_value_t = 5)]
    horizon: u32,
}

#[derive(Args)]
struct FactorArgs {
    /// 数据库连接和研究参数共用的 TOML，命令行参数优先
    #[arg(long, default_value = "config.local.toml")]
    config: PathBuf,
    /// 因子组名，例如 alpha101；未指定具体因子时运行组内全部因子
    #[arg(long, visible_alias = "factor-group")]
    group: Option<String>,
    /// 因子名，例如 alpha101.alpha001；可重复或用逗号分隔，指定后覆盖 group 的默认全选
    #[arg(long, value_delimiter = ',')]
    factor: Vec<String>,
    /// 信号区间起点，含当天
    #[arg(long)]
    start: Option<NaiveDate>,
    /// 信号区间终点，含当天
    #[arg(long)]
    end: Option<NaiveDate>,
    /// 是否屏蔽信号日 ST / *ST 的因子输入
    #[arg(long, value_parser = clap::value_parser!(bool))]
    exclude_st: Option<bool>,
    /// 是否排除所有退市整理期股票（默认开启）
    #[arg(long, value_parser = clap::value_parser!(bool))]
    exclude_delisting: Option<bool>,
    /// 是否包含科创板
    #[arg(long, value_parser = clap::value_parser!(bool))]
    include_star: Option<bool>,
}

#[derive(Args)]
struct ComputeArgs {
    #[command(flatten)]
    inputs: FactorArgs,
    /// 按信号日期区间替换 DuckDB 中的原始因子值
    #[arg(long, required_unless_present = "output_dir")]
    save: bool,
    /// 导出每个因子的四列 Parquet 文件
    #[arg(long)]
    output_dir: Option<PathBuf>,
}

#[derive(Args)]
struct BacktestArgs {
    #[command(flatten)]
    inputs: FactorArgs,
    /// 回测库，默认相对于配置文件 ../.data/prismalpha/backtest.duckdb
    #[arg(long)]
    backtest_db: Option<PathBuf>,
    /// 额外导出 CSV 到指定目录
    #[arg(long)]
    output_dir: Option<PathBuf>,
    /// 信号日到建仓日的交易日数
    #[arg(long)]
    lag: Option<u32>,
    /// 是否输出逐年结果
    #[arg(long, value_parser = clap::value_parser!(bool))]
    yearly: Option<bool>,
    /// 是否输出逐笔调仓明细 rebalance.csv（可能非常大，默认关闭）
    #[arg(long, value_parser = clap::value_parser!(bool))]
    write_trades: Option<bool>,
    /// 基准价格指数完整代码，默认 000300.XSHG
    #[arg(long)]
    benchmark: Option<String>,
    /// 双边手续费率，默认 0；卖出另加固定万分之五印花税
    #[arg(long)]
    fee_rate: Option<f64>,
    /// 因子行业中性化层级；none 关闭
    #[arg(long, value_parser = ["none", "industry_l1", "industry_l2", "industry_l3"])]
    industry_neutralization: Option<String>,
    /// 是否启用市值中性化（截面回归 log 总市值）；可与行业中性化联合
    #[arg(long, value_parser = clap::value_parser!(bool))]
    market_cap_neutralization: Option<bool>,
    /// 从 DuckDB 因子库读取原始值，跳过公式计算
    #[arg(long, conflicts_with = "save")]
    from_store: bool,
    /// 回测完成后把原始因子值写入 DuckDB 因子库（需要 [duckdb_factor]）
    #[arg(long)]
    save: bool,
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Compute(args) => compute(args).await?,
        Command::Backtest(args) => backtest(args).await?,
        Command::ExportTrainingData(args) => {
            let mut config = ResearchConfig::load(&args.config)?;
            if let Some(start) = args.start {
                config.start = start;
            }
            if let Some(end) = args.end {
                config.end = end;
            }
            anyhow::ensure!(
                config.label_lag == 1,
                "training export requires label_lag=1"
            );
            config.industry_neutralization = None;
            config.market_cap_neutralization = false;
            let db = DatabaseConfig::load(&args.config)?;
            research::runner::export_training_data(&config, &db, &args.output_dir).await?;
            println!("Training snapshot: {}", args.output_dir.display());
        }
        Command::BacktestScores(args) => research::dataset::backtest_scores(
            &args.data_dir,
            &args.scores,
            &args.output_dir,
            args.horizon,
        )?,
    }
    Ok(())
}

fn load_inputs(args: &FactorArgs) -> Result<(ResearchConfig, DatabaseConfig, ResolvedSelection)> {
    let mut config = ResearchConfig::load(&args.config)?;
    if !args.factor.is_empty() {
        config.factor = None;
        config.factors = args.factor.clone();
        if let Some(group) = &args.group {
            config.factor_group = Some(group.clone());
        }
    } else if let Some(group) = &args.group {
        // CLI 指定组时覆盖配置文件里的单因子/因子列表。
        config.factor = None;
        config.factors.clear();
        config.factor_group = Some(group.clone());
    }
    if let Some(start) = args.start {
        config.start = start;
    }
    if let Some(end) = args.end {
        config.end = end;
    }
    if let Some(exclude_st) = args.exclude_st {
        config.universe.exclude_st = exclude_st;
    }
    if let Some(value) = args.exclude_delisting {
        config.universe.exclude_delisting = value;
    }
    if let Some(include_star) = args.include_star {
        config.universe.include_star = include_star;
    }
    config.validate_compute()?;
    let selection = config.resolve_selection()?;
    let db = DatabaseConfig::load(&args.config)?;
    Ok((config, db, selection))
}

async fn compute(args: ComputeArgs) -> Result<()> {
    use polars::prelude::ParquetWriter;
    let (config, db, selection) = load_inputs(&args.inputs)?;
    let panel = research::prepare_compute(&config, &db, &selection).await?;
    let mut store = if args.save {
        Some((
            db.factor_connection()?,
            research::FactorVersion::from_config(&config, &db)?,
        ))
    } else {
        None
    };
    if let Some(dir) = &args.output_dir {
        std::fs::create_dir_all(dir)?;
    }
    for spec in selection.factors {
        let mut values = panel.compute(spec)?;
        if let Some(dir) = &args.output_dir {
            let path = dir.join(format!("{}.parquet", spec.name));
            ParquetWriter::new(
                std::fs::File::create_new(&path)
                    .with_context(|| format!("cannot create {}", path.display()))?,
            )
            .finish(&mut values)?;
            println!("{}: {} rows", path.display(), values.height());
        }
        if let Some((conn, version)) = &mut store {
            let saved = research::store_factor(
                conn,
                spec.name,
                &values,
                config.start,
                config.end,
                version,
            )?;
            println!(
                "Stored {}: {} rows over {}..{}",
                spec.name, saved.rows, config.start, config.end
            );
        }
    }
    Ok(())
}

async fn backtest(args: BacktestArgs) -> Result<()> {
    let (mut config, db, selection) = load_inputs(&args.inputs)?;
    if let Some(dir) = &args.output_dir {
        config.output_dir = Some(dir.clone());
    }
    if let Some(lag) = args.lag {
        config.label_lag = lag;
    }
    if let Some(yearly) = args.yearly {
        config.yearly = yearly;
    }
    if let Some(write_trades) = args.write_trades {
        config.write_trades = write_trades;
    }
    if let Some(benchmark) = &args.benchmark {
        config.benchmark = benchmark.clone();
    }
    if let Some(fee_rate) = args.fee_rate {
        config.fee_rate = fee_rate;
    }
    if let Some(column) = &args.industry_neutralization {
        config.industry_neutralization = (column != "none").then(|| column.clone());
    }
    if let Some(enabled) = args.market_cap_neutralization {
        config.market_cap_neutralization = enabled;
    }
    config.validate()?;
    let export = config.output_dir.is_some() || config.yearly || config.write_trades;
    let results_path = args.backtest_db.unwrap_or_else(|| {
        args.inputs
            .config
            .with_file_name("../.data/prismalpha/backtest.duckdb")
    });
    let output_dir = config.output_dir(&selection);
    let output_dir = if config.output_dir.is_none() {
        args.inputs.config.with_file_name(output_dir)
    } else {
        output_dir
    };
    let batch_layout = selection.uses_batch_layout();
    println!(
        "Running {} factor(s) [{}] over {}..{} (lag={}, exclude_st={}, exclude_delisting={})",
        selection.factors.len(),
        selection.label,
        config.start,
        config.end,
        config.label_lag,
        config.universe.exclude_st,
        config.universe.exclude_delisting
    );
    let batch = if args.from_store {
        research::prepare_from_store(&config, &db).await?
    } else {
        research::prepare_batch(&config, &db).await?
    };
    let portfolio_context = batch.portfolio_context()?;
    if export && batch_layout {
        std::fs::create_dir_all(&output_dir).with_context(|| {
            format!("failed to create output directory {}", output_dir.display())
        })?;
    }
    let mut factor_connection = if args.save {
        Some((
            db.factor_connection()?,
            research::FactorVersion::from_config(&config, &db)?,
        ))
    } else {
        None
    };

    let mut summaries = Vec::new();
    let mut failures = Vec::new();
    for spec in batch.factors() {
        let factor_dir = if batch_layout {
            output_dir.join(spec.name)
        } else {
            output_dir.clone()
        };
        let mut result = match batch.run_with_portfolio(spec, &portfolio_context) {
            Ok(result) => result,
            Err(error) => {
                if !batch_layout {
                    return Err(error)
                        .with_context(|| format!("failed to run factor {}", spec.name));
                }
                eprintln!("[backtest] factor {} failed: {error:#}", spec.name);
                failures.push((spec.name.to_owned(), format!("{error:#}")));
                continue;
            }
        };
        if let Some((connection, factor_version)) = factor_connection.as_mut() {
            let stored = research::store_factor(
                connection,
                spec.name,
                &result.factor_values,
                config.start,
                config.end,
                factor_version,
            )?;
            result.factor_id = Some(stored.factor_id);
            println!(
                "Stored factor {} ({}) rows={} range={}..{}",
                spec.name, stored.factor_id, stored.rows, stored.start_date, stored.end_date
            );
        }
        results::save(&results_path, &config, spec.name, &result)
            .with_context(|| format!("save {} to {}", spec.name, results_path.display()))?;
        println!("Completed {} -> {}", spec.name, results_path.display());
        if export {
            research::write(&mut result, &factor_dir)?;
            summaries.push((spec.name.to_owned(), result.overall.summary));
        }
    }

    if !export {
        anyhow::ensure!(failures.is_empty(), "{} factor(s) failed", failures.len());
        return Ok(());
    }
    if batch_layout {
        research::write_batch_summary(
            &summaries,
            selection.group.as_deref(),
            &output_dir.join("batch_summary.csv"),
        )?;
        research::write_batch_failures(&failures, &output_dir.join("batch_failures.csv"))?;
        let audit_path = output_dir.join("batch_audit.txt");
        let audit = format!(
            "selection={}\nfactor_group={}\nresolved_factors={}\nstart={}\nend={}\ncompleted={}\nfailed={}\n",
            selection.label,
            selection.group.as_deref().unwrap_or("none"),
            selection.factor_names().join(","),
            config.start,
            config.end,
            summaries.len(),
            failures.len()
        );
        std::fs::write(&audit_path, audit)
            .with_context(|| format!("failed to write {}", audit_path.display()))?;
        if summaries.is_empty() {
            println!("No factor completed.");
        } else {
            let path = output_dir.join("batch_summary.csv");
            println!(
                "{}",
                std::fs::read_to_string(&path)
                    .with_context(|| format!("failed to read {}", path.display()))?
            );
        }
    } else {
        for name in ["summary.csv", "quantile_summary.csv"] {
            let path = output_dir.join(name);
            println!(
                "{}",
                std::fs::read_to_string(&path)
                    .with_context(|| format!("failed to read {}", path.display()))?
            );
        }
    }
    println!("Results: {}", output_dir.display());
    if !failures.is_empty() {
        anyhow::bail!(
            "{} factor(s) failed; see {}",
            failures.len(),
            output_dir.join("batch_failures.csv").display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_requires_a_destination_and_excludes_backtest_flags() {
        assert!(
            Cli::try_parse_from([
                "prismalpha",
                "compute",
                "--factor-group",
                "alpha101",
                "--save"
            ])
            .is_ok()
        );
        assert!(Cli::try_parse_from(["prismalpha", "compute", "--output-dir", "values"]).is_ok());
        assert!(Cli::try_parse_from(["prismalpha", "compute"]).is_err());
        assert!(
            Cli::try_parse_from(["prismalpha", "compute", "--save", "--fee-rate", "0.1"]).is_err()
        );
    }

    #[test]
    fn factor_flag_accepts_repeated_and_comma_separated_values() {
        assert!(Cli::try_parse_from(["prismalpha", "backtest", "--from-store", "--save"]).is_err());
        let cli = Cli::try_parse_from([
            "prismalpha",
            "backtest",
            "--group",
            "alpha101",
            "--factor",
            "alpha101.alpha001,alpha101.alpha003",
            "--factor",
            "alpha101.alpha005",
        ])
        .unwrap();
        match cli.command {
            Command::Backtest(args) => {
                assert_eq!(args.inputs.group.as_deref(), Some("alpha101"));
                assert_eq!(
                    args.inputs.factor,
                    [
                        "alpha101.alpha001",
                        "alpha101.alpha003",
                        "alpha101.alpha005"
                    ]
                );
            }
            _ => panic!("expected backtest"),
        }
    }
}
