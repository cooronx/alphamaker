//! qdata 原始行情只读适配。区间按 [effective_date, valid_to) 解释。
use super::config::{QdataAdjustment, QdataConfig};

use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use duckdb::{AccessMode, Config, Connection, Row};

use crate::{
    data::LoadedData,
    data::loader::DataRequest,
    domain::{
        AdjustmentEvent, DailyQuote, IndustryMembership, IndustryScheme, InstrumentType, MarketCap,
        SecurityId, StEvent, TradingCalendar, TradingLimits,
    },
};

fn stock(row: &Row<'_>) -> Result<SecurityId> {
    SecurityId::parse_with_type(&row.get::<_, String>(0)?, InstrumentType::Stock)
}

pub fn load(
    source: &QdataConfig,
    config: &DataRequest<'_>,
    needs_cap: bool,
    needs_industry: bool,
) -> Result<LoadedData> {
    let db = Connection::open_with_flags(
        &source.path,
        Config::default().access_mode(AccessMode::ReadOnly)?,
    )?;
    let start = config.start;
    let end = config.end;
    let days = |market: &str| -> Result<Vec<NaiveDate>> {
        let mut stmt = db.prepare(
            "SELECT calendar_date FROM trade_calendar
            WHERE market=? AND is_open AND calendar_date BETWEEN ? AND ? ORDER BY 1",
        )?;
        Ok(stmt
            .query_map(duckdb::params![market, start, end], |r| r.get(0))?
            .collect::<duckdb::Result<_>>()?)
    };
    let calendar = TradingCalendar::new(days("XSHG")?)?;
    ensure!(
        calendar.as_slice() == days("XSHE")?,
        "qdata market calendars disagree"
    );
    let prefixes = config.universe.active_prefixes();
    // 全部事实表按稳定 ID 关联，用主表当前代码作为同一次回测中的统一键。
    // 入池则按当日有效代码判断，不能用当前前缀回溯筛掉历史持仓。
    let has_history: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM duckdb_tables() WHERE table_name='security_symbol_history')",
        [],
        |r| r.get(0),
    )?;
    let matches = |code: &str| prefixes.iter().any(|p| code.starts_with(p));
    let mut periods =
        std::collections::HashMap::<SecurityId, Vec<(NaiveDate, NaiveDate, bool)>>::new();
    if has_history {
        let mut stmt = db.prepare(
            "SELECT s.symbol, h.symbol, h.valid_from, h.valid_to
            FROM security_symbol_history h JOIN security s USING(security_id)
            WHERE h.instrument_type='stock' AND h.source='ftshare_timeline'
              AND h.valid_from<=? AND (h.valid_to IS NULL OR h.valid_to>?)",
        )?;
        let mut rows = stmt.query([end, start])?;
        while let Some(row) = rows.next()? {
            let code: String = row.get(1)?;
            periods.entry(stock(row)?).or_default().push((
                row.get(2)?,
                row.get::<_, Option<NaiveDate>>(3)?
                    .unwrap_or(NaiveDate::MAX),
                matches(&code),
            ));
        }
    }
    let mut quotes = Vec::new();
    let mut benchmark = Vec::new();
    let mut stmt = db.prepare(
        "SELECT symbol, trade_date, open::DOUBLE, high::DOUBLE, low::DOUBLE,
        close::DOUBLE, volume::DOUBLE, amount::DOUBLE,
        -- FTShare 个别限价偏离整分 0.000001 元，在转浮点前消除尾差。
        if(abs(limit_up-round(limit_up,2))=0.000001,round(limit_up,2),limit_up)::DOUBLE,
        if(abs(limit_down-round(limit_down,2))=0.000001,round(limit_down,2),limit_down)::DOUBLE,
        is_suspended, has_price_limit IS NULL, instrument_type
        FROM daily_bar JOIN security USING(security_id)
        WHERE (instrument_type='stock' AND trade_date BETWEEN ? AND ?)
           OR (instrument_type='index' AND symbol=? AND trade_date BETWEEN ? AND ?)
        ORDER BY symbol, trade_date",
    )?;
    let mut rows = stmt.query(duckdb::params![
        start,
        end,
        config.benchmark.map(|b| b.0),
        config.benchmark.map(|b| b.1),
        config.benchmark.map(|b| b.2)
    ])?;
    while let Some(r) = rows.next()? {
        let is_stock = r.get::<_, String>(12)? == "stock";
        let date = r.get(1)?;
        let mut outside_universe = false;
        let security = if is_stock {
            let id = stock(r)?;
            if let Some(history) = periods.get(&id) {
                if !history.iter().any(|p| p.2) {
                    continue;
                }
                let period = history
                    .iter()
                    .find(|&&(left, right, _)| left <= date && date < right)
                    .with_context(|| {
                        format!("missing symbol history for {} on {date}", id.full_code())
                    })?;
                outside_universe = !period.2;
            } else if !matches(&id.code) {
                continue;
            }
            id
        } else {
            SecurityId::parse_with_type(&r.get::<_, String>(0)?, InstrumentType::Index)?
        };
        let bar = DailyQuote {
            security,
            date,
            outside_universe,
            open: r.get(2)?,
            high: r.get(3)?,
            low: r.get(4)?,
            close: r.get(5)?,
            volume: r.get(6)?,
            amount: r.get(7)?,
            vwap: None,
            limits: TradingLimits {
                up: r.get(8)?,
                down: r.get(9)?,
                suspended: r.get(10)?,
                unknown_price_limit: is_stock && r.get(11)?,
            },
        };
        if is_stock {
            quotes.push(bar)
        } else {
            benchmark.push(bar)
        }
    }
    ensure!(
        !quotes.is_empty() && (config.benchmark.is_none() || !benchmark.is_empty()),
        "missing qdata stocks or requested benchmark"
    );
    let mut adjustments = Vec::new();
    let (table, column) = match source.adjustment {
        QdataAdjustment::Raw => ("adjustment_factor", "cumulative_factor"),
        QdataAdjustment::Reference => ("reference_adjustment", "reference_factor"),
    };
    let mut stmt = db
        .prepare(&format!(
            "SELECT symbol, ex_date, {column}::DOUBLE FROM {table}
        JOIN security USING(security_id) WHERE ex_date<=? ORDER BY symbol,ex_date"
        ))
        .with_context(|| format!("cannot read qdata {table}.{column}; check qdata schema"))?;
    let mut rows = stmt.query([end])?;
    let securities: std::collections::HashSet<_> = quotes
        .chunk_by(|a, b| a.security == b.security)
        .map(|bars| &bars[0].security)
        .collect();
    while let Some(r) = rows.next()? {
        let security = stock(r)?;
        if !securities.contains(&security) {
            continue;
        }
        let ex_date = r.get(1)?;
        let cumulative_factor = r.get::<_, Option<f64>>(2)?.with_context(|| {
            format!("missing qdata {column} for {} on {ex_date}; check previous close and sync limits for pre_close", security.full_code())
        })?;
        adjustments.push(AdjustmentEvent {
            security,
            ex_date,
            cumulative_factor,
        });
    }
    // qdata 首条是观测基准，不能沿用事件库在首条之前默认复权因子为 1 的规则。
    let first_factors: std::collections::HashMap<_, _> = adjustments
        .iter()
        .rev()
        .map(|event| (&event.security, event.ex_date))
        .collect();
    for bars in quotes.chunk_by(|a, b| a.security == b.security) {
        let first = &bars[0];
        ensure!(
            first_factors
                .get(&first.security)
                .is_some_and(|date| *date <= first.date),
            "missing initial qdata adjustment factor for {} on {}",
            first.security.full_code(),
            first.date
        );
    }
    let mut st_events = Vec::new();
    if config.universe.exclude_st || config.universe.exclude_delisting {
        // 关闭退市过滤时兼容没有 is_delisting 列的旧库。
        let flag = if config.universe.exclude_delisting {
            "is_delisting"
        } else {
            "false"
        };
        let mut stmt = db
            .prepare(&format!(
                "SELECT symbol,effective_date,valid_to,risk_status,{flag}
            FROM security_status JOIN security USING(security_id)
            WHERE effective_date<=? AND (valid_to IS NULL OR valid_to>?)
            AND (risk_status IS NOT NULL OR {flag}) ORDER BY symbol,effective_date"
            ))
            .context("cannot read qdata risk history; upgrade qdata and sync status")?;
        let mut rows = stmt.query([end, start])?;
        let mut seen = false;
        while let Some(r) = rows.next()? {
            let status = r.get::<_, Option<String>>(3)?;
            seen |= status.is_some() || !config.universe.exclude_st;
            let status = status.as_deref().unwrap_or_default();
            let is_delisting = r.get::<_, Option<bool>>(4)?.context(
                "missing qdata is_delisting; resync status before enabling exclude_delisting",
            )?;
            if status != "st" && status != "star_st" && !is_delisting {
                continue;
            }
            let date = r.get(1)?;
            // qdata 未存公告日，只能按生效日处理。
            let event = StEvent {
                security: stock(r)?,
                effective_date: date,
                published_date: date,
                is_st: status == "st",
                is_star_st: status == "star_st",
                is_delisting,
            };
            st_events.push(event.clone());
            if let Some(until) = r.get::<_, Option<NaiveDate>>(2)? {
                st_events.push(StEvent {
                    effective_date: until,
                    published_date: until,
                    is_st: false,
                    is_star_st: false,
                    is_delisting: false,
                    ..event
                });
            }
        }
        ensure!(seen, "missing qdata risk history");
    }
    let mut industries = Vec::new();
    if needs_industry {
        let mut stmt = db.prepare("SELECT symbol,effective_date,valid_to,level1_code,level2_code
            FROM industry_membership JOIN security USING(security_id) WHERE scheme='shenwan' AND scheme_version='2021'
            AND effective_date<=? AND (valid_to IS NULL OR valid_to>?)")?;
        let mut rows = stmt.query([end, start])?;
        while let Some(r) = rows.next()? {
            industries.push(IndustryMembership {
                security: stock(r)?,
                as_of: r.get(1)?,
                valid_to: r.get(2)?,
                scheme: IndustryScheme::Shenwan,
                level1: r.get(3)?,
                level2: r.get(4)?,
                level3: None,
            });
        }
        ensure!(!industries.is_empty(), "missing qdata Shenwan 2021 history");
    }
    let mut market_caps = Vec::new();
    if needs_cap {
        let mut stmt = db.prepare(
            "SELECT symbol,trade_date,total_market_cap::DOUBLE FROM daily_market_cap
            JOIN security USING(security_id) WHERE trade_date BETWEEN ? AND ?",
        )?;
        let mut rows = stmt.query([start, end])?;
        while let Some(r) = rows.next()? {
            market_caps.push(MarketCap {
                security: stock(r)?,
                date: r.get(1)?,
                total: r.get(2)?,
            });
        }
        ensure!(!market_caps.is_empty(), "missing qdata market caps");
    }
    Ok(LoadedData {
        calendar,
        quotes,
        adjustments,
        st_events,
        benchmark,
        market_caps,
        industries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{data::panel, sources::DatabaseConfig};

    use crate::research::ResearchConfig;
    fn request(config: &ResearchConfig) -> DataRequest<'_> {
        DataRequest {
            start: config.warmup_start(),
            end: config.label_data_end(),
            universe: &config.universe,
            benchmark: Some((&config.benchmark, config.start, config.end)),
            columns: &[
                crate::data::schema::PanelColumn::MarketCap,
                crate::data::schema::PanelColumn::IndustryL2,
            ],
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn standalone_qdata_respects_intervals_and_execution_limits() -> Result<()> {
        let dir = std::env::temp_dir().join(uuid::Uuid::new_v4().to_string());
        std::fs::create_dir(&dir)?;
        let path = dir.join("test.toml");
        std::fs::write(
            &path,
            "start='2025-01-02'\nend='2025-01-03'\nindustry_neutralization='industry_l2'\nmarket_cap_neutralization=true\n[universe]\nexclude_delisting=false\n[duckdb_qdata]\npath='test.duckdb'",
        )?;
        let db = Connection::open(dir.join("test.duckdb"))?;
        db.execute_batch(include_str!("../../../qdata/src/init.sql"))?;
        db.execute_batch("INSERT INTO security(security_id,symbol,code,market,instrument_type,source) VALUES
        ('stock:000001.XSHE','000001.XSHE','000001','XSHE','stock','test'),
        ('index:000300.XSHG','000300.XSHG','000300','XSHG','index','test');
        INSERT INTO trade_calendar SELECT market,d,true,'test',now() FROM security CROSS JOIN
        (VALUES (DATE '2025-01-02'),(DATE '2025-01-03'),(DATE '2025-01-06')) days(d);
        INSERT INTO daily_bar(security_id,trade_date,open,high,low,close,volume,amount,source)
        SELECT security_id,calendar_date,10,12,9,11,100,1050,'test' FROM security JOIN trade_calendar USING(market);
        UPDATE daily_bar SET has_price_limit=false,price_limit_source='test' WHERE trade_date='2025-01-03' AND security_id LIKE 'stock:%';
        UPDATE daily_bar SET has_price_limit=true,price_limit_source='ftshare',limit_down=9.999999,limit_up=12.345
        WHERE trade_date='2025-01-06' AND security_id LIKE 'stock:%';
        INSERT INTO adjustment_factor VALUES ('stock:000001.XSHE','2025-01-02',2,'test',now());
        INSERT INTO security_status(security_id,effective_date,valid_to,risk_status,name,source,updated_at) VALUES ('stock:000001.XSHE','2025-01-02','2025-01-03','star_st',NULL,'test',now());
        INSERT INTO industry_membership VALUES ('stock:000001.XSHE','shenwan','2021','2025-01-02','2025-01-03','a',NULL,'b',NULL,'test',now());
        INSERT INTO daily_market_cap VALUES ('stock:000001.XSHE','2025-01-02',100,'test',now());")?;
        drop(db);
        let data = crate::data::load(
            &request(&ResearchConfig::load(&path)?),
            &DatabaseConfig::load(&path)?,
        )
        .await?;
        assert_eq!(data.benchmark.len(), 2);
        assert_eq!(data.quotes[2].limits.up, Some(12.345));
        let (panel, _) = panel::build(
            data.calendar.as_slice(),
            data.quotes,
            data.adjustments,
            data.market_caps,
            data.industries,
        )?;
        assert_eq!(panel.column("vwap")?.f64()?.get(0), Some(10.5));
        assert_eq!(panel.column("market_cap")?.f64()?.get(0), Some(100.));
        assert_eq!(panel.column("industry_l2")?.str()?.get(1), None);
        for col in ["can_buy", "can_sell"] {
            assert_eq!(panel.column(col)?.bool()?.get(0), Some(false));
            assert_eq!(panel.column(col)?.bool()?.get(1), Some(true));
        }
        assert_eq!(panel.column("can_sell")?.bool()?.get(2), Some(false));
        let masked = panel::apply_st_mask(panel.clone(), &data.st_events)?;
        assert_eq!(masked.column("open")?.f64()?.get(0), None);
        assert_eq!(masked.column("open")?.f64()?.get(1), Some(10.));

        let raw = DatabaseConfig::load(&path)?;
        let config = ResearchConfig::load(&path)?;
        let mut compute = config.clone();
        compute.benchmark = "unavailable".into();
        compute.label_lag = 0;
        compute.fee_rate = -1.0;
        compute.factor = Some("alpha101.alpha033".into());
        let selection = compute.resolve_selection()?;
        let inputs = crate::research::runner::prepare_compute(&compute, &raw, &selection).await?;
        let values = inputs.compute(selection.factors[0])?;
        assert_eq!(values.height(), 2);
        assert_eq!(values.column("value")?.null_count(), 1);
        let mut policy = ResearchConfig::load(&path)?;
        policy.universe.exclude_delisting = true;
        let src = raw.duckdb_qdata.as_ref().unwrap();
        assert!(load(src, &request(&policy), false, false).is_err());
        let db = Connection::open(dir.join("test.duckdb"))?;
        db.execute_batch("UPDATE security_status SET is_delisting=false;
            INSERT INTO security_status(security_id,effective_date,valid_to,name,is_delisting,source)
            VALUES ('stock:000001.XSHE','2025-01-03','2025-01-06','示例退',true,'test');")?;
        drop(db);
        for (exclude_st, exclude_delisting) in
            [(true, true), (false, true), (true, false), (false, false)]
        {
            policy.universe.exclude_st = exclude_st;
            policy.universe.exclude_delisting = exclude_delisting;
            let history = load(src, &request(&policy), false, false)?.st_events;
            let filtered = panel::apply_risk_mask(panel.clone(), &history, &policy.universe)?;
            let open = filtered.column("open")?.f64()?;
            assert_eq!(open.get(0).is_none(), exclude_st);
            assert_eq!(open.get(1).is_none(), exclude_delisting);
            assert_eq!(open.get(2), Some(10.));
        }
        let text = std::fs::read_to_string(&path)?;
        std::fs::write(&path, format!("{text}\nadjustment='unknown'"))?;
        assert!(DatabaseConfig::load(&path).is_err());
        std::fs::write(&path, format!("{text}\nadjustment='reference'"))?;
        let reference = DatabaseConfig::load(&path)?;
        assert_ne!(
            raw.factor_source_identity()?,
            reference.factor_source_identity()?
        );

        let db = Connection::open(dir.join("test.duckdb"))?;
        db.execute_batch(
            "INSERT INTO adjustment_factor VALUES
            ('stock:000001.XSHE','2025-01-03',2.4,'ftshare',now());",
        )?;
        drop(db);
        let original = load(
            raw.duckdb_qdata.as_ref().unwrap(),
            &request(&config),
            false,
            false,
        )?;
        assert_eq!(original.adjustments[1].cumulative_factor, 2.4);
        let source = reference.duckdb_qdata.as_ref().unwrap();
        let err = load(source, &request(&config), false, false).err().unwrap();
        assert!(
            err.to_string()
                .contains("missing qdata reference_factor for 000001.XSHE on 2025-01-03")
        );
        let db = Connection::open(dir.join("test.duckdb"))?;
        db.execute_batch("UPDATE daily_bar SET pre_close=8 WHERE trade_date='2025-01-03'")?;
        drop(db);
        let rebuilt = load(source, &request(&config), false, false)?;
        assert_eq!(rebuilt.adjustments[1].cumulative_factor, 2.0 * 11.0 / 8.0);
        let db = Connection::open(dir.join("test.duckdb"))?;
        db.execute_batch("UPDATE security SET symbol='302123.XSHE',code='302123' WHERE instrument_type='stock';
            INSERT INTO security_symbol_history(security_id,instrument_type,symbol,valid_from,valid_to,source) VALUES
            ('stock:000001.XSHE','stock','000001.XSHE','2000-01-01','2025-01-03','ftshare_timeline'),
            ('stock:000001.XSHE','stock','302123.XSHE','2025-01-03',NULL,'ftshare_timeline');")?;
        drop(db);
        let switched = load(src, &request(&config), true, true)?;
        assert_eq!(switched.quotes[0].security, switched.quotes[1].security);
        let (frame, stats) = panel::build(
            switched.calendar.as_slice(),
            switched.quotes,
            switched.adjustments,
            switched.market_caps,
            switched.industries,
        )?;
        assert_eq!(stats.securities, 1);
        assert_eq!(frame.column("open")?.f64()?.get(0), Some(10.));
        assert_eq!(frame.column("open")?.f64()?.get(1), None);
        assert_eq!(frame.column("can_sell")?.bool()?.get(1), Some(true));
        assert_eq!(frame.column("adjusted_close")?.f64()?.get(1), Some(13.2));
        policy.universe.prefixes.push("302".into());
        let both = load(src, &request(&policy), false, false)?;
        assert!(both.quotes.iter().all(|q| !q.outside_universe));
        std::fs::remove_dir_all(dir)?;
        Ok(())
    }
}
