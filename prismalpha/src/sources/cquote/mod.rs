//! CQuote 行情源适配器。

mod daily_bar;
mod dto;
mod index_daily;
mod stock_daily;

pub use daily_bar::query_daily_bars;
pub use index_daily::query_index_daily;
pub use stock_daily::{query_stock_daily, query_stock_symbols};
