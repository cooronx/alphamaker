use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use clickhouse::Client;

use crate::domain::{DailyQuote, InstrumentType, SecurityId};

use super::daily_bar::query_daily_bars;

/// 查询股票原始日线，范围为 [start, end]，按日期、合约代码排序。
/// 证券使用 `SecurityId`；空列表返回空结果。
pub async fn query_stock_daily(
    client: &Client,
    securities: &[SecurityId],
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<DailyQuote>> {
    query_daily_bars(client, InstrumentType::Stock, securities, start, end).await
}

/// 返回区间内曾出现行情的完整证券代码，不以当前上市状态过滤历史证券。
pub async fn query_stock_symbols(
    client: &Client,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<SecurityId>> {
    ensure!(start <= end, "start date must not be after end date");
    let codes = client
        .query(
            "SELECT DISTINCT order_book_id FROM stock_daily_distributed
         WHERE date BETWEEN toDate(?) AND toDate(?)
           AND (endsWith(order_book_id, '.XSHG') OR endsWith(order_book_id, '.XSHE'))
         ORDER BY order_book_id",
        )
        .bind(start.to_string())
        .bind(end.to_string())
        .fetch_all::<String>()
        .await
        .with_context(|| format!("failed to query stock symbols for {start}..{end}"))?;
    codes
        .into_iter()
        .map(|full_code| {
            SecurityId::parse_with_type(&full_code, InstrumentType::Stock)
                .with_context(|| format!("invalid CQuote stock code: {full_code}"))
        })
        .collect()
}
