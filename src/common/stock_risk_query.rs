use anyhow::{Context, Result};
use chrono::NaiveDate;
use mysql::{params, prelude::Queryable};

use super::{
    stock_universe::STOCK_UNIVERSE_FILTER,
    types::{Market, StockRisk, StockStEvent},
};

// 叠加/部分撤销风险及撤销 PT 后，需结合该事件的历史简称判断剩余状态。
const ST_FLAGS: &str = r#"
       COALESCE(st.SpecialTradeType IN (1, 7) OR
           (st.SpecialTradeType IN (4, 12, 13, 15) AND
            st.SecurityAbbr REGEXP '^(S|G)?ST'), 0) AS is_st,
       COALESCE(st.SpecialTradeType IN (5, 8, 14) OR
           (st.SpecialTradeType IN (4, 12, 13, 15) AND
            st.SecurityAbbr REGEXP '^(S|G)?[*]ST'), 0) AS is_star_st
"#;

const STOCK_RISKS_SQL: &str = r#"
SELECT sm.SecuCode AS symbol_id, sm.SecuMarket,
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
LEFT JOIN lc_specialtrade st ON st.ID = (
    SELECT n.ID FROM lc_specialtrade n
    WHERE n.InnerCode = sm.InnerCode
      AND n.SpecialTradeTime < DATE_ADD(:date, INTERVAL 1 DAY)
      AND n.InfoPublDate < DATE_ADD(:date, INTERVAL 1 DAY)
    ORDER BY DATE(n.SpecialTradeTime) DESC, n.InfoPublDate DESC, n.ID DESC LIMIT 1
)
WHERE {stock_universe}
HAVING is_st OR is_star_st OR is_new OR is_suspended
ORDER BY sm.SecuCode, sm.SecuMarket
"#;

pub fn query_stock_risks(conn: &mut impl Queryable, date: NaiveDate) -> Result<Vec<StockRisk>> {
    let sql = STOCK_RISKS_SQL
        .replace("{stock_universe}", STOCK_UNIVERSE_FILTER)
        .replace("{st_flags}", ST_FLAGS);
    conn.exec_iter(sql, params! { "date" => date })
        .context("failed to query stock risks")?
        .map(|row| {
            let (symbol_id, market, is_st, is_star_st, is_new, is_suspended) =
                mysql::from_row_opt(row?)?;
            Ok(StockRisk {
                symbol_id,
                market: Market::from_juyuan(market)
                    .with_context(|| format!("unknown Juyuan market code: {market}"))?,
                date,
                is_st,
                is_star_st,
                is_new,
                is_suspended,
            })
        })
        .collect::<Result<_>>()
        .context("failed to decode stock risks")
}

/// 批量读取截至 end 的沪深 A 股 ST / *ST 状态事件，包括撤销与其他状态事件。
/// 不按当前上市状态过滤；保留全部早期事件以还原回测起点状态。
/// 每只证券按实施日、公告时间、ID 排序；同日最后一条为准。
/// 使用时仅选择实施日和公告日均不晚于信号日的最近事件。
pub fn query_stock_st_history(
    conn: &mut impl Queryable,
    end: NaiveDate,
) -> Result<Vec<StockStEvent>> {
    let sql = format!(
        r#"SELECT sm.SecuCode, sm.SecuMarket, DATE(st.SpecialTradeTime),
                  DATE(st.InfoPublDate), {ST_FLAGS}
           FROM lc_specialtrade st
           JOIN secumain sm ON sm.InnerCode = st.InnerCode
           WHERE sm.SecuCategory = 1 AND sm.SecuMarket IN (83, 90)
             AND st.SpecialTradeTime < DATE_ADD(:end, INTERVAL 1 DAY)
             AND st.InfoPublDate < DATE_ADD(:end, INTERVAL 1 DAY)
           ORDER BY sm.SecuCode, sm.SecuMarket, DATE(st.SpecialTradeTime), st.InfoPublDate, st.ID"#
    );
    conn.exec_iter(sql, params! { "end" => end })
        .context("failed to query stock ST history")?
        .map(|row| {
            let (symbol_id, market, date, published_date, is_st, is_star_st) =
                mysql::from_row_opt(row?)?;
            Ok(StockStEvent {
                symbol_id,
                market: Market::from_juyuan(market)
                    .with_context(|| format!("unknown Juyuan market code: {market}"))?,
                date,
                published_date,
                is_st,
                is_star_st,
            })
        })
        .collect::<Result<_>>()
        .context("failed to decode stock ST history")
}

#[cfg(test)]
mod tests {
    use super::*;
    use mysql::{Conn, Opts};
    use std::collections::HashSet;

    #[test]
    #[ignore = "requires GILDATA_URL or config.local.toml; read-only"]
    fn historical_risk_regression() -> Result<()> {
        let opts = match std::env::var("GILDATA_URL") {
            Ok(url) => Opts::from_url(&url)?,
            Err(_) => crate::common::config::DatabaseConfig::load("config.local.toml")?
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
                    e.symbol_id == "600145"
                        && e.market == Market::Shanghai
                        && e.date <= day
                        && e.published_date <= day
                })
                .unwrap();
            assert_eq!(event.is_st || event.is_star_st, expected);
        }
        let before_delisting = NaiveDate::from_ymd_opt(2022, 6, 1).unwrap();
        let rows = query_stock_risks(&mut conn, before_delisting)?;
        for row in &rows {
            let state = history
                .iter()
                .rev()
                .find(|e| {
                    e.symbol_id == row.symbol_id
                        && e.market == row.market
                        && e.date <= before_delisting
                        && e.published_date <= before_delisting
                })
                .map(|e| (e.is_st, e.is_star_st))
                .unwrap_or((false, false));
            assert_eq!((row.is_st, row.is_star_st), state, "{}", row.symbol_id);
        }
        let star_source = rows
            .iter()
            .find(|r| r.symbol_id == "000005" && r.market == Market::Shenzhen)
            .unwrap();
        assert!(star_source.is_st);
        assert!(!star_source.is_star_st && !star_source.is_new && !star_source.is_suspended);
        let star_st = rows
            .iter()
            .find(|r| r.symbol_id == "000038" && r.market == Market::Shenzhen)
            .unwrap();
        assert!(star_st.is_star_st && !star_st.is_st);
        assert_eq!(
            rows.len(),
            rows.iter()
                .map(|r| (&r.symbol_id, r.market))
                .collect::<HashSet<_>>()
                .len()
        );
        assert!(rows.iter().all(|r| r.date == before_delisting
            && (r.is_st || r.is_star_st || r.is_new || r.is_suspended)));

        // 上市历史在科创板专表中，且已失效的历史事件也必须参与查询。
        let star_market = rows
            .iter()
            .find(|r| r.symbol_id == "688287" && r.market == Market::Shanghai)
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
                rows.iter()
                    .any(|r| r.symbol_id == "688287" && r.market == Market::Shanghai && r.is_new),
                expected_new,
                "new-stock boundary on {date}"
            );
        }

        let suspended_date = NaiveDate::from_ymd_opt(2024, 3, 6).unwrap();
        let rows = query_stock_risks(&mut conn, suspended_date)?;
        let star_source = rows
            .iter()
            .find(|r| r.symbol_id == "000005" && r.market == Market::Shenzhen)
            .unwrap();
        assert!(star_source.is_st && star_source.is_suspended);

        let delisting_date = NaiveDate::from_ymd_opt(2024, 4, 26).unwrap();
        assert!(
            !query_stock_risks(&mut conn, delisting_date)?
                .iter()
                .any(|r| r.symbol_id == "000005" && r.market == Market::Shenzhen)
        );
        Ok(())
    }
}
