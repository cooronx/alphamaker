//! 数据源适配器。
//!
//! 适配器负责把厂商的字段、编码、日期和空值语义映射为 `crate::domain` 的
//! 自有类型；领域层和因子层不直接依赖这里的实现。

pub mod config;
pub mod cquote;
pub mod gildata;

pub use config::DatabaseConfig;
pub(crate) mod qdata;
