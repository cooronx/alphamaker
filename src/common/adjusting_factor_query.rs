use chrono::NaiveDate;
use mysql::{params, prelude::Queryable};

use super::types::{AdjustingFactor, Market};

const SQL: &str = r#"
SELECT sm.SecuCode, sm.SecuMarket, DATE(a.ExDiviDate), a.AdjustingFactor
FROM qt_stockadjustfactor a
JOIN secumain sm ON sm.InnerCode = a.InnerCode
WHERE sm.SecuCategory = 1 AND sm.SecuMarket IN (83, 90)
  AND a.ExDiviDate < DATE_ADD(:end, INTERVAL 1 DAY)
ORDER BY a.ExDiviDate, sm.SecuCode, sm.SecuMarket
"#;

/// 读取截至 end（含当天）的沪深 A 股历史复权因子，按日期、代码、市场排序。
/// symbol_id 不含后缀；不筛当前上市状态，保留退市股票的历史记录。
/// 返回除权除息事件，不展开为日频；与日线匹配时取不晚于行情日期的最近记录。
/// 保留全部早期事件，避免遗漏回测起始日已生效的因子；没有记录的股票不返回。
/// 仅使用 QT_StockAdjustFactor，不覆盖北交所及使用独立表的科创板股票。
pub fn query_adjusting_factors(
    conn: &mut impl Queryable,
    end: NaiveDate,
) -> mysql::Result<Vec<AdjustingFactor>> {
    conn.exec_iter(SQL, params! { "end" => end })?
        .map(|row| {
            let (symbol_id, market, date, factor) = mysql::from_row_opt(row?)?;
            Ok(AdjustingFactor {
                symbol_id,
                market: Market::from_juyuan(market)
                    .ok_or(mysql::Error::FromValueError(market.into()))?,
                date,
                factor,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use mysql::{Conn, Opts};
    use std::collections::HashSet;

    #[test]
    #[ignore = "requires GILDATA_URL; reads historical data without writing to the database"]
    fn historical_adjusting_factor_regression() -> Result<(), Box<dyn std::error::Error>> {
        let mut conn = Conn::new(Opts::from_url(&std::env::var("GILDATA_URL")?)?)?;
        for (day, expected_date, expected_factor) in [
            (9, (2024, 6, 14), 143.556034),
            (10, (2024, 10, 10), 146.695929),
        ] {
            let end = NaiveDate::from_ymd_opt(2024, 10, day).unwrap();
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
