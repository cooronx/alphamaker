use anyhow::{Context, Result, ensure};

use super::UniversePolicy;
use crate::domain::{
    AdjustmentEvent, DailyQuote, IndustryMembership, InstrumentType, Market, MarketCap, SecurityId,
    StEvent, TradingCalendar,
};
use crate::sources::{
    config::DatabaseConfig,
    cquote::{query_index_daily, query_stock_daily, query_stock_symbols},
    gildata::{
        query_adjusting_factors, query_stock_industry_history, query_stock_market_caps,
        query_stock_st_history, query_trading_days,
    },
};
use chrono::NaiveDate;

use super::schema::PanelColumn;

/// 原始数据加载结果，尚未按交易日历铺开。
pub struct LoadedData {
    pub calendar: TradingCalendar,
    pub quotes: Vec<DailyQuote>,
    pub adjustments: Vec<AdjustmentEvent>,
    pub st_events: Vec<StEvent>,
    pub benchmark: Vec<DailyQuote>,
    pub market_caps: Vec<MarketCap>,
    pub industries: Vec<IndustryMembership>,
}

/// 实际取数区间与所需字段。仅组合评估需要信号区间的基准行情。
pub struct DataRequest<'a> {
    pub start: NaiveDate,
    pub end: NaiveDate,
    pub universe: &'a UniversePolicy,
    pub benchmark: Option<(&'a str, NaiveDate, NaiveDate)>,
    pub columns: &'a [PanelColumn],
}

pub async fn load(config: &DataRequest<'_>, db: &DatabaseConfig) -> Result<LoadedData> {
    let (start, end) = (config.start, config.end);
    ensure!(start <= end, "invalid market data range");
    let needs_market_cap = config.columns.contains(&PanelColumn::MarketCap);
    let needs_industry = config.columns.iter().any(|column| {
        matches!(
            column,
            PanelColumn::IndustryL1 | PanelColumn::IndustryL2 | PanelColumn::IndustryL3
        )
    });
    if let Some(qdata) = &db.duckdb_qdata {
        ensure!(
            !config.columns.contains(&PanelColumn::IndustryL3),
            "qdata only supports industry_l1 and industry_l2"
        );
        return crate::sources::qdata::load(qdata, config, needs_market_cap, needs_industry);
    }
    eprintln!("[data] Loading trading calendars...");
    let mut conn = mysql::Conn::new(db.gildata_opts()).context("failed to connect to Gildata")?;
    let shanghai = query_trading_days(&mut conn, Market::Shanghai, start, end)?;
    let shenzhen = query_trading_days(&mut conn, Market::Shenzhen, start, end)?;
    ensure!(
        !shanghai.is_empty() && shanghai == shenzhen,
        "Shanghai/Shenzhen calendars disagree or are empty"
    );
    let calendar = TradingCalendar::new(shanghai)?;

    eprintln!("[data] Loading adjustment events...");
    let adjustments = query_adjusting_factors(&mut conn, end)?;
    eprintln!("[data] Loading ST history...");
    let st_events = query_stock_st_history(&mut conn, end)?;
    let market_caps = if needs_market_cap {
        eprintln!("[data] Loading market caps...");
        query_stock_market_caps(&mut conn, start, end)?
    } else {
        Vec::new()
    };
    let industries = if needs_industry {
        eprintln!("[data] Loading industry history...");
        query_stock_industry_history(&mut conn, end)?
    } else {
        Vec::new()
    };
    drop(conn);
    let client = db.cquote_client();
    let prefixes = config.universe.active_prefixes();
    eprintln!("[data] Loading stock universe...");
    let symbols: Vec<SecurityId> = query_stock_symbols(&client, start, end)
        .await?
        .into_iter()
        .filter(|security| {
            prefixes
                .iter()
                .any(|prefix| security.code.starts_with(prefix))
        })
        .collect();
    let mut quotes = Vec::new();
    eprintln!(
        "[data] Loading daily bars for {} securities...",
        symbols.len()
    );
    for (batch, chunk) in symbols.chunks(256).enumerate() {
        quotes.extend(query_stock_daily(&client, chunk, start, end).await?);
        eprintln!(
            "[data] Daily bars: {}/{} batches, {} rows",
            batch + 1,
            symbols.len().div_ceil(256),
            quotes.len()
        );
    }
    let benchmark = if let Some((code, from, to)) = config.benchmark {
        eprintln!("[data] Loading benchmark... ");
        let mut benchmark_codes = vec![
            code,
            "000300.XSHG",
            "000905.XSHG",
            "000852.XSHG",
            "000985.XSHG",
        ];
        benchmark_codes.sort_unstable();
        benchmark_codes.dedup();
        let benchmark_ids = benchmark_codes
            .iter()
            .map(|code| SecurityId::parse_with_type(code, InstrumentType::Index))
            .collect::<Result<Vec<_>>>()?;
        let benchmark = query_index_daily(&client, &benchmark_ids, from, to).await?;
        for security in &benchmark_ids {
            ensure!(
                benchmark.iter().any(|bar| &bar.security == security),
                "missing benchmark data for {}",
                security.full_code()
            );
        }
        benchmark
    } else {
        Vec::new()
    };
    Ok(LoadedData {
        calendar,
        quotes,
        adjustments,
        st_events,
        benchmark,
        market_caps,
        industries,
    })
}
