use anyhow::Result;
use chrono::NaiveDate;
use clickhouse::Client;

use crate::domain::{DailyQuote, InstrumentType, SecurityId};

use super::daily_bar::query_daily_bars;

/// 查询指数日线，范围为 [start, end]，按日期、合约代码排序。
/// 证券使用 `SecurityId`；空列表返回空结果。
pub async fn query_index_daily(
    client: &Client,
    securities: &[SecurityId],
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<DailyQuote>> {
    query_daily_bars(client, InstrumentType::Index, securities, start, end).await
}
