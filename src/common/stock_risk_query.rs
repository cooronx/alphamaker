use chrono::NaiveDate;
use mysql::{params, prelude::Queryable};

use super::{
    stock_universe::STOCK_UNIVERSE_FILTER,
    types::{Market, StockRisk},
};

const STOCK_RISKS_SQL: &str = r#"
SELECT sm.SecuCode AS symbol_id, sm.SecuMarket,
       COALESCE(st.SpecialTradeType IN (1, 7, 12), 0) AS is_st,
       COALESCE(st.SpecialTradeType IN (5, 8, 14), 0) AS is_star_st,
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
    ORDER BY DATE(n.SpecialTradeTime) DESC, n.InfoPublDate DESC, n.ID DESC LIMIT 1
)
WHERE {stock_universe}
HAVING is_st OR is_star_st OR is_new OR is_suspended
ORDER BY sm.SecuCode, sm.SecuMarket
"#;

pub fn query_stock_risks(
    conn: &mut impl Queryable,
    date: NaiveDate,
) -> mysql::Result<Vec<StockRisk>> {
    let sql = STOCK_RISKS_SQL.replace("{stock_universe}", STOCK_UNIVERSE_FILTER);
    conn.exec_iter(sql, params! { "date" => date })?
        .map(|row| {
            let (symbol_id, market, is_st, is_star_st, is_new, is_suspended) =
                mysql::from_row_opt(row?)?;
            Ok(StockRisk {
                symbol_id,
                market: Market::from_juyuan(market)
                    .ok_or(mysql::Error::FromValueError(market.into()))?,
                date,
                is_st,
                is_star_st,
                is_new,
                is_suspended,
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
    fn historical_risk_regression() -> Result<(), Box<dyn std::error::Error>> {
        let mut conn = Conn::new(Opts::from_url(&std::env::var("GILDATA_URL")?)?)?;
        let before_delisting = NaiveDate::from_ymd_opt(2022, 6, 1).unwrap();
        let rows = query_stock_risks(&mut conn, before_delisting)?;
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
