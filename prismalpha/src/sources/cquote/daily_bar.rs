use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use clickhouse::Client;

use crate::domain::{DailyQuote, InstrumentType, SecurityId};

use super::dto::CquoteDailyBarRow;

pub async fn query_daily_bars(
    client: &Client,
    instrument_type: InstrumentType,
    securities: &[SecurityId],
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<DailyQuote>> {
    ensure!(start <= end, "start date must not be after end date");
    ensure!(
        securities
            .iter()
            .all(|security| security.instrument_type == instrument_type),
        "security instrument type does not match query"
    );
    if securities.is_empty() {
        return Ok(Vec::new());
    }
    // 表名和额外列只来自枚举；用户参数统一通过 bind 传递。
    let (table, extra_columns) = match instrument_type {
        InstrumentType::Stock => (
            "stock_daily_distributed",
            "toNullable(toFloat64(limit_up)) AS limit_up,
             toNullable(toFloat64(limit_down)) AS limit_down",
        ),
        InstrumentType::Index => (
            "index_daily_distributed",
            "CAST(NULL AS Nullable(Float64)) AS limit_up,
             CAST(NULL AS Nullable(Float64)) AS limit_down",
        ),
    };
    let full_codes: Vec<String> = securities.iter().map(SecurityId::full_code).collect();
    let full_codes: Vec<&str> = full_codes.iter().map(String::as_str).collect();
    let sql = format!(
        "SELECT splitByChar('.', order_book_id)[1] AS symbol_id,
                splitByChar('.', order_book_id)[2] AS market,
                toUInt8(?) AS instrument_type, date,
                toFloat64(open) AS open, toFloat64(high) AS high,
                toFloat64(low) AS low, toFloat64(close) AS close,
                toFloat64(volume) AS volume, toFloat64(total_turnover) AS amount,
                {extra_columns}
         FROM {table}
         WHERE order_book_id IN ? AND date BETWEEN toDate(?) AND toDate(?)
           AND NOT endsWith(order_book_id, '.INDX')
         ORDER BY date, order_book_id"
    );
    client
        .query(&sql)
        .bind(instrument_type as u8)
        .bind(full_codes)
        .bind(start.to_string())
        .bind(end.to_string())
        .fetch_all::<CquoteDailyBarRow>()
        .await
        .with_context(|| format!("failed to query {table} for {start}..{end}"))?
        .into_iter()
        .map(DailyQuote::try_from)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::Market;
    use crate::sources::cquote::{query_index_daily, query_stock_daily, query_stock_symbols};

    #[tokio::test]
    async fn validates_inputs_without_connecting() {
        let client = Client::default();
        let start = NaiveDate::from_ymd_opt(2024, 9, 30).unwrap();
        let end = NaiveDate::from_ymd_opt(2024, 10, 8).unwrap();
        for (kind, market) in [
            (InstrumentType::Stock, Market::Shenzhen),
            (InstrumentType::Index, Market::Shanghai),
        ] {
            let security = SecurityId::new("000001", market, kind);
            assert!(
                query_daily_bars(&client, kind, &[], start, end)
                    .await
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                query_daily_bars(&client, kind, &[security], end, start)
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
        let stocks = [
            SecurityId::new("000001", Market::Shenzhen, InstrumentType::Stock),
            SecurityId::new("601899", Market::Shanghai, InstrumentType::Stock),
        ];
        let rows = query_stock_daily(&client, &stocks, start, end).await?;
        assert_eq!(rows.len(), 4);
        assert!(
            rows.windows(2)
                .all(|w| (w[0].date, &w[0].security.code) < (w[1].date, &w[1].security.code))
        );
        assert!(rows.iter().all(|r| {
            r.security.instrument_type == InstrumentType::Stock
                && (r.date == start || r.date == end)
                && r.limits.up.is_some()
                && r.limits.down.is_some()
        }));
        assert!(rows.iter().all(|r| match r.security.code.as_str() {
            "000001" => r.security.market == Market::Shenzhen,
            "601899" => r.security.market == Market::Shanghai,
            _ => false,
        }));
        let row = rows
            .iter()
            .find(|r| {
                r.security.code == "000001"
                    && r.security.market == Market::Shenzhen
                    && r.date == start
            })
            .unwrap();
        assert!((row.close.unwrap() - 12.21).abs() < 1e-8);
        assert_eq!(row.volume, Some(543028364.0));
        assert_eq!(row.amount, Some(6467438837.0));

        // 无线传媒上市初期，CQuote 的涨跌停价均为 0。
        let ipo = [SecurityId::new(
            "301551",
            Market::Shenzhen,
            InstrumentType::Stock,
        )];
        let rows = query_stock_daily(&client, &ipo, start, start).await?;
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].open, Some(59.0));
        assert_eq!(rows[0].limits, crate::domain::TradingLimits::default());

        let indexes = [
            SecurityId::new("000001", Market::Shanghai, InstrumentType::Index),
            SecurityId::new("000001", Market::Beijing, InstrumentType::Index),
            SecurityId::new("399001", Market::Shenzhen, InstrumentType::Index),
            SecurityId::new("899050", Market::Beijing, InstrumentType::Index),
        ];
        let rows = query_index_daily(&client, &indexes, start, start).await?;
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows.iter()
                .map(|r| (r.security.code.as_str(), r.security.market))
                .collect::<Vec<_>>(),
            vec![
                ("000001", Market::Shanghai),
                ("399001", Market::Shenzhen),
                ("899050", Market::Beijing)
            ]
        );
        assert!(
            rows.iter()
                .all(|r| r.security.instrument_type == InstrumentType::Index)
        );
        let row = &rows[0];
        assert_eq!(row.security.instrument_type, InstrumentType::Index);
        assert_eq!(row.date, start);
        assert_eq!(row.security.code, "000001");
        assert_eq!(row.security.market, Market::Shanghai);
        assert!((row.close.unwrap() - 3336.5).abs() < 1e-8);
        assert_eq!(row.amount, Some(1167772549990.0));
        assert!(row.limits.up.is_none() && row.limits.down.is_none());

        let holiday = NaiveDate::from_ymd_opt(2024, 10, 1).unwrap();
        let stock = [SecurityId::new(
            "000001",
            Market::Shenzhen,
            InstrumentType::Stock,
        )];
        assert!(
            query_stock_daily(&client, &stock, holiday, holiday)
                .await?
                .is_empty()
        );
        let injection = [SecurityId::new(
            "000001'",
            Market::Shanghai,
            InstrumentType::Index,
        )];
        assert!(
            query_index_daily(&client, &injection, start, start)
                .await?
                .is_empty()
        );
        Ok(())
    }
}
