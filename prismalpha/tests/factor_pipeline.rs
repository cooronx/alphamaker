use anyhow::{Result, ensure};
use std::{fs, process::Command};

#[test]
fn incremental_compute_and_stored_backtest_match_direct_run() -> Result<()> {
    let root = std::env::temp_dir().join(format!("prismalpha-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root)?;
    fs::write(
        root.join("config.local.toml"),
        r#"
start="2025-01-12"
end="2025-01-20"
factor="alpha101.alpha033"
[universe]
exclude_st=false
exclude_delisting=false
[duckdb_qdata]
path="market.duckdb"
[duckdb_factor]
path="factor.duckdb"
"#,
    )?;
    let db = duckdb::Connection::open(root.join("market.duckdb"))?;
    db.execute_batch(include_str!("../../qdata/src/init.sql"))?;
    db.execute_batch("
        INSERT INTO security(security_id,symbol,code,market,instrument_type,source)
        SELECT 'stock:'||code,code||'.XSHE',code,'XSHE','stock','test'
        FROM (VALUES ('000001'),('000002'),('000003')) s(code);
        INSERT INTO trade_calendar SELECT market, DATE '2025-01-01'+i::INT,true,'test',now()
        FROM (VALUES ('XSHG'),('XSHE')) m(market) CROSS JOIN range(20) t(i);
        INSERT INTO daily_bar(security_id,trade_date,open,high,low,close,volume,amount,source,has_price_limit,price_limit_source)
        SELECT security_id,calendar_date,10+code::INT*day(calendar_date),100,1,11,100,1050,'test',false,'test'
        FROM security JOIN trade_calendar USING(market);
        INSERT INTO adjustment_factor SELECT security_id,'2025-01-01',1,'test',now() FROM security;
    ")?;
    drop(db);
    let run = |args: &[&str]| -> Result<()> {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_prismalpha"));
        cmd.current_dir(&root).args(args);
        if args[0] == "backtest" {
            cmd.args(["--backtest-db", "results.duckdb"]);
        }
        let result = cmd.output()?;
        ensure!(
            result.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(())
    };
    // 因子生产阶段没有基准，也没有信号截止日之后的日历。
    let short = run(&[
        "compute",
        "--factor",
        "alpha101.alpha033,alpha101.alpha019",
        "--save",
    ])
    .unwrap_err();
    assert!(
        short
            .to_string()
            .contains("alpha101.alpha019 requires 250 warmup")
    );
    assert!(!root.join("factor.duckdb").exists());
    run(&["compute", "--end", "2025-01-15", "--save"])?;
    run(&[
        "compute",
        "--start",
        "2025-01-16",
        "--save",
        "--output-dir",
        "signals",
    ])?;
    assert!(root.join("signals/alpha101.alpha033.parquet").exists());
    let db = duckdb::Connection::open(root.join("market.duckdb"))?;
    db.execute_batch("
        INSERT INTO security(security_id,symbol,code,market,instrument_type,source)
        VALUES ('index:000300','000300.XSHG','000300','XSHG','index','test');
        INSERT INTO trade_calendar SELECT market, DATE '2025-01-21'+i::INT,true,'test',now()
        FROM (VALUES ('XSHG'),('XSHE')) m(market) CROSS JOIN range(11) t(i);
        INSERT INTO daily_bar(security_id,trade_date,open,high,low,close,volume,amount,source,has_price_limit,price_limit_source)
        SELECT security_id,calendar_date,10+code::INT*day(calendar_date),10000,1,11,100,1050,'test',if(instrument_type='stock',false,NULL),if(instrument_type='stock','test',NULL)
        FROM security JOIN trade_calendar USING(market) WHERE instrument_type='index' OR calendar_date>'2025-01-20';
    ")?;
    drop(db);
    run(&["backtest", "--from-store"])?;
    assert!(!root.join("summary.csv").exists());
    run(&["backtest", "--output-dir", "direct"])?;
    run(&["backtest", "--from-store", "--output-dir", "stored"])?;
    assert!(
        fs::read_to_string(root.join("stored/data_audit.txt"))?.contains("factor_source=store")
    );
    for file in ["coverage.csv", "ic.csv", "portfolio_daily.csv"] {
        assert_eq!(
            fs::read_to_string(root.join("direct").join(file))?,
            fs::read_to_string(root.join("stored").join(file))?,
            "{file}"
        );
    }
    run(&["backtest", "--from-store", "--fee-rate", "0.001"])?;
    let results = duckdb::Connection::open(root.join("results.duckdb"))?;
    for (table, expected) in [
        ("backtest_profile", 2),
        ("factor_summary", 6),
        ("portfolio_summary", 60),
        ("factor_daily", 54),
    ] {
        let count: i64 =
            results.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))?;
        assert_eq!(count, expected, "{table}");
    }
    drop(results);
    run(&["export-training-data", "--output-dir", "snapshot"])?;
    let db = duckdb::Connection::open(root.join("factor.duckdb"))?;
    db.execute("COPY (SELECT dt AS signal_date,symbol,value AS score FROM factor_data ORDER BY dt,symbol) TO ? (HEADER,FORMAT CSV)",[root.join("scores.csv").to_str().unwrap()])?;
    drop(db);
    run(&[
        "backtest-scores",
        "--data-dir",
        "snapshot",
        "--scores",
        "scores.csv",
        "--output-dir",
        "external",
    ])?;
    for file in ["coverage.csv", "ic.csv", "quantile_returns.csv"] {
        assert_eq!(
            fs::read_to_string(root.join("direct").join(file))?,
            fs::read_to_string(root.join("external").join(file))?,
            "{file}"
        );
    }
    fs::remove_dir_all(root)?;
    Ok(())
}
