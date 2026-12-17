use anyhow::{Context, Result, ensure};
use chrono::{Months, NaiveDate};
use mysql::{params, prelude::Queryable};

use crate::domain::{InstrumentType, MarketCap, SecurityId};

use super::{
    market::from_juyuan,
    universe::{CODE_PERIODS, STOCK_CATEGORY},
};

const SQL: &str = r#"
SELECT COALESCE(c.SecuCode, sm.SecuCode) AS symbol_id, sm.SecuMarket AS market,
       DATE(m.TradingDay) AS date, m.TotalMV AS total_market_cap
FROM lc_dindicesforvaluation m
STRAIGHT_JOIN secumain sm ON m.InnerCode = sm.InnerCode
{code_periods}
  AND c.BeginDate <= m.TradingDay AND (c.StopDate IS NULL OR c.StopDate > m.TradingDay)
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
  AND {stock_category} AND sm.SecuMarket = 83 AND sm.ListedSector = 7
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
) -> Result<Vec<MarketCap>> {
    ensure!(start <= end, "start date must not be after end date");
    // MySQL 5.6 直接关联时只用 InnerCode 索引前缀，扫描每只股票的全部历史。
    // 先取得整数编码，让市值表按 (InnerCode, TradingDay) 做范围扫描。
    let inner_codes: Vec<i32> = conn
        .query(format!(
            "SELECT InnerCode FROM secumain sm
         WHERE {STOCK_CATEGORY} AND SecuMarket IN (83, 90, 18)
           AND ListedSector IN (1, 6, 7, 8)"
        ))
        .context("failed to query stock inner codes")?;
    if inner_codes.is_empty() {
        return Ok(Vec::new());
    }
    let inner_codes = inner_codes
        .iter()
        .map(i32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let sql = SQL
        .replace("{inner_codes}", &inner_codes)
        .replace("{stock_category}", STOCK_CATEGORY)
        .replace("{code_periods}", CODE_PERIODS);
    let mut market_caps = Vec::new();
    for (chunk_start, chunk_end) in yearly_chunks(start, end) {
        let rows = conn
            .exec_iter(&sql, params! { "start" => chunk_start, "end" => chunk_end })
            .with_context(|| {
                format!("failed to query stock market caps for {chunk_start}..{chunk_end}")
            })?
            .map(|row| {
                let (symbol_id, market, date, total): (String, i32, NaiveDate, f64) =
                    mysql::from_row_opt(row?)?;
                let market = from_juyuan(market)
                    .with_context(|| format!("unknown Juyuan market code: {market}"))?;
                Ok(MarketCap {
                    security: SecurityId::new(symbol_id, market, InstrumentType::Stock),
                    date,
                    total,
                })
            })
            .collect::<Result<Vec<_>>>()
            .with_context(|| {
                format!("failed to decode stock market caps for {chunk_start}..{chunk_end}")
            })?;
        market_caps.extend(rows);
    }
    Ok(market_caps)
}

/// 把长区间切成不超过 12 个月的分块，避免单条市值查询超过 MySQL 读超时。
fn yearly_chunks(start: NaiveDate, end: NaiveDate) -> Vec<(NaiveDate, NaiveDate)> {
    let mut chunks = Vec::new();
    let mut chunk_start = start;
    while chunk_start <= end {
        let chunk_end = chunk_start
            .checked_add_months(Months::new(12))
            .and_then(|next| next.pred_opt())
            .unwrap_or(end)
            .min(end);
        chunks.push((chunk_start, chunk_end));
        if chunk_end == end {
            break;
        }
        chunk_start = chunk_end
            .succ_opt()
            .expect("chunk end before overall end has a successor");
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Market;
    use crate::sources::gildata::market::to_juyuan;
    use mysql::{Conn, Opts};
    use std::collections::HashSet;

    #[test]
    fn yearly_chunks_cover_range_without_overlap() {
        let start = NaiveDate::from_ymd_opt(2022, 1, 1).unwrap();
        let end = NaiveDate::from_ymd_opt(2026, 9, 26).unwrap();
        let chunks = yearly_chunks(start, end);
        assert_eq!(chunks.len(), 5);
        assert_eq!(
            chunks[0],
            (start, NaiveDate::from_ymd_opt(2022, 12, 31).unwrap())
        );
        assert_eq!(
            chunks[4],
            (NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(), end)
        );
        for pair in chunks.windows(2) {
            assert_eq!(
                pair[0].1.succ_opt().unwrap(),
                pair[1].0,
                "chunks must be contiguous"
            );
        }
        assert_eq!(yearly_chunks(start, start), [(start, start)]);
    }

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
                .find(|r| {
                    r.security.code == symbol && r.security.market == market && r.date == start
                })
                .unwrap();
            assert!((row.total - expected).abs() < 0.01);
        }
        assert!(rows.iter().any(|r| r.security.code == "689009"));
        assert!(rows.iter().any(|r| r.security.code == "300114"));
        assert!(rows.iter().any(|r| r.security.market == Market::Beijing));
        assert!(rows.iter().any(|r| r.date == end));
        assert!(rows.iter().all(|r| r.date >= start && r.date <= end));
        assert_eq!(
            rows.len(),
            rows.iter()
                .map(|r| (r.date, &r.security.code, r.security.market))
                .collect::<HashSet<_>>()
                .len()
        );
        assert!(
            rows.iter()
                .map(|r| (r.date, &r.security.code, to_juyuan(r.security.market)))
                .is_sorted()
        );
        let date = NaiveDate::from_ymd_opt(2024, 4, 25).unwrap();
        let historical = query_stock_market_caps(&mut conn, date, date)?;
        let delisted = historical
            .iter()
            .find(|r| r.security.code == "000005" && r.security.market == Market::Shenzhen)
            .unwrap();
        assert!((delisted.total - 878_585_578.86).abs() < 0.01);
        assert_eq!(
            query_stock_market_caps(&mut conn, end, start)
                .unwrap_err()
                .to_string(),
            "start date must not be after end date"
        );
        Ok(())
    }
}
