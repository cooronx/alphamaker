//! 标准数据层：加载、规范化与面板 schema。

pub mod loader;
pub mod panel;
pub mod schema;

pub use loader::{LoadedData, load};
pub use panel::{PanelStats, build};
pub mod universe;
use chrono::NaiveDate;
use polars::prelude::*;
pub use universe::UniversePolicy;

pub(crate) fn during(column: &str, start: NaiveDate, end: NaiveDate) -> Expr {
    col(column)
        .gt_eq(lit(start))
        .and(col(column).lt_eq(lit(end)))
}
