//! 每个因子的三个周期在同一事务内替换，计算期间不持有回测库的写锁。
use std::{fs, path::Path, thread, time::Duration};

use anyhow::{Result, bail, ensure};
use duckdb::{Connection, appender_params_from_iter, params, types::Value};
use polars::prelude::{AnyValue, DataFrame, DataType};
use prismalpha::research::{ResearchConfig, RunResult, config::SELL_STAMP_TAX_RATE};

fn open(path: &Path) -> Result<Connection> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    for _ in 0..50 {
        match Connection::open(path) {
            Err(e) if e.to_string().contains("lock") => thread::sleep(Duration::from_millis(100)),
            result => return Ok(result?),
        }
    }
    Ok(Connection::open(path)?)
}

// 只将入库用到的 Polars 列传给 DuckDB，临时表名称和列名均来自程序常量。
fn stage(db: &Connection, name: &str, frame: &DataFrame, names: &str) -> Result<()> {
    let frame = frame.select(names.split_whitespace())?;
    let mut fields = Vec::new();
    for col in frame.columns() {
        let ty = match col.dtype() {
            DataType::Date => "DATE",
            DataType::UInt32 | DataType::UInt64 => "BIGINT",
            DataType::Float64 => "DOUBLE",
            DataType::String => "VARCHAR",
            other => bail!("unsupported {name} type {other}"),
        };
        fields.push(format!("{} {ty}", col.name()));
    }
    db.execute_batch(&format!("CREATE TEMP TABLE {name} ({})", fields.join(",")))?;
    let mut app = db.appender(name)?;
    let mut values = Vec::with_capacity(frame.width());
    for i in 0..frame.height() {
        values.clear();
        for col in frame.columns() {
            values.push(match col.get(i)? {
                AnyValue::Null => Value::Null,
                AnyValue::Date(d) => Value::Date32(d),
                AnyValue::UInt32(n) => Value::UInt(n),
                AnyValue::UInt64(n) => Value::UBigInt(n),
                AnyValue::Float64(x) if x.is_finite() => Value::Double(x),
                AnyValue::String(s) => Value::Text(s.into()),
                other => bail!("invalid {name} value {other}"),
            });
        }
        app.append_row(appender_params_from_iter(&values))?;
    }
    app.flush()?;
    Ok(())
}

pub fn save(path: &Path, config: &ResearchConfig, factor: &str, result: &RunResult) -> Result<()> {
    let mut db = open(path)?;
    let tx = db.transaction()?;
    tx.execute_batch(include_str!("../backtest.sql"))?;
    let mut prefixes = config.universe.active_prefixes();
    prefixes.sort_unstable();
    prefixes.dedup();
    let industry = config.industry_neutralization.as_deref().unwrap_or("none");
    tx.execute(
        "CREATE TEMP TABLE settings AS SELECT ? AS industry_neutralization,
        ? AS market_cap_neutralization, ? AS benchmark, ? AS universe_prefixes, ? AS include_star,
        ? AS exclude_st, ? AS exclude_delisting, ? AS fee_rate, ? AS stamp_tax_rate,
        ? AS label_lag, ? AS adjustment, 10 AS quantile_count",
        params![
            industry,
            config.market_cap_neutralization,
            config.benchmark,
            prefixes.join(","),
            config.universe.include_star,
            config.universe.exclude_st,
            config.universe.exclude_delisting,
            config.fee_rate,
            SELL_STAMP_TAX_RATE,
            config.label_lag,
            result.adjustment_sources
        ],
    )?;
    let label = format!(
        "{industry}{} · {}",
        if config.market_cap_neutralization {
            " + market_cap"
        } else {
            ""
        },
        config.benchmark
    );
    tx.execute(
        "INSERT INTO backtest_profile SELECT nextval('profile_seq'), ?, s.* FROM settings s
        WHERE NOT EXISTS (SELECT 1 FROM backtest_profile NATURAL JOIN settings)",
        [label],
    )?;
    let profile: i32 = tx.query_row(
        "SELECT profile_id FROM backtest_profile NATURAL JOIN settings",
        [],
        |r| r.get(0),
    )?;
    let metrics = &result.overall;
    let portfolio = &result.portfolio;
    stage(
        &tx,
        "stats",
        &metrics.summary,
        "horizon rank_ic_mean rank_ic_std rank_icir rank_ic_positive_ratio rank_ic_same_direction_ratio rank_ic_count monotonicity regression_t_mean regression_t_count",
    )?;
    stage(
        &tx,
        "returns_by_group",
        &metrics.quantile_summary,
        "horizon quantile mean_return",
    )?;
    stage(
        &tx,
        "portfolios",
        &portfolio.summary,
        "horizon quantile total_return annualized_return annualized_volatility benchmark_return relative_return max_drawdown sharpe total_turnover trading_days",
    )?;
    stage(&tx, "signals", &metrics.ic, "signal_date horizon rank_ic")?;
    stage(
        &tx,
        "positions",
        &portfolio.daily,
        "date horizon quantile nav turnover",
    )?;
    stage(
        &tx,
        "benchmarks",
        &portfolio.benchmark,
        "date benchmark nav",
    )?;

    // 直接计算且未保存原始因子时复用已有 ID，首次出现时由回测库分配。
    tx.execute("CREATE TEMP TABLE target AS SELECT ? AS profile_id,
        coalesce(?::UUID, (SELECT factor_id FROM factor_summary WHERE factor_name=? LIMIT 1), uuid()) AS factor_id,
        ? AS factor_name, ?::DATE AS start_date, ?::DATE AS end_date, current_timestamp AS updated_at",
        params![profile, result.factor_id, factor, factor, config.start, config.end])?;
    tx.execute_batch(include_str!("save_results.sql"))?;
    let valid: bool = tx.query_row("SELECT count(*) = ? AND sum(n_dates) = ?
        AND (SELECT count(*) FROM portfolio_summary JOIN target USING(profile_id,factor_id)
             JOIN stats USING(horizon)) = ?
        FROM (SELECT horizon, count(*) AS n_dates FROM factor_daily JOIN target USING(profile_id,factor_id)
              JOIN stats USING(horizon) GROUP BY horizon) d
        JOIN portfolios USING(horizon) WHERE quantile=1 AND n_dates=trading_days+1",
        params![metrics.summary.height() as i64, metrics.ic.height() as i64, (metrics.summary.height()*10) as i64], |r|r.get(0))?;
    ensure!(
        valid && metrics.summary.height() > 0,
        "incomplete backtest for {factor}"
    );
    tx.commit()?;
    Ok(())
}
