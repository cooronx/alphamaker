//! 标准数据层：加载、规范化与面板 schema。

pub mod loader;
pub mod panel;
pub mod schema;

pub use loader::{LoadedData, load};
pub use panel::{PanelStats, build};
