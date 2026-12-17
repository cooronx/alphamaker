use anyhow::{Context, Result};
use chrono::NaiveDate;
use mysql::{params, prelude::Queryable};

use crate::domain::{AdjustmentEvent, InstrumentType, SecurityId};

use super::{
    market::from_juyuan,
    universe::{CODE_PERIODS, STOCK_CATEGORY},
};

const SQL: &str = r#"
SELECT COALESCE(c.SecuCode, sm.SecuCode) AS symbol_id, sm.SecuMarket AS market,
       DATE(a.ExDiviDate) AS event_date, a.AdjustingFactor AS factor
FROM qt_stockadjustfactor a
JOIN secumain sm ON sm.InnerCode = a.InnerCode
{code_periods}
WHERE (c.BeginDate IS NULL OR c.BeginDate <= :end)
  AND (c.StopDate IS NULL OR a.ExDiviDate < c.StopDate)
  AND sm.SecuCategory = 1 AND sm.SecuMarket IN (83, 90)
  AND (sm.ListedSector IS NULL OR sm.ListedSector <> 7)
  AND a.ExDiviDate < DATE_ADD(:end, INTERVAL 1 DAY)
UNION ALL
SELECT sm.SecuCode, sm.SecuMarket, DATE(a.ExDiviDate), a.RatioAdjustingFactor
FROM lc_stibadjustingfactor a
JOIN secumain sm ON sm.InnerCode = a.InnerCode
WHERE {stock_category} AND sm.SecuMarket = 83 AND sm.ListedSector = 7
  AND a.ExDiviDate < DATE_ADD(:end, INTERVAL 1 DAY)
ORDER BY event_date, symbol_id, market
"#;

/// 读取截至 end（含当天）的沪深 A 股历史复权因子，按日期、代码、市场排序。
/// symbol_id 不含后缀；不筛当前上市状态，保留退市股票的历史记录。
/// 返回除权除息事件，不展开为日频；与日线匹配时取不晚于行情日期的最近记录。
/// 换码后沿用早期累计因子，旧代码只接收停用前的事件。
/// 保留全部早期事件，避免遗漏回测起始日已生效的因子；没有记录的股票不返回。
/// 普通股票使用 QT_StockAdjustFactor.AdjustingFactor；科创板使用
/// LC_STIBAdjustingFactor.RatioAdjustingFactor（比例复权因子），不使用其精确复权因子。
/// 查询范围不含北交所。
pub fn query_adjusting_factors(
    conn: &mut impl Queryable,
    end: NaiveDate,
) -> Result<Vec<AdjustmentEvent>> {
    let sql = SQL
        .replace("{stock_category}", STOCK_CATEGORY)
        .replace("{code_periods}", CODE_PERIODS);
    conn.exec_iter(sql, params! { "end" => end })
        .context("failed to query adjusting factors")?
        .map(|row| {
            let (symbol_id, market, date, factor): (String, i32, NaiveDate, f64) =
                mysql::from_row_opt(row?)?;
            let market = from_juyuan(market)
                .with_context(|| format!("unknown Juyuan market code: {market}"))?;
            Ok(AdjustmentEvent {
                security: SecurityId::new(symbol_id, market, InstrumentType::Stock),
                ex_date: date,
                cumulative_factor: factor,
            })
        })
        .collect::<Result<_>>()
        .context("failed to decode adjusting factors")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::config::DatabaseConfig;
    use crate::sources::gildata::market::to_juyuan;
    use mysql::{Conn, Opts};
    use std::collections::HashSet;

    #[test]
    #[ignore = "requires GILDATA_URL or config.local.toml; reads historical data without writing"]
    fn historical_adjusting_factor_regression() -> Result<()> {
        let opts = match std::env::var("GILDATA_URL") {
            Ok(url) => Opts::from_url(&url)?,
            Err(_) => DatabaseConfig::load("config.local.toml")?
                .gildata_opts()
                .into(),
        };
        let mut conn = Conn::new(opts)?;
        let star_event_date = NaiveDate::from_ymd_opt(2024, 6, 20).unwrap();
        for (month, day, expected_date, expected_factor) in [
            (6, 19, (2024, 6, 14), 143.556034),
            (6, 20, (2024, 6, 14), 143.556034),
            (10, 9, (2024, 6, 14), 143.556034),
            (10, 10, (2024, 10, 10), 146.695929),
        ] {
            let end = NaiveDate::from_ymd_opt(2024, month, day).unwrap();
            let rows = query_adjusting_factors(&mut conn, end)?;
            let latest = rows
                .iter()
                .rev()
                .find(|r| {
                    r.security.code == "000001"
                        && r.security.market == crate::domain::Market::Shenzhen
                })
                .unwrap();
            assert_eq!(
                latest.ex_date,
                NaiveDate::from_ymd_opt(expected_date.0, expected_date.1, expected_date.2).unwrap()
            );
            assert!((latest.cumulative_factor - expected_factor).abs() < 1e-6);
            assert!(rows.iter().all(|r| r.ex_date <= end));
            assert!(
                rows.iter()
                    .all(|r| r.cumulative_factor.is_finite() && r.cumulative_factor > 0.0)
            );
            assert!(
                rows.iter()
                    .all(|r| r.security.market != crate::domain::Market::Beijing)
            );
            assert!(rows.iter().any(|r| r.security.code == "688001"
                && r.security.market == crate::domain::Market::Shanghai));
            assert!(rows.iter().any(|r| r.security.code == "689009"));
            assert!(rows.iter().any(|r| r.security.code == "300114"));
            assert!(!rows.iter().any(|r| r.security.code == "302132"));
            let star_event = rows.iter().find(|r| {
                r.security.code == "688001"
                    && r.security.market == crate::domain::Market::Shanghai
                    && r.ex_date == star_event_date
            });
            assert_eq!(star_event.is_some(), end >= star_event_date);
            if let Some(event) = star_event {
                assert!((event.cumulative_factor - 1.031803).abs() < 1e-6);
            }
            assert!(rows.iter().any(|r| r.security.code == "601899"
                && r.security.market == crate::domain::Market::Shanghai));
            assert!(rows.iter().any(|r| r.security.code == "000005"
                && r.security.market == crate::domain::Market::Shenzhen));
            assert_eq!(
                rows.len(),
                rows.iter()
                    .map(|r| (r.ex_date, &r.security.code, r.security.market))
                    .collect::<HashSet<_>>()
                    .len()
            );
            assert!(
                rows.iter()
                    .map(|r| (r.ex_date, &r.security.code, to_juyuan(r.security.market)))
                    .is_sorted()
            );
        }
        Ok(())
    }
}
