use anyhow::Result;
use chrono::NaiveDate;
use clickhouse::Client;

use super::{
    daily_bar_query::query_daily_bars,
    types::{DailyBar, InstrumentType},
};

/// 查询指数日线，范围为 [start, end]，按日期、合约代码排序。
/// symbol_ids 使用完整代码（例如 000001.XSHG）；空列表返回空结果。
/// 返回的 symbol_id 不含后缀，market 由后缀解析；跳过 INDX 后缀。
pub async fn query_index_daily(
    client: &Client,
    symbol_ids: &[&str],
    start: NaiveDate,
    end: NaiveDate,
) -> Result<Vec<DailyBar>> {
    query_daily_bars(client, InstrumentType::Index, symbol_ids, start, end).await
}
