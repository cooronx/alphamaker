pub mod config;
pub mod labels;
pub mod panel;
pub mod portfolio;
pub mod runner;

pub use config::{ResearchConfig, UniversePolicy};
pub use runner::{RunResult, SourceStats, YearlyRun, execute, run, write};

use chrono::NaiveDate;
use polars::prelude::*;

pub(crate) fn during(column: &str, start: NaiveDate, end: NaiveDate) -> Expr {
    col(column)
        .gt_eq(lit(start))
        .and(col(column).lt_eq(lit(end)))
}
