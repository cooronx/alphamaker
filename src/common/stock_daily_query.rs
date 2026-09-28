use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use clickhouse::Client;

use super::{
    daily_bar_query::query_daily_bars,
    types::{DailyBar, InstrumentType},
};

/// 查询股票原始日线，范围为 [start, end]，按日期、合约代码排序。
/// symbol_ids 使用完整代码（例如 000001.XSHE）；空列表返回空结果。
/// 返回的 symbol_id 不含后缀，market 由后缀解析；跳过 INDX 后缀。
pub async fn query_stock_daily(
    client: &Client,
    symbol_ids: &[&str],
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<DailyBar>> {
    query_daily_bars(client, InstrumentType::Stock, symbol_ids, start, end).await
}

/// 返回区间内曾出现行情的完整证券代码，不以当前上市状态过滤历史证券。
pub async fn query_stock_symbols(
    client: &Client,
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<String>> {
    ensure!(start <= end, "start date must not be after end date");
    client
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
        .with_context(|| format!("failed to query stock symbols for {start}..{end}"))
}
