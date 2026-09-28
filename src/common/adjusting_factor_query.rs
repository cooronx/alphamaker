use anyhow::{Context, Result};
use chrono::NaiveDate;
use mysql::{params, prelude::Queryable};

use super::types::{AdjustingFactor, Market};

const SQL: &str = r#"
SELECT sm.SecuCode AS symbol_id, sm.SecuMarket AS market,
       DATE(a.ExDiviDate) AS event_date, a.AdjustingFactor AS factor
FROM qt_stockadjustfactor a
JOIN secumain sm ON sm.InnerCode = a.InnerCode
WHERE sm.SecuCategory = 1 AND sm.SecuMarket IN (83, 90)
  AND (sm.ListedSector IS NULL OR sm.ListedSector <> 7)
  AND a.ExDiviDate < DATE_ADD(:end, INTERVAL 1 DAY)
UNION ALL
SELECT sm.SecuCode, sm.SecuMarket, DATE(a.ExDiviDate), a.RatioAdjustingFactor
FROM lc_stibadjustingfactor a
JOIN secumain sm ON sm.InnerCode = a.InnerCode
WHERE sm.SecuCategory = 1 AND sm.SecuMarket = 83 AND sm.ListedSector = 7
  AND a.ExDiviDate < DATE_ADD(:end, INTERVAL 1 DAY)
ORDER BY event_date, symbol_id, market
"#;

/// 读取截至 end（含当天）的沪深 A 股历史复权因子，按日期、代码、市场排序。
/// symbol_id 不含后缀；不筛当前上市状态，保留退市股票的历史记录。
/// 返回除权除息事件，不展开为日频；与日线匹配时取不晚于行情日期的最近记录。
/// 保留全部早期事件，避免遗漏回测起始日已生效的因子；没有记录的股票不返回。
/// 普通股票使用 QT_StockAdjustFactor.AdjustingFactor；科创板使用
/// LC_STIBAdjustingFactor.RatioAdjustingFactor（比例复权因子），不使用其精确复权因子。
/// 查询范围不含北交所。
pub fn query_adjusting_factors(
    conn: &mut impl Queryable,
    end: NaiveDate,
) -> Result<Vec<AdjustingFactor>> {
    conn.exec_iter(SQL, params! { "end" => end })
        .context("failed to query adjusting factors")?
        .map(|row| {
            let (symbol_id, market, date, factor) = mysql::from_row_opt(row?)?;
            Ok(AdjustingFactor {
                symbol_id,
                market: Market::from_juyuan(market)
                    .with_context(|| format!("unknown Juyuan market code: {market}"))?,
                date,
                factor,
            })
        })
        .collect::<Result<_>>()
        .context("failed to decode adjusting factors")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::config::DatabaseConfig;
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
                .find(|r| r.symbol_id == "000001" && r.market == Market::Shenzhen)
                .unwrap();
            assert_eq!(
                latest.date,
                NaiveDate::from_ymd_opt(expected_date.0, expected_date.1, expected_date.2).unwrap()
            );
            assert!((latest.factor - expected_factor).abs() < 1e-6);
            assert!(rows.iter().all(|r| r.date <= end));
            assert!(rows.iter().all(|r| r.factor.is_finite() && r.factor > 0.0));
            assert!(rows.iter().all(|r| r.market != Market::Beijing));
            assert!(
                rows.iter()
                    .any(|r| r.symbol_id == "688001" && r.market == Market::Shanghai)
            );
            let star_event = rows.iter().find(|r| {
                r.symbol_id == "688001" && r.market == Market::Shanghai && r.date == star_event_date
            });
            assert_eq!(star_event.is_some(), end >= star_event_date);
            if let Some(event) = star_event {
                assert!((event.factor - 1.031803).abs() < 1e-6);
            }
            assert!(
                rows.iter()
                    .any(|r| r.symbol_id == "601899" && r.market == Market::Shanghai)
            );
            assert!(
                rows.iter()
                    .any(|r| r.symbol_id == "000005" && r.market == Market::Shenzhen)
            );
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
        }
        Ok(())
    }
}
