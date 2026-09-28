use anyhow::{Context, Result};
use chrono::NaiveDate;
use clickhouse::Client;
use prismalpha::common::{
    index_daily_query::query_index_daily, stock_daily_query::query_stock_daily,
};

/// CQUOTE_HTTP_URL=http://192.168.15.20:18123；账户从环境变量读取。
#[tokio::main]
async fn main() -> Result<()> {
    let client = Client::default()
        .with_url(std::env::var("CQUOTE_HTTP_URL").context("failed to read CQUOTE_HTTP_URL")?)
        .with_user(std::env::var("CQUOTE_USER").context("failed to read CQUOTE_USER")?)
        .with_password(std::env::var("CQUOTE_PASSWORD").context("failed to read CQUOTE_PASSWORD")?)
        .with_database("cquote");
    let date = NaiveDate::from_ymd_opt(2024, 9, 30).unwrap();
    println!(
        "{:?}",
        query_stock_daily(&client, &["000001.XSHE"], date, date).await?
    );
    println!(
        "{:?}",
        query_index_daily(&client, &["000001.XSHG"], date, date).await?
    );
    Ok(())
}
