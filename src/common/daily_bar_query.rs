use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use clickhouse::Client;

use super::types::{DailyBar, InstrumentType};

pub(super) async fn query_daily_bars(
    client: &Client,
    instrument_type: InstrumentType,
    symbol_ids: &[&str],
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<DailyBar>> {
    ensure!(start <= end, "start date must not be after end date");
    if symbol_ids.is_empty() {
        return Ok(Vec::new());
    }
    // 表名和额外列只来自枚举；用户参数统一通过 bind 传递。
    let (table, extra_columns) = match instrument_type {
        InstrumentType::Stock => (
            "stock_daily_distributed",
            "toNullable(toFloat64(limit_up)) AS limit_up,
             toNullable(toFloat64(limit_down)) AS limit_down,
             toNullable(toFloat64(num_trades)) AS trade_count",
        ),
        InstrumentType::Index => (
            "index_daily_distributed",
            "CAST(NULL AS Nullable(Float64)) AS limit_up,
             CAST(NULL AS Nullable(Float64)) AS limit_down,
             CAST(NULL AS Nullable(Float64)) AS trade_count",
        ),
    };
    let sql = format!(
        "SELECT splitByChar('.', order_book_id)[1] AS symbol_id,
                splitByChar('.', order_book_id)[2] AS market,
                toUInt8(?) AS instrument_type, date,
                toFloat64(open) AS open, toFloat64(high) AS high,
                toFloat64(low) AS low, toFloat64(close) AS close,
                toFloat64(prev_close) AS prev_close, toFloat64(volume) AS volume,
                toFloat64(total_turnover) AS turnover, {extra_columns}
         FROM {table}
         WHERE order_book_id IN ? AND date BETWEEN toDate(?) AND toDate(?)
           AND NOT endsWith(order_book_id, '.INDX')
         ORDER BY date, order_book_id"
    );
    client
        .query(&sql)
        .bind(instrument_type as u8)
        .bind(symbol_ids)
        .bind(start.to_string())
        .bind(end.to_string())
        .fetch_all::<DailyBar>()
        .await
        .with_context(|| format!("failed to query {table} for {start}..{end}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::{
        index_daily_query::query_index_daily,
        stock_daily_query::{query_stock_daily, query_stock_symbols},
        types::Market,
    };

    #[tokio::test]
    async fn validates_inputs_without_connecting() {
        let client = Client::default();
        let start = NaiveDate::from_ymd_opt(2024, 9, 30).unwrap();
        let end = NaiveDate::from_ymd_opt(2024, 10, 8).unwrap();
        for kind in [InstrumentType::Stock, InstrumentType::Index] {
            assert!(
                query_daily_bars(&client, kind, &[], start, end)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                query_daily_bars(&client, kind, &["000001.XSHG"], end, start)
                    .await
                    .unwrap_err()
                    .to_string(),
                "start date must not be after end date"
            );
        }
        assert_eq!(
            query_stock_symbols(&client, end, start)
                .await
                .unwrap_err()
                .to_string(),
            "start date must not be after end date"
        );
        assert!(InstrumentType::try_from(0).is_err());
    }

    #[tokio::test]
    #[ignore = "requires CQUOTE_HTTP_URL, CQUOTE_USER, CQUOTE_PASSWORD; read-only"]
    async fn daily_bars_regression() -> Result<()> {
        let client = Client::default()
            .with_url(std::env::var("CQUOTE_HTTP_URL")?)
            .with_user(std::env::var("CQUOTE_USER")?)
            .with_password(std::env::var("CQUOTE_PASSWORD")?)
            .with_database("cquote");
        let start = NaiveDate::from_ymd_opt(2024, 9, 30).unwrap();
        let end = NaiveDate::from_ymd_opt(2024, 10, 8).unwrap();
        let rows = query_stock_daily(&client, &["000001.XSHE", "601899.XSHG"], start, end).await?;
        assert_eq!(rows.len(), 4);
        assert!(
            rows.windows(2)
                .all(|w| (w[0].date, &w[0].symbol_id) < (w[1].date, &w[1].symbol_id))
        );
        assert!(
            rows.iter()
                .all(|r| r.instrument_type == InstrumentType::Stock
                    && (r.date == start || r.date == end)
                    && r.limit_up.is_some()
                    && r.limit_down.is_some()
                    && r.trade_count.is_some())
        );
        assert!(rows.iter().all(|r| match r.symbol_id.as_str() {
            "000001" => r.market == Market::Shenzhen,
            "601899" => r.market == Market::Shanghai,
            _ => false,
        }));
        let row = rows
            .iter()
            .find(|r| r.symbol_id == "000001" && r.market == Market::Shenzhen && r.date == start)
            .unwrap();
        assert!((row.close - 12.21).abs() < 1e-8);
        assert_eq!(row.volume, 543028364.0);
        assert_eq!(row.turnover, 6467438837.0);
        assert_eq!(row.trade_count, Some(271292.0));

        let rows = query_index_daily(
            &client,
            &["000001.XSHG", "000001.INDX", "399001.XSHE", "899050.BJ"],
            start,
            start,
        )
        .await?;
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter()
                .map(|r| (r.symbol_id.as_str(), r.market))
                .collect::<Vec<_>>(),
            vec![
                ("000001", Market::Shanghai),
                ("399001", Market::Shenzhen),
                ("899050", Market::Beijing)
            ]
        );
        assert!(
            rows.iter()
                .all(|r| r.instrument_type == InstrumentType::Index)
        );
        let row = &rows[0];
        assert_eq!(row.instrument_type, InstrumentType::Index);
        assert_eq!(row.date, start);
        assert_eq!(row.symbol_id, "000001");
        assert_eq!(row.market, Market::Shanghai);
        assert!((row.close - 3336.5).abs() < 1e-8);
        assert_eq!(row.turnover, 1167772549990.0);
        assert!(row.limit_up.is_none() && row.limit_down.is_none() && row.trade_count.is_none());
        assert!(
            query_index_daily(&client, &["000001.INDX"], start, start)
                .await?
                .is_empty()
        );

        let holiday = NaiveDate::from_ymd_opt(2024, 10, 1).unwrap();
        assert!(
            query_stock_daily(&client, &["000001.XSHE"], holiday, holiday)
                .await?
                .is_empty()
        );
        assert!(
            query_index_daily(&client, &["000001.XSHG' OR 1=1 --"], start, start)
                .await?
                .is_empty()
        );
        Ok(())
    }
}
