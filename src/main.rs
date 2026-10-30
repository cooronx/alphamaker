//! prismalpha 命令行：按 ResearchConfig 运行单因子回测。

use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::NaiveDate;
use clap::{Args, Parser, Subcommand};
use prismalpha::{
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
    /// 运行单因子回测并写出结果目录
    Backtest(BacktestArgs),
}

#[derive(Args)]
struct BacktestArgs {
    /// 数据库连接与回测参数共用的 TOML；命令行参数覆盖回测配置
    #[arg(long, default_value = "config.local.toml")]
    config: PathBuf,
    /// 因子名，例如 alpha001；当前支持 alpha001–alpha020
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
    /// 基准价格指数完整代码，默认 000300.XSHG
    #[arg(long)]
    benchmark: Option<String>,
    /// 双边手续费率，默认 0；卖出另加固定万分之五印花税
    #[arg(long)]
    fee_rate: Option<f64>,
    /// 因子行业去均值层级；none 关闭
    #[arg(long, value_parser = ["none", "industry_l1", "industry_l2", "industry_l3"])]
    industry_neutralization: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Backtest(args) => backtest(args).await?,
    }
    Ok(())
}

fn load_config(args: &BacktestArgs) -> Result<(ResearchConfig, DatabaseConfig)> {
    let mut config = ResearchConfig::load(&args.config)?;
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
    if let Some(lag) = args.lag {
        config.label_lag = lag;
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
    if let Some(benchmark) = &args.benchmark {
        config.benchmark = benchmark.clone();
    }
    if let Some(fee_rate) = args.fee_rate {
        config.fee_rate = fee_rate;
    }
    if let Some(column) = &args.industry_neutralization {
        config.industry_neutralization = (column != "none").then(|| column.clone());
    }
    config.validate()?;
    let db = DatabaseConfig::load(&args.config)?;
    Ok((config, db))
}

async fn backtest(args: BacktestArgs) -> Result<()> {
    let (config, db) = load_config(&args)?;
    let output_dir = config.output_dir();
    println!(
        "Running {} over {}..{} (lag={}, exclude_st={})",
        config.factor, config.start, config.end, config.label_lag, config.universe.exclude_st
    );
    let mut result = research::execute(&config, &db).await?;
    research::write(&mut result, &output_dir)?;
    for name in ["summary.csv", "quantile_summary.csv"] {
        let path = output_dir.join(name);
        println!(
            "{}",
            std::fs::read_to_string(&path)
                .with_context(|| format!("failed to read {}", path.display()))?
        );
    }
    println!("Results: {}", output_dir.display());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_config_loads_database_and_research_with_cli_overrides() -> Result<()> {
        let Command::Backtest(default_args) =
            Cli::try_parse_from(["prismalpha", "backtest"])?.command;
        assert_eq!(default_args.config, PathBuf::from("config.local.toml"));
        let path = std::env::temp_dir().join(format!(
            "prismalpha-config-{}-{}.toml",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        std::fs::write(
            &path,
            r#"
factor = "alpha003"
start = "2024-01-01"
end = "2024-12-31"
fee_rate = 0.0001
[db_gildata]
host = "localhost"
port = 3306
database = "gildata"
name = "test"
pass = "test-password"
[ckdb_cquote]
host = "localhost"
http_port = 8123
dbname = "cquote"
username = "test"
pass = "test-password"
"#,
        )?;
        let Command::Backtest(args) =
            Cli::try_parse_from(["prismalpha", "backtest", "--config", path.to_str().unwrap()])?
                .command;
        let (config, db) = load_config(&args)?;
        assert_eq!(config.factor, "alpha003");
        assert_eq!(config.fee_rate, 0.0001);
        let opts: mysql::Opts = db.gildata_opts().into();
        assert_eq!(opts.get_db_name(), Some("gildata"));
        let Command::Backtest(args) = Cli::try_parse_from([
            "prismalpha",
            "backtest",
            "--config",
            path.to_str().unwrap(),
            "--factor",
            "alpha001",
            "--industry-neutralization",
            "industry_l1",
            "--fee-rate",
            "0.0002",
            "--benchmark",
            "399001.XSHE",
        ])?
        .command;
        let (config, _) = load_config(&args)?;
        assert_eq!(config.factor, "alpha001");
        assert_eq!(config.fee_rate, 0.0002);
        assert_eq!(
            config.industry_neutralization.as_deref(),
            Some("industry_l1")
        );
        assert_eq!(config.benchmark, "399001.XSHE");
        std::fs::remove_file(path)?;
        Ok(())
    }
}
