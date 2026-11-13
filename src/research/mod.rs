//! 因子研究编排层：配置、标签、组合与运行器。
//!
//! 数据加载和标准面板位于 `crate::data`，因子实现与查找表位于 `crate::factors`。

pub mod config;
pub mod dataset;
pub mod labels;
pub mod neutralize;
pub mod portfolio;
pub mod runner;
pub mod store;

pub use config::{ResearchConfig, UniversePolicy};
pub use runner::{
    PreparedBatch, RunResult, SourceStats, YearlyRun, execute, prepare_batch, run, write,
    write_batch_failures, write_batch_summary,
};
pub use store::{FactorVersion, StoreStats, store_factor};

use chrono::NaiveDate;
use polars::prelude::*;

pub(crate) fn during(column: &str, start: NaiveDate, end: NaiveDate) -> Expr {
    col(column)
        .gt_eq(lit(start))
        .and(col(column).lt_eq(lit(end)))
}
