use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use mysql::{params, prelude::Queryable};

use super::{
    market::{from_juyuan, to_juyuan},
    universe::{CODE_PERIODS, STOCK_CATEGORY, STOCK_UNIVERSE_FILTER},
};
use crate::domain::{InstrumentType, Market, SecurityId, StEvent, StockRisk};

// 叠加/部分撤销风险及撤销 PT 后，需结合该事件的历史简称判断剩余状态。
const ST_FLAGS: &str = r#"
       COALESCE(st.SpecialTradeType IN (1, 7) OR
           (st.SpecialTradeType IN (4, 12, 13, 15) AND
            st.SecurityAbbr REGEXP '^(S|G)?ST'), 0) AS is_st,
       COALESCE(st.SpecialTradeType IN (5, 8, 14) OR
           (st.SpecialTradeType IN (4, 12, 13, 15) AND
            st.SecurityAbbr REGEXP '^(S|G)?[*]ST'), 0) AS is_star_st,
       COALESCE(st.SpecialTradeType = 9, 0) AS is_delisting
"#;

const STOCK_RISKS_SQL: &str = r#"
SELECT COALESCE(c.SecuCode, sm.SecuCode) AS symbol_id, sm.SecuMarket,
       {st_flags},
       DATEDIFF(:date, sm.ListedDate) < 60 AS is_new,
       EXISTS (
           SELECT 1 FROM lc_suspendresumption sr
           WHERE sr.InnerCode = sm.InnerCode
             AND sr.SuspendDate < DATE_ADD(:date, INTERVAL 1 DAY)
             AND (sr.ResumptionDate IS NULL OR DATE(sr.ResumptionDate) = '1900-01-01'
                  OR sr.ResumptionDate >= DATE_ADD(:date, INTERVAL 1 DAY))
       ) AS is_suspended
FROM secumain sm
{code_periods}
  AND c.BeginDate <= :date AND (c.StopDate IS NULL OR c.StopDate > :date)
LEFT JOIN lc_specialtrade st ON st.ID = (
    SELECT n.ID FROM lc_specialtrade n
    WHERE n.InnerCode = sm.InnerCode
      AND n.SpecialTradeTime < DATE_ADD(:date, INTERVAL 1 DAY)
      AND n.InfoPublDate < DATE_ADD(:date, INTERVAL 1 DAY)
    ORDER BY DATE(n.SpecialTradeTime) DESC, n.InfoPublDate DESC, n.ID DESC LIMIT 1
)
WHERE {stock_universe}
ORDER BY 1, 2
"#;

pub fn query_stock_risks(conn: &mut impl Queryable, date: NaiveDate) -> Result<Vec<StockRisk>> {
    // 与批量历史查询共用科创板事件解析；不能只修复回测加载入口。
    let star_history = query_star_st_history(conn, date)?;
    let star_states: HashMap<_, _> = star_history
        .iter()
        .map(|e| {
            (
                (e.security.code.as_str(), e.security.market),
                (e.is_st, e.is_star_st, e.is_delisting),
            )
        })
        .collect();
    let sql = STOCK_RISKS_SQL
        .replace("{stock_universe}", STOCK_UNIVERSE_FILTER)
        .replace("{stock_category}", STOCK_CATEGORY)
        .replace("{code_periods}", CODE_PERIODS)
        .replace("{st_flags}", ST_FLAGS);
    let rows: Vec<StockRisk> = conn
        .exec_iter(sql, params! { "date" => date })
        .context("failed to query stock risks")?
        .map(|row| {
            let (
                symbol_id,
                market,
                mut is_st,
                mut is_star_st,
                mut is_delisting,
                is_new,
                is_suspended,
            ): (String, i32, bool, bool, bool, bool, bool) = mysql::from_row_opt(row?)?;
            let market = from_juyuan(market)
                .with_context(|| format!("unknown Juyuan market code: {market}"))?;
            if let Some(&(st, star_st, delisting)) = star_states.get(&(symbol_id.as_str(), market))
            {
                is_st = st;
                is_star_st = star_st;
                is_delisting = delisting;
            }
            Ok(StockRisk {
                security: SecurityId::new(symbol_id, market, InstrumentType::Stock),
                date,
                is_st,
                is_star_st,
                is_delisting,
                is_new,
                is_suspended,
            })
        })
        .collect::<Result<_>>()
        .context("failed to decode stock risks")?;
    Ok(rows
        .into_iter()
        .filter(|r| r.is_st || r.is_star_st || r.is_delisting || r.is_new || r.is_suspended)
        .collect())
}

/// 只解析明确的简称变更/实施/撤销事件，不将风险提示公告当成状态变更。
// ponytail: 专表只给文本，按已核实的简称变更格式解析；新格式报错，有结构化状态源后再替换。
fn star_notice_state(notice_type: i32, content: &str) -> Result<Option<(bool, bool, bool)>> {
    if !matches!(notice_type, 101011 | 101319 | 101320 | 101327 | 101328) {
        return Ok(None);
    }
    let normalized = content.replace(['“', '”'], "\"");
    let statement = normalized
        .split([';', '；', ',', '，'])
        .next()
        .unwrap()
        .trim();
    ensure!(
        statement.starts_with("证券简称由\"") || statement.starts_with("证券简称变更为\""),
        "unrecognized STAR name-change notice"
    );
    let (_, new_name) = statement
        .split_once("变更为\"")
        .context("missing destination name in STAR notice")?;
    let (new_name, _) = new_name
        .split_once('"')
        .context("unterminated destination name in STAR notice")?;
    ensure!(
        !new_name.trim().is_empty(),
        "empty destination name in STAR notice"
    );
    Ok(Some((
        new_name.starts_with("ST"),
        new_name.starts_with("*ST"),
        new_name.starts_with("退市"),
    )))
}

fn query_star_st_history(conn: &mut impl Queryable, end: NaiveDate) -> Result<Vec<StEvent>> {
    // NoticeEndDate 是该提示事项的日期，不是 ST 状态结束日；状态持续到后续变更。
    // 同一变更常同时有简称变更和风险实施两条，排序后再去重。
    let sql = r#"SELECT sm.SecuCode, DATE(n.NoticeStartDate), DATE(n.InfoPublDate),
                        n.NoticeType, n.Content, n.ID
                 FROM lc_stibspecialnotice n
                 JOIN secumain sm ON sm.InnerCode = n.InnerCode
                 WHERE {stock_category} AND sm.SecuMarket = 83 AND sm.ListedSector = 7
                   AND n.NoticeType IN (101011, 101319, 101320, 101327, 101328)
                   AND (n.NoticeStartDate IS NULL OR n.NoticeStartDate < DATE_ADD(:end, INTERVAL 1 DAY))
                   AND (n.InfoPublDate IS NULL OR n.InfoPublDate < DATE_ADD(:end, INTERVAL 1 DAY))
                 ORDER BY sm.SecuCode, DATE(n.NoticeStartDate), n.InfoPublDate, n.ID"#.replace("{stock_category}", STOCK_CATEGORY);
    let mut events = Vec::new();
    for row in conn
        .exec_iter(sql, params! { "end" => end })
        .context("failed to query STAR ST history")?
    {
        let (symbol_id, date, published, kind, content, id): (
            String,
            Option<NaiveDate>,
            Option<NaiveDate>,
            i32,
            String,
            i64,
        ) = mysql::from_row_opt(row?)?;
        let date =
            date.with_context(|| format!("missing STAR effective date: {symbol_id}, notice {id}"))?;
        let published_date = published
            .with_context(|| format!("missing STAR publication date: {symbol_id}, notice {id}"))?;
        ensure!(
            date > NaiveDate::from_ymd_opt(1900, 1, 1).unwrap()
                && published_date > NaiveDate::from_ymd_opt(1900, 1, 1).unwrap(),
            "invalid STAR event dates: {symbol_id}, notice {id}"
        );
        if let Some((is_st, is_star_st, is_delisting)) = star_notice_state(kind, &content)
            .with_context(|| format!("failed to parse STAR risk event: {symbol_id}, notice {id}"))?
        {
            events.push(StEvent {
                security: SecurityId::new(symbol_id, Market::Shanghai, InstrumentType::Stock),
                effective_date: date,
                published_date,
                is_st,
                is_star_st,
                is_delisting,
            });
        }
    }
    events.dedup();
    Ok(events)
}

/// 批量读取截至 end 的沪深 A 股 ST / *ST 状态事件，包括撤销与其他状态事件。
/// 不按当前上市状态过滤；保留全部早期事件以还原回测起点状态。
/// 每只证券按实施日、公告时间、ID 排序；同日最后一条为准。
/// 使用时仅选择实施日和公告日均不晚于信号日的最近事件。
/// 普通股票使用 lc_specialtrade；科创板补充 lc_stibspecialnotice 历史简称变更。
pub fn query_stock_st_history(conn: &mut impl Queryable, end: NaiveDate) -> Result<Vec<StEvent>> {
    let sql = format!(
        r#"SELECT COALESCE(c.SecuCode, sm.SecuCode), sm.SecuMarket, DATE(st.SpecialTradeTime),
                  DATE(st.InfoPublDate), {ST_FLAGS}
           FROM lc_specialtrade st
           JOIN secumain sm ON sm.InnerCode = st.InnerCode
           {CODE_PERIODS}
           WHERE (c.BeginDate IS NULL OR c.BeginDate <= :end)
             AND (c.StopDate IS NULL OR st.SpecialTradeTime < c.StopDate)
             AND {STOCK_CATEGORY} AND sm.SecuMarket IN (83, 90)
             AND st.SpecialTradeTime < DATE_ADD(:end, INTERVAL 1 DAY)
             AND st.InfoPublDate < DATE_ADD(:end, INTERVAL 1 DAY)
           ORDER BY sm.SecuCode, sm.SecuMarket, DATE(st.SpecialTradeTime), st.InfoPublDate, st.ID"#
    );
    let mut history: Vec<StEvent> = conn
        .exec_iter(sql, params! { "end" => end })
        .context("failed to query stock ST history")?
        .map(|row| {
            let (symbol_id, market, date, published_date, is_st, is_star_st, is_delisting): (
                String,
                i32,
                NaiveDate,
                NaiveDate,
                bool,
                bool,
                bool,
            ) = mysql::from_row_opt(row?)?;
            let market = from_juyuan(market)
                .with_context(|| format!("unknown Juyuan market code: {market}"))?;
            Ok(StEvent {
                security: SecurityId::new(symbol_id, market, InstrumentType::Stock),
                effective_date: date,
                published_date,
                is_st,
                is_star_st,
                is_delisting,
            })
        })
        .collect::<Result<_>>()
        .context("failed to decode stock ST history")?;
    history.extend(query_star_st_history(conn, end)?);
    // 稳定排序保留同日公告时间、ID 顺序，供下游逆序查找最近已知事件。
    history.sort_by(|a, b| {
        (
            &a.security.code,
            to_juyuan(a.security.market),
            a.effective_date,
            a.published_date,
        )
            .cmp(&(
                &b.security.code,
                to_juyuan(b.security.market),
                b.effective_date,
                b.published_date,
            ))
    });
    Ok(history)
}

#[cfg(test)]
mod tests {
    use super::*;
    use mysql::{Conn, Opts};
    use std::collections::HashSet;

    #[test]
    fn star_notice_uses_destination_name_and_only_state_changes() -> Result<()> {
        for (kind, content, expected) in [
            (
                101319,
                "证券简称变更为\"*ST紫晶\";扩位简称为*ST紫晶信息存储",
                Some((false, true, false)),
            ),
            (
                101327,
                "证券简称由\"思科瑞\"变更为\"ST思科瑞\"",
                Some((true, false, false)),
            ),
            (
                101319,
                "证券简称由\"ST观典\"变更为\"*ST观典\"",
                Some((false, true, false)),
            ),
            (
                101320,
                "证券简称由\"*ST测试\"变更为\"ST测试\"",
                Some((true, false, false)),
            ),
            (
                101320,
                "证券简称由\"*ST富吉\"变更为\"富吉瑞\",扩位简称由\"*ST富吉瑞光电\"变更为\"富吉瑞光电\"",
                Some((false, false, false)),
            ),
            (
                101328,
                "证券简称由“ST逸飞”变更为“逸飞激光”",
                Some((false, false, false)),
            ),
            (
                101011,
                "证券简称由\"康众医疗\"变更为\"康众科技\"",
                Some((false, false, false)),
            ),
            (101321, "刊登公司股票可能被实施退市风险警示的公告", None),
            (
                101310,
                "刊登公司股票实施其他风险警示暨停牌的公告,停牌一天",
                None,
            ),
            (
                101011,
                "证券简称由\"*ST紫晶\"变更为\"退市紫晶\"",
                Some((false, false, true)),
            ),
        ] {
            assert_eq!(star_notice_state(kind, content)?, expected, "{content}");
        }
        for content in [
            "",
            "刊登风险警示公告",
            "证券简称变更为\"\"",
            "证券简称变更为\"ST测试",
        ] {
            assert!(
                star_notice_state(101327, content).is_err(),
                "must reject malformed notice: {content}"
            );
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires config.local.toml; reads STAR risk history without database writes"]
    fn star_st_history_filters_known_risk_stocks() -> Result<()> {
        let db = crate::sources::config::DatabaseConfig::load("config.local.toml")?;
        let mut conn = Conn::new(db.gildata_opts())?;
        let day = NaiveDate::from_ymd_opt(2026, 9, 22).unwrap();
        let history = query_stock_st_history(&mut conn, day)?;
        let risks = query_stock_risks(&mut conn, day)?;
        for symbol in [
            "688022", "688033", "688053", "688066", "688076", "688089", "688121", "688184",
            "688189", "688201", "688270", "688496", "688622",
        ] {
            let event = history.iter().rev().find(|e| {
                e.security.code == symbol && e.effective_date <= day && e.published_date <= day
            });
            assert!(
                event.is_some_and(|e| e.is_st || e.is_star_st),
                "missing STAR ST: {symbol}"
            );
            let risk = risks.iter().find(|r| r.security.code == symbol).unwrap();
            let event = event.unwrap();
            assert_eq!(
                (risk.is_st, risk.is_star_st),
                (event.is_st, event.is_star_st)
            );
        }
        assert_eq!(
            history.len(),
            history
                .iter()
                .map(|e| (
                    &e.security.code,
                    e.security.market,
                    e.effective_date,
                    e.published_date,
                    e.is_st,
                    e.is_star_st
                ))
                .collect::<HashSet<_>>()
                .len()
        );
        for (symbol, date, expected) in [
            ("688053", "2025-09-22", (false, false)),
            ("688053", "2025-09-23", (true, false)),
            ("688066", "2026-04-30", (false, false)), // 仅公告，尚未生效。
            ("688066", "2026-05-06", (false, true)),
            ("688272", "2023-04-27", (false, true)),
            ("688272", "2024-06-07", (false, true)), // 摘帽公告日仍为 *ST。
            ("688272", "2024-06-11", (false, false)),
            ("688287", "2024-11-04", (true, false)),
            ("688287", "2025-04-30", (false, true)),
            ("688646", "2026-08-12", (true, false)),
            ("688646", "2026-08-13", (false, false)),
        ] {
            let date: NaiveDate = date.parse()?;
            let expected_state = history
                .iter()
                .rev()
                .find(|e| {
                    e.security.code == symbol
                        && e.effective_date <= date
                        && e.published_date <= date
                })
                .map(|e| (e.is_st, e.is_star_st))
                .unwrap_or((false, false));
            assert_eq!(expected_state, expected, "{symbol} on {date}");
            let point = query_stock_risks(&mut conn, date)?;
            let point_state = point
                .iter()
                .find(|r| r.security.code == symbol)
                .map(|r| (r.is_st, r.is_star_st))
                .unwrap_or((false, false));
            assert_eq!(point_state, expected, "point query {symbol} on {date}");
        }
        // 直接验证回测消费者：漏筛的四只股票被屏蔽，普通科创板股票仍可参与。
        use polars::prelude::*;
        let panel = df!("date" => [day; 5],
            "symbol_id" => ["688033", "688053", "688066", "688121", "688001"],
            "market" => ["XSHG"; 5], "open" => [10.0; 5], "volume" => [100.0; 5],
            "adjusted_open" => [10.0; 5])?;
        let masked = crate::data::panel::apply_st_mask(panel, &history)?;
        assert_eq!(
            masked.column("open")?.f64()?.iter().collect::<Vec<_>>(),
            [None, None, None, None, Some(10.0)]
        );
        assert_eq!(masked.column("adjusted_open")?.null_count(), 0);
        Ok(())
    }

    #[test]
    #[ignore = "requires GILDATA_URL or config.local.toml; read-only"]
    fn historical_risk_regression() -> Result<()> {
        let opts = match std::env::var("GILDATA_URL") {
            Ok(url) => Opts::from_url(&url)?,
            Err(_) => crate::sources::config::DatabaseConfig::load("config.local.toml")?
                .gildata_opts()
                .into(),
        };
        let mut conn = Conn::new(opts)?;
        let history =
            query_stock_st_history(&mut conn, NaiveDate::from_ymd_opt(2024, 6, 1).unwrap())?;
        for (day, expected) in [
            ((2014, 5, 4), false),
            ((2014, 5, 5), true),
            ((2019, 12, 31), true),
        ] {
            let day = NaiveDate::from_ymd_opt(day.0, day.1, day.2).unwrap();
            let event = history
                .iter()
                .rev()
                .find(|e| {
                    e.security.code == "600145"
                        && e.security.market == Market::Shanghai
                        && e.effective_date <= day
                        && e.published_date <= day
                })
                .unwrap();
            assert_eq!(event.is_st || event.is_star_st, expected);
        }
        for (code, start) in [
            ("600145", "2022-03-30"),
            ("002260", "2022-05-05"),
            ("688086", "2023-06-08"),
        ] {
            let start: NaiveDate = start.parse()?;
            let event = history
                .iter()
                .find(|e| e.security.code == code && e.effective_date == start && e.is_delisting)
                .unwrap();
            let point = query_stock_risks(&mut conn, start)?;
            assert!(
                point
                    .iter()
                    .any(|r| r.security.code == code && r.is_delisting),
                "{code} on {start}"
            );
            assert!(event.published_date <= start);
            assert!(!event.is_st && !event.is_star_st);
        }
        let before_delisting = NaiveDate::from_ymd_opt(2022, 6, 1).unwrap();
        let rows = query_stock_risks(&mut conn, before_delisting)?;
        for row in &rows {
            let state = history
                .iter()
                .rev()
                .find(|e| {
                    e.security.code == row.security.code
                        && e.security.market == row.security.market
                        && e.effective_date <= before_delisting
                        && e.published_date <= before_delisting
                })
                .map(|e| (e.is_st, e.is_star_st))
                .unwrap_or((false, false));
            assert_eq!((row.is_st, row.is_star_st), state, "{}", row.security.code);
        }
        let star_source = rows
            .iter()
            .find(|r| r.security.code == "000005" && r.security.market == Market::Shenzhen)
            .unwrap();
        assert!(star_source.is_st);
        assert!(!star_source.is_star_st && !star_source.is_new && !star_source.is_suspended);
        let star_st = rows
            .iter()
            .find(|r| r.security.code == "000038" && r.security.market == Market::Shenzhen)
            .unwrap();
        assert!(star_st.is_star_st && !star_st.is_st);
        assert_eq!(
            rows.len(),
            rows.iter()
                .map(|r| (&r.security.code, r.security.market))
                .collect::<HashSet<_>>()
                .len()
        );
        assert!(rows.iter().all(|r| r.date == before_delisting
            && (r.is_st || r.is_star_st || r.is_delisting || r.is_new || r.is_suspended)));

        // 上市历史在科创板专表中，且已失效的历史事件也必须参与查询。
        let star_market = rows
            .iter()
            .find(|r| r.security.code == "688287" && r.security.market == Market::Shanghai)
            .unwrap();
        assert!(star_market.is_new);

        for (date, expected_new) in [
            ((2022, 5, 24), false), // 上市之前
            ((2022, 7, 23), true),  // 上市经过 59 天
            ((2022, 7, 24), false), // 上市经过 60 天
        ] {
            let date = NaiveDate::from_ymd_opt(date.0, date.1, date.2).unwrap();
            let rows = query_stock_risks(&mut conn, date)?;
            assert_eq!(
                rows.iter().any(|r| r.security.code == "688287"
                    && r.security.market == Market::Shanghai
                    && r.is_new),
                expected_new,
                "new-stock boundary on {date}"
            );
        }

        let suspended_date = NaiveDate::from_ymd_opt(2024, 3, 6).unwrap();
        let rows = query_stock_risks(&mut conn, suspended_date)?;
        let star_source = rows
            .iter()
            .find(|r| r.security.code == "000005" && r.security.market == Market::Shenzhen)
            .unwrap();
        assert!(star_source.is_st && star_source.is_suspended);

        let delisting_date = NaiveDate::from_ymd_opt(2024, 4, 26).unwrap();
        assert!(
            !query_stock_risks(&mut conn, delisting_date)?
                .iter()
                .any(|r| r.security.code == "000005" && r.security.market == Market::Shenzhen)
        );
        Ok(())
    }
}
