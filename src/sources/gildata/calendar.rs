use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use mysql::{params, prelude::Queryable};

use crate::domain::Market;

use super::market::to_juyuan;

/// 返回指定市场在 [start, end] 内的交易日，按日期升序排列。
/// 非交易日不返回；范围内无交易日时返回空列表；start > end 时返回错误。
pub fn query_trading_days(
    conn: &mut impl Queryable,
    market: Market,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<NaiveDate>> {
    ensure!(start <= end, "start date must not be after end date");
    conn.exec_iter(
        "SELECT DATE(TradingDate) FROM qt_tradingdaynew
         WHERE SecuMarket = :market AND IfTradingDay = 1
           AND TradingDate >= :start AND TradingDate < DATE_ADD(:end, INTERVAL 1 DAY)
         ORDER BY TradingDate",
        params! { "market" => to_juyuan(market), "start" => start, "end" => end },
    )
    .with_context(|| format!("failed to query {market:?} trading days for {start}..{end}"))?
    .map(|row| Ok(mysql::from_row_opt(row?)?))
    .collect::<Result<_>>()
    .context("failed to decode trading days")
}

#[cfg(test)]
mod tests {
    use super::*;
    use mysql::{Conn, Opts};

    #[test]
    #[ignore = "requires GILDATA_URL; reads historical data without writing to the database"]
    fn trading_day_range_regression() -> Result<()> {
        let mut conn = Conn::new(Opts::from_url(&std::env::var("GILDATA_URL")?)?)?;
        let start = NaiveDate::from_ymd_opt(2024, 9, 30).unwrap();
        let end = NaiveDate::from_ymd_opt(2024, 10, 8).unwrap();
        let holiday = NaiveDate::from_ymd_opt(2024, 10, 1).unwrap();
        for market in [Market::Shanghai, Market::Shenzhen, Market::Beijing] {
            assert_eq!(
                query_trading_days(&mut conn, market, start, end)?,
                vec![start, end]
            );
            assert_eq!(
                query_trading_days(&mut conn, market, start, start)?,
                vec![start]
            );
            assert!(query_trading_days(&mut conn, market, holiday, holiday)?.is_empty());
        }
        assert_eq!(
            query_trading_days(&mut conn, Market::Shanghai, end, start)
                .unwrap_err()
                .to_string(),
            "start date must not be after end date"
        );
        Ok(())
    }
}
