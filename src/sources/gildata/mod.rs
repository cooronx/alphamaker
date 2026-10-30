//! 聚源参考数据源适配器。

pub mod adjustment;
pub mod calendar;
pub mod industry;
pub mod market_cap;
pub mod risk;

pub(crate) mod market;
pub(crate) mod universe;

pub use adjustment::query_adjusting_factors;
pub use calendar::query_trading_days;
pub use industry::{query_stock_industries, query_stock_industry_history};
pub use market_cap::query_stock_market_caps;
pub use risk::{query_stock_risks, query_stock_st_history};
