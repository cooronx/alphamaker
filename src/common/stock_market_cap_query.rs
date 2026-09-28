use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use mysql::{params, prelude::Queryable};

use super::types::{Market, StockMarketCap};

const SQL: &str = r#"
SELECT sm.SecuCode AS symbol_id, sm.SecuMarket AS market,
       DATE(m.TradingDay) AS date, m.TotalMV AS total_market_cap
FROM lc_dindicesforvaluation m
STRAIGHT_JOIN secumain sm ON m.InnerCode = sm.InnerCode
WHERE m.InnerCode IN ({inner_codes})
  AND sm.SecuCategory = 1 AND sm.SecuMarket IN (83, 90, 18)
  AND sm.ListedSector IN (1, 6, 8)
  AND sm.ListedDate < DATE_ADD(m.TradingDay, INTERVAL 1 DAY)
  AND m.TradingDay >= :start AND m.TradingDay < DATE_ADD(:end, INTERVAL 1 DAY)
  AND m.TotalMV IS NOT NULL
UNION ALL
SELECT sm.SecuCode, sm.SecuMarket, DATE(m.TradingDay), m.TotalMV
FROM lc_stibperformance m
STRAIGHT_JOIN secumain sm ON m.InnerCode = sm.InnerCode
WHERE m.InnerCode IN ({inner_codes})
  AND sm.SecuCategory = 1 AND sm.SecuMarket IN (83, 90, 18)
  AND sm.ListedSector = 7
  AND sm.ListedDate < DATE_ADD(m.TradingDay, INTERVAL 1 DAY)
  AND m.TradingDay >= :start AND m.TradingDay < DATE_ADD(:end, INTERVAL 1 DAY)
  AND m.TotalMV IS NOT NULL
ORDER BY date, symbol_id, market
"#;

/// 返回 A 股在 [start, end] 内的每日总市值，按日期、代码、市场排序。
/// 普通股票（含北交所）取 lc_dindicesforvaluation，科创板取 lc_stibperformance。
/// 只返回源表中存在且 TotalMV 非空的记录，不补值；不按当前上市状态筛选。
/// 源表可能包含非交易日；计算因子时应与交易日或日线数据对齐。
/// symbol_id 不含市场后缀；start > end 时返回错误。
pub fn query_stock_market_caps(
    conn: &mut impl Queryable,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<StockMarketCap>> {
    ensure!(start <= end, "start date must not be after end date");
    // MySQL 5.6 直接关联时只用 InnerCode 索引前缀，扫描每只股票的全部历史。
    // 先取得整数编码，让市值表按 (InnerCode, TradingDay) 做范围扫描。
    let inner_codes: Vec<i32> = conn
        .query(
            "SELECT InnerCode FROM secumain
         WHERE SecuCategory = 1 AND SecuMarket IN (83, 90, 18)
           AND ListedSector IN (1, 6, 7, 8)",
        )
        .context("failed to query stock inner codes")?;
    if inner_codes.is_empty() {
        return Ok(Vec::new());
    }
    let inner_codes = inner_codes
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let sql = SQL.replace("{inner_codes}", &inner_codes);
    conn.exec_iter(sql, params! { "start" => start, "end" => end })
        .context("failed to query stock market caps")?
        .map(|row| {
            let (symbol_id, market, date, total_market_cap) = mysql::from_row_opt(row?)?;
            Ok(StockMarketCap {
                symbol_id,
                market: Market::from_juyuan(market)
                    .with_context(|| format!("unknown Juyuan market code: {market}"))?,
                date,
                total_market_cap,
            })
        })
        .collect::<Result<_>>()
        .context("failed to decode stock market caps")
}

#[cfg(test)]
mod tests {
    use super::*;
    use mysql::{Conn, Opts};
    use std::collections::HashSet;

    #[test]
    #[ignore = "requires GILDATA_URL; reads historical data without writing to the database"]
    fn historical_market_cap_regression() -> Result<()> {
        let mut conn = Conn::new(Opts::from_url(&std::env::var("GILDATA_URL")?)?)?;
        let start = NaiveDate::from_ymd_opt(2024, 9, 30).unwrap();
        let end = NaiveDate::from_ymd_opt(2024, 10, 8).unwrap();
        let rows = query_stock_market_caps(&mut conn, start, end)?;
        for (symbol, market, expected) in [
            ("000001", Market::Shenzhen, 236_946_261_197.58),
            ("688001", Market::Shanghai, 13_471_694_905.68),
        ] {
            let row = rows
                .iter()
                .find(|r| r.symbol_id == symbol && r.market == market && r.date == start)
                .unwrap();
            assert!((row.total_market_cap - expected).abs() < 0.01);
        }
        assert!(rows.iter().any(|r| r.market == Market::Beijing));
        assert!(rows.iter().any(|r| r.date == end));
        assert!(rows.iter().all(|r| r.date >= start && r.date <= end));
        assert_eq!(
            rows.len(),
            rows.iter()
                .map(|r| (r.date, &r.symbol_id, r.market))
                .collect::<HashSet<_>>()
                .len()
        );
        assert!(
            rows.iter()
                .map(|r| (r.date, &r.symbol_id, r.market.to_juyuan()))
                .is_sorted()
        );
        let date = NaiveDate::from_ymd_opt(2024, 4, 25).unwrap();
        let historical = query_stock_market_caps(&mut conn, date, date)?;
        let delisted = historical
            .iter()
            .find(|r| r.symbol_id == "000005" && r.market == Market::Shenzhen)
            .unwrap();
        assert!((delisted.total_market_cap - 878_585_578.86).abs() < 0.01);
        assert_eq!(
            query_stock_market_caps(&mut conn, end, start)
                .unwrap_err()
                .to_string(),
            "start date must not be after end date"
        );
        Ok(())
    }
}
