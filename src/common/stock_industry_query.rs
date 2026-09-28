use anyhow::{Context, Result};
use chrono::NaiveDate;
use mysql::{params, prelude::Queryable};

use super::{
    stock_universe::STOCK_UNIVERSE_FILTER,
    types::{Market, StockIndustry},
};

const SQL: &str = r#"
SELECT sm.SecuCode, sm.SecuMarket,
       COALESCE(i.FirstIndustryCode, k.FirstIndustryCode),
       COALESCE(i.SecondIndustryCode, k.SecondIndustryCode),
       COALESCE(i.ThirdIndustryCode, k.ThirdIndustryCode)
FROM secumain sm
LEFT JOIN lc_exgindustry i ON sm.ListedSector <> 7 AND i.ID = (
    SELECT n.ID FROM lc_exgindustry n
    WHERE n.CompanyCode = sm.CompanyCode AND n.Standard = 38
      AND n.InfoPublDate < DATE_ADD(:date, INTERVAL 1 DAY)
    ORDER BY n.InfoPublDate DESC, n.ID DESC LIMIT 1
)
LEFT JOIN lc_stibexgindustry k ON sm.ListedSector = 7 AND k.ID = (
    SELECT n.ID FROM lc_stibexgindustry n
    WHERE n.CompanyCode = sm.CompanyCode AND n.Standard = 38
      AND n.EffectiveDate < DATE_ADD(:date, INTERVAL 1 DAY)
      AND n.InfoPublDate < DATE_ADD(:date, INTERVAL 1 DAY)
    ORDER BY n.EffectiveDate DESC, n.InfoPublDate DESC, n.ID DESC LIMIT 1
)
WHERE {stock_universe}
  AND (i.ID IS NOT NULL OR k.ID IS NOT NULL)
  AND (i.CancelDate IS NULL OR i.CancelDate >= DATE_ADD(:date, INTERVAL 1 DAY))
  AND (k.CancelDate IS NULL OR k.CancelDate >= DATE_ADD(:date, INTERVAL 1 DAY))
ORDER BY sm.SecuCode, sm.SecuMarket
"#;

/// 返回指定日结束时的申万行业归属，每个 symbol_id/market 一条，按代码、市场排序。
/// 采用与股票风险查询相同的历史上市范围；没有有效行业记录的股票不返回。
/// Standard 固定为 38，不筛当前 IfPerformed/IfExecuted，也不跨分类标准补值。
/// 取消日不再有效；先取最新记录再检查取消日，避免回退到更旧的记录。
/// ponytail: 普通表缺少生效日，暂按 InfoPublDate 还原区间；确认供应商生效日口径后替换。
/// 两张表均含历史回填，本接口不保证分类在查询日已发布或已入库。
pub fn query_stock_industries(
    conn: &mut impl Queryable,
    date: NaiveDate,
) -> Result<Vec<StockIndustry>> {
    let sql = SQL.replace("{stock_universe}", STOCK_UNIVERSE_FILTER);
    conn.exec_iter(sql, params! { "date" => date }).context("failed to query stock industries")?
        .map(|row| {
            let (
                symbol_id,
                market,
                first_industry_code,
                second_industry_code,
                third_industry_code,
            ) = mysql::from_row_opt(row?)?;
            Ok(StockIndustry {
                symbol_id,
                market: Market::from_juyuan(market)
                    .with_context(|| format!("unknown Juyuan market code: {market}"))?,
                date,
                standard: 38,
                first_industry_code,
                second_industry_code,
                third_industry_code,
            })
        })
        .collect::<Result<_>>()
        .context("failed to decode stock industries")
}

#[cfg(test)]
mod tests {
    use super::*;
    use mysql::{Conn, Opts};
    use std::collections::HashSet;

    #[test]
    #[ignore = "requires GILDATA_URL; reads historical data without writing to the database"]
    fn historical_industry_regression() -> Result<()> {
        let mut conn = Conn::new(Opts::from_url(&std::env::var("GILDATA_URL")?)?)?;
        for (date, expected) in [((2017, 6, 28), "430101"), ((2017, 6, 29), "410401")] {
            let date = NaiveDate::from_ymd_opt(date.0, date.1, date.2).unwrap();
            let rows = query_stock_industries(&mut conn, date)?;
            let row = rows
                .iter()
                .find(|r| r.symbol_id == "000005" && r.market == Market::Shenzhen)
                .unwrap();
            assert_eq!(row.third_industry_code.as_deref(), Some(expected));
            assert!(rows.iter().all(|r| r.date == date && r.standard == 38));
            assert_eq!(
                rows.len(),
                rows.iter()
                    .map(|r| (&r.symbol_id, r.market))
                    .collect::<HashSet<_>>()
                    .len()
            );
        }

        for (date, ordinary_code, star_code) in [
            ((2021, 7, 29), "240401", "640209"),
            ((2021, 7, 30), "240302", "640107"),
        ] {
            let date = NaiveDate::from_ymd_opt(date.0, date.1, date.2).unwrap();
            let rows = query_stock_industries(&mut conn, date)?;
            let ordinary = rows
                .iter()
                .find(|r| r.symbol_id == "601899" && r.market == Market::Shanghai)
                .unwrap();
            let star = rows
                .iter()
                .find(|r| r.symbol_id == "688001" && r.market == Market::Shanghai)
                .unwrap();
            assert_eq!(ordinary.third_industry_code.as_deref(), Some(ordinary_code));
            assert_eq!(star.third_industry_code.as_deref(), Some(star_code));
        }

        // 科创板行业记录早于上市，不能提前把股票放进历史股票池。
        let before_listing = NaiveDate::from_ymd_opt(2019, 7, 19).unwrap();
        assert!(
            !query_stock_industries(&mut conn, before_listing)?
                .iter()
                .any(|r| r.symbol_id == "688001" && r.market == Market::Shanghai)
        );
        let delisted = NaiveDate::from_ymd_opt(2024, 4, 26).unwrap();
        assert!(
            !query_stock_industries(&mut conn, delisted)?
                .iter()
                .any(|r| r.symbol_id == "000005" && r.market == Market::Shenzhen)
        );
        Ok(())
    }
}
