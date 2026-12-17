//! 系统自有的数据定义。
//!
//! 本层不依赖数据库驱动、SQL、厂商字段名或市场代码编码；这些差异全部由
//! `crate::sources` 的适配器负责转换。面板与因子只使用这里的类型和
//! `crate::data::schema` 定义的标准列。

mod action;
mod calendar;
mod industry;
mod market_cap;
mod quote;
mod risk;
mod security;

pub use action::{AdjustmentEvent, StEvent};
pub use calendar::TradingCalendar;
pub use industry::{IndustryMembership, IndustryScheme};
pub use market_cap::MarketCap;
pub use quote::{DailyQuote, TradingLimits};
pub use risk::StockRisk;
pub use security::{InstrumentType, Market, SecurityId};
