//! 因子研究编排层：配置、中性化、快照与运行器。
//!
//! 数据加载和标准面板位于 `crate::data`，因子实现与查找表位于 `crate::factors`。

pub mod config;
pub mod dataset;
pub use crate::backtest::{labels, portfolio};
pub mod neutralize;

pub mod runner;
pub use crate::factors::store;

pub use config::{ResearchConfig, UniversePolicy};
pub use runner::{
    PreparedBatch, RunResult, SourceStats, YearlyRun, execute, prepare_batch, prepare_compute,
    prepare_from_store, run, write, write_batch_failures, write_batch_summary,
};
pub use store::{FactorVersion, StoreStats, store_factor};

pub(crate) use crate::data::during;
