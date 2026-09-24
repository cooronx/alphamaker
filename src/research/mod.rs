//! 因子研究编排层：配置、数据面板、标签、因子查找与运行器。
//!
//! 只有 panel::load 访问数据库，且 build/labels/run 都接受依赖而不是自己加载，
//! 因此全部逻辑可以用内存数据测试；数据源不再抽出第二个 seam。

pub mod config;
pub mod factors;
pub mod labels;
pub mod panel;
pub mod runner;

pub use config::{LabelConfig, LabelConvention, ResearchConfig, UniversePolicy};
pub use runner::{RunResult, SourceStats, YearlyRun, execute, run, write};

use chrono::NaiveDate;
use polars::prelude::*;

pub(crate) fn during(column: &str, start: NaiveDate, end: NaiveDate) -> Expr {
    col(column)
        .gt_eq(lit(start))
        .and(col(column).lt_eq(lit(end)))
}
