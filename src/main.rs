//! prismalpha 命令行：按 ResearchConfig 运行单因子回测。

use std::path::PathBuf;

use chrono::NaiveDate;
use clap::{Args, Parser, Subcommand, ValueEnum};
use prismalpha::{
    common::config::DatabaseConfig,
    research::{
        self, LabelConfig, LabelConvention, ResearchConfig, UniversePolicy, factors::names,
    },
};

#[derive(Parser)]
#[command(name = "prismalpha", about = "因子研究命令行")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 运行单因子回测并写出结果目录
    Backtest(BacktestArgs),
}

#[derive(Args)]
struct BacktestArgs {
    /// TOML 运行配置；命令行参数覆盖其中的同名字段
    #[arg(long)]
    config: Option<PathBuf>,
    /// 数据库连接配置
    #[arg(long, default_value = "config.local.toml")]
    db_config: PathBuf,
    /// 因子名，例如 alpha003
    #[arg(long)]
    factor: Option<String>,
    /// 信号区间起点，含当天
    #[arg(long)]
    start: Option<NaiveDate>,
    /// 信号区间终点，含当天
    #[arg(long)]
    end: Option<NaiveDate>,
    /// 结果目录；缺省为 .data/backtests/{factor}_{start}_{end}
    #[arg(long)]
    output_dir: Option<PathBuf>,
    /// 收益取价口径
    #[arg(long, value_enum)]
    label: Option<LabelArg>,
    /// 信号日到建仓日的交易日数
    #[arg(long)]
    lag: Option<u32>,
    /// 是否屏蔽信号日 ST / *ST 的因子输入
    #[arg(long, value_parser = clap::value_parser!(bool))]
    exclude_st: Option<bool>,
    /// 是否包含科创板
    #[arg(long, value_parser = clap::value_parser!(bool))]
    include_star: Option<bool>,
    /// 是否输出逐年结果
    #[arg(long, value_parser = clap::value_parser!(bool))]
    yearly: Option<bool>,
}

#[derive(Clone, Copy, ValueEnum)]
enum LabelArg {
    NextOpen,
    NextClose,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    match Cli::parse().command {
        Command::Backtest(args) => backtest(args).await?,
    }
    Ok(())
}

async fn backtest(args: BacktestArgs) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let mut config = match &args.config {
        Some(path) => ResearchConfig::load(path)?,
        None => ResearchConfig {
            factor: required(
                args.factor.clone(),
                &format!(
                    "--factor is required when --config is absent; available: {}",
                    names().join(", ")
                ),
            )?,
            start: required(args.start, "--start is required when --config is absent")?,
            end: required(args.end, "--end is required when --config is absent")?,
            warmup_months: 2,
            label_months: 1,
            label: LabelConfig::default(),
            universe: UniversePolicy::default(),
            yearly: false,
            output_dir: None,
        },
    };
    if let Some(factor) = &args.factor {
        config.factor = factor.clone();
    }
    if let Some(start) = args.start {
        config.start = start;
    }
    if let Some(end) = args.end {
        config.end = end;
    }
    if let Some(dir) = &args.output_dir {
        config.output_dir = Some(dir.clone());
    }
    if let Some(label) = args.label {
        config.label.convention = match label {
            LabelArg::NextOpen => LabelConvention::NextOpen,
            LabelArg::NextClose => LabelConvention::NextClose,
        };
    }
    if let Some(lag) = args.lag {
        config.label.lag = lag;
    }
    if let Some(exclude_st) = args.exclude_st {
        config.universe.exclude_st = exclude_st;
    }
    if let Some(include_star) = args.include_star {
        config.universe.include_star = include_star;
    }
    if let Some(yearly) = args.yearly {
        config.yearly = yearly;
    }
    config.validate()?;
    let db = DatabaseConfig::load(&args.db_config)?;
    let output_dir = config.output_dir();
    println!(
        "Running {} over {}..{} (label={:?} lag={}, exclude_st={})",
        config.factor,
        config.start,
        config.end,
        config.label.convention,
        config.label.lag,
        config.universe.exclude_st
    );
    let mut result = research::execute(&config, &db).await?;
    research::write(&mut result, &output_dir)?;
    println!(
        "{}",
        std::fs::read_to_string(output_dir.join("summary.csv"))?
    );
    println!(
        "{}",
        std::fs::read_to_string(output_dir.join("quantile_summary.csv"))?
    );
    println!("Results: {}", output_dir.display());
    Ok(())
}

fn required<T>(
    value: Option<T>,
    message: &str,
) -> Result<T, Box<dyn std::error::Error + Send + Sync>> {
    value.ok_or_else(|| message.into())
}
