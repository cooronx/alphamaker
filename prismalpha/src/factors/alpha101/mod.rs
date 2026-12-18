//! Alpha101 因子注册与结果校验。
mod formulas;
#[cfg(test)]
mod tests;

use super::FactorSpec;
use crate::data::schema::PanelColumn;
use formulas::*;
use polars::prelude::*;

pub(super) const FACTORS: &[&FactorSpec] = &[
    &ALPHA001, &ALPHA002, &ALPHA003, &ALPHA004, &ALPHA005, &ALPHA006, &ALPHA007, &ALPHA008,
    &ALPHA009, &ALPHA010, &ALPHA011, &ALPHA012, &ALPHA013, &ALPHA014, &ALPHA015, &ALPHA016,
    &ALPHA017, &ALPHA018, &ALPHA019, &ALPHA020, &ALPHA021, &ALPHA022, &ALPHA023, &ALPHA024,
    &ALPHA025, &ALPHA026, &ALPHA027, &ALPHA028, &ALPHA029, &ALPHA030, &ALPHA031, &ALPHA032,
    &ALPHA033, &ALPHA034, &ALPHA035, &ALPHA036, &ALPHA037, &ALPHA038, &ALPHA039, &ALPHA040,
    &ALPHA041, &ALPHA042, &ALPHA043, &ALPHA044, &ALPHA045, &ALPHA046, &ALPHA047, &ALPHA048,
    &ALPHA049, &ALPHA050,
];

pub const ALPHA001: FactorSpec = FactorSpec {
    name: "alpha101.alpha001",
    warmup_days: 24,
    required_columns: &[PanelColumn::Close, PanelColumn::Returns],
    compute: alpha001,
    check: None,
};

pub const ALPHA002: FactorSpec = FactorSpec {
    name: "alpha101.alpha002",
    warmup_days: 7,
    required_columns: &[PanelColumn::Open, PanelColumn::Close, PanelColumn::Volume],
    compute: alpha002,
    check: Some(check_correlation_range),
};

pub const ALPHA003: FactorSpec = FactorSpec {
    name: "alpha101.alpha003",
    warmup_days: 9,
    required_columns: &[PanelColumn::Open, PanelColumn::Volume],
    compute: alpha003,
    check: Some(check_correlation_range),
};

pub const ALPHA004: FactorSpec = FactorSpec {
    name: "alpha101.alpha004",
    warmup_days: 8,
    required_columns: &[PanelColumn::Low],
    compute: alpha004,
    check: None,
};

pub const ALPHA005: FactorSpec = FactorSpec {
    name: "alpha101.alpha005",
    warmup_days: 9,
    required_columns: &[PanelColumn::Open, PanelColumn::Close, PanelColumn::Vwap],
    compute: alpha005,
    check: None,
};

pub const ALPHA006: FactorSpec = FactorSpec {
    name: "alpha101.alpha006",
    warmup_days: 9,
    required_columns: &[PanelColumn::Open, PanelColumn::Volume],
    compute: alpha006,
    check: Some(check_correlation_range),
};

pub const ALPHA007: FactorSpec = FactorSpec {
    name: "alpha101.alpha007",
    warmup_days: 66,
    required_columns: &[PanelColumn::Volume, PanelColumn::Close],
    compute: alpha007,
    check: None,
};

pub const ALPHA008: FactorSpec = FactorSpec {
    name: "alpha101.alpha008",
    warmup_days: 15,
    required_columns: &[PanelColumn::Open, PanelColumn::Returns],
    compute: alpha008,
    check: None,
};

pub const ALPHA009: FactorSpec = FactorSpec {
    name: "alpha101.alpha009",
    warmup_days: 5,
    required_columns: &[PanelColumn::Close],
    compute: alpha009,
    check: None,
};

pub const ALPHA010: FactorSpec = FactorSpec {
    name: "alpha101.alpha010",
    warmup_days: 4,
    required_columns: &[PanelColumn::Close],
    compute: alpha010,
    check: None,
};

pub const ALPHA011: FactorSpec = FactorSpec {
    name: "alpha101.alpha011",
    warmup_days: 3,
    required_columns: &[PanelColumn::Vwap, PanelColumn::Close, PanelColumn::Volume],
    compute: alpha011,
    check: None,
};

pub const ALPHA012: FactorSpec = FactorSpec {
    name: "alpha101.alpha012",
    warmup_days: 1,
    required_columns: &[PanelColumn::Volume, PanelColumn::Close],
    compute: alpha012,
    check: None,
};

pub const ALPHA013: FactorSpec = FactorSpec {
    name: "alpha101.alpha013",
    warmup_days: 4,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha013,
    check: None,
};

pub const ALPHA014: FactorSpec = FactorSpec {
    name: "alpha101.alpha014",
    warmup_days: 9,
    required_columns: &[PanelColumn::Returns, PanelColumn::Open, PanelColumn::Volume],
    compute: alpha014,
    check: None,
};

pub const ALPHA015: FactorSpec = FactorSpec {
    name: "alpha101.alpha015",
    warmup_days: 4,
    required_columns: &[PanelColumn::High, PanelColumn::Volume],
    compute: alpha015,
    check: None,
};

pub const ALPHA016: FactorSpec = FactorSpec {
    name: "alpha101.alpha016",
    warmup_days: 4,
    required_columns: &[PanelColumn::High, PanelColumn::Volume],
    compute: alpha016,
    check: None,
};

pub const ALPHA017: FactorSpec = FactorSpec {
    name: "alpha101.alpha017",
    warmup_days: 23,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha017,
    check: None,
};

pub const ALPHA018: FactorSpec = FactorSpec {
    name: "alpha101.alpha018",
    warmup_days: 9,
    required_columns: &[PanelColumn::Close, PanelColumn::Open],
    compute: alpha018,
    check: None,
};

pub const ALPHA019: FactorSpec = FactorSpec {
    name: "alpha101.alpha019",
    warmup_days: 250,
    required_columns: &[PanelColumn::Close, PanelColumn::Returns],
    compute: alpha019,
    check: None,
};

pub const ALPHA020: FactorSpec = FactorSpec {
    name: "alpha101.alpha020",
    warmup_days: 1,
    required_columns: &[
        PanelColumn::Open,
        PanelColumn::High,
        PanelColumn::Close,
        PanelColumn::Low,
    ],
    compute: alpha020,
    check: None,
};

pub const ALPHA021: FactorSpec = FactorSpec {
    name: "alpha101.alpha021",
    warmup_days: 19,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha021,
    check: None,
};

pub const ALPHA022: FactorSpec = FactorSpec {
    name: "alpha101.alpha022",
    warmup_days: 19,
    required_columns: &[PanelColumn::High, PanelColumn::Volume, PanelColumn::Close],
    compute: alpha022,
    check: None,
};

pub const ALPHA023: FactorSpec = FactorSpec {
    name: "alpha101.alpha023",
    warmup_days: 19,
    required_columns: &[PanelColumn::High],
    compute: alpha023,
    check: None,
};

pub const ALPHA024: FactorSpec = FactorSpec {
    name: "alpha101.alpha024",
    warmup_days: 199,
    required_columns: &[PanelColumn::Close],
    compute: alpha024,
    check: None,
};

pub const ALPHA025: FactorSpec = FactorSpec {
    name: "alpha101.alpha025",
    warmup_days: 19,
    required_columns: &[
        PanelColumn::Returns,
        PanelColumn::Volume,
        PanelColumn::Vwap,
        PanelColumn::High,
        PanelColumn::Close,
    ],
    compute: alpha025,
    check: None,
};

pub const ALPHA026: FactorSpec = FactorSpec {
    name: "alpha101.alpha026",
    warmup_days: 10,
    required_columns: &[PanelColumn::Volume, PanelColumn::High],
    compute: alpha026,
    check: None,
};

pub const ALPHA027: FactorSpec = FactorSpec {
    name: "alpha101.alpha027",
    warmup_days: 6,
    required_columns: &[PanelColumn::Volume, PanelColumn::Vwap],
    compute: alpha027,
    check: None,
};

pub const ALPHA028: FactorSpec = FactorSpec {
    name: "alpha101.alpha028",
    warmup_days: 23,
    required_columns: &[
        PanelColumn::Volume,
        PanelColumn::Low,
        PanelColumn::High,
        PanelColumn::Close,
    ],
    compute: alpha028,
    check: None,
};

pub const ALPHA029: FactorSpec = FactorSpec {
    name: "alpha101.alpha029",
    warmup_days: 11,
    required_columns: &[PanelColumn::Close, PanelColumn::Returns],
    compute: alpha029,
    check: None,
};

pub const ALPHA030: FactorSpec = FactorSpec {
    name: "alpha101.alpha030",
    warmup_days: 19,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha030,
    check: None,
};

pub const ALPHA031: FactorSpec = FactorSpec {
    name: "alpha101.alpha031",
    warmup_days: 30,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume, PanelColumn::Low],
    compute: alpha031,
    check: None,
};

pub const ALPHA032: FactorSpec = FactorSpec {
    name: "alpha101.alpha032",
    warmup_days: 234,
    required_columns: &[PanelColumn::Close, PanelColumn::Vwap],
    compute: alpha032,
    check: None,
};

pub const ALPHA033: FactorSpec = FactorSpec {
    name: "alpha101.alpha033",
    warmup_days: 0,
    required_columns: &[PanelColumn::Open, PanelColumn::Close],
    compute: alpha033,
    check: None,
};

pub const ALPHA034: FactorSpec = FactorSpec {
    name: "alpha101.alpha034",
    warmup_days: 5,
    required_columns: &[PanelColumn::Returns, PanelColumn::Close],
    compute: alpha034,
    check: None,
};

pub const ALPHA035: FactorSpec = FactorSpec {
    name: "alpha101.alpha035",
    warmup_days: 32,
    required_columns: &[
        PanelColumn::Volume,
        PanelColumn::Close,
        PanelColumn::High,
        PanelColumn::Low,
        PanelColumn::Returns,
    ],
    compute: alpha035,
    check: None,
};

pub const ALPHA036: FactorSpec = FactorSpec {
    name: "alpha101.alpha036",
    warmup_days: 199,
    required_columns: &[
        PanelColumn::Close,
        PanelColumn::Open,
        PanelColumn::Volume,
        PanelColumn::Returns,
        PanelColumn::Vwap,
    ],
    compute: alpha036,
    check: None,
};

pub const ALPHA037: FactorSpec = FactorSpec {
    name: "alpha101.alpha037",
    warmup_days: 200,
    required_columns: &[PanelColumn::Open, PanelColumn::Close],
    compute: alpha037,
    check: None,
};

pub const ALPHA038: FactorSpec = FactorSpec {
    name: "alpha101.alpha038",
    warmup_days: 9,
    required_columns: &[PanelColumn::Close, PanelColumn::Open],
    compute: alpha038,
    check: None,
};

pub const ALPHA039: FactorSpec = FactorSpec {
    name: "alpha101.alpha039",
    warmup_days: 250,
    required_columns: &[
        PanelColumn::Close,
        PanelColumn::Volume,
        PanelColumn::Returns,
    ],
    compute: alpha039,
    check: None,
};

pub const ALPHA040: FactorSpec = FactorSpec {
    name: "alpha101.alpha040",
    warmup_days: 9,
    required_columns: &[PanelColumn::High, PanelColumn::Volume],
    compute: alpha040,
    check: None,
};

pub const ALPHA041: FactorSpec = FactorSpec {
    name: "alpha101.alpha041",
    warmup_days: 0,
    required_columns: &[PanelColumn::High, PanelColumn::Low, PanelColumn::Vwap],
    compute: alpha041,
    check: None,
};

pub const ALPHA042: FactorSpec = FactorSpec {
    name: "alpha101.alpha042",
    warmup_days: 0,
    required_columns: &[PanelColumn::Vwap, PanelColumn::Close],
    compute: alpha042,
    check: None,
};

pub const ALPHA043: FactorSpec = FactorSpec {
    name: "alpha101.alpha043",
    warmup_days: 38,
    required_columns: &[PanelColumn::Volume, PanelColumn::Close],
    compute: alpha043,
    check: None,
};

pub const ALPHA044: FactorSpec = FactorSpec {
    name: "alpha101.alpha044",
    warmup_days: 4,
    required_columns: &[PanelColumn::High, PanelColumn::Volume],
    compute: alpha044,
    check: None,
};

pub const ALPHA045: FactorSpec = FactorSpec {
    name: "alpha101.alpha045",
    warmup_days: 24,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha045,
    check: None,
};

pub const ALPHA046: FactorSpec = FactorSpec {
    name: "alpha101.alpha046",
    warmup_days: 20,
    required_columns: &[PanelColumn::Close],
    compute: alpha046,
    check: None,
};

pub const ALPHA047: FactorSpec = FactorSpec {
    name: "alpha101.alpha047",
    warmup_days: 19,
    required_columns: &[
        PanelColumn::Close,
        PanelColumn::Volume,
        PanelColumn::High,
        PanelColumn::Vwap,
    ],
    compute: alpha047,
    check: None,
};

pub const ALPHA048: FactorSpec = FactorSpec {
    name: "alpha101.alpha048",
    warmup_days: 251,
    required_columns: &[PanelColumn::Close, PanelColumn::IndustryL2],
    compute: alpha048,
    check: None,
};

pub const ALPHA049: FactorSpec = FactorSpec {
    name: "alpha101.alpha049",
    warmup_days: 20,
    required_columns: &[PanelColumn::Close],
    compute: alpha049,
    check: None,
};

pub const ALPHA050: FactorSpec = FactorSpec {
    name: "alpha101.alpha050",
    warmup_days: 8,
    required_columns: &[PanelColumn::Volume, PanelColumn::Vwap],
    compute: alpha050,
    check: None,
};

/// 相关系数因子必须落在 [-1, 1]；越界说明算子或输入有误，拒绝出报告。
fn check_correlation_range(frame: &DataFrame) -> PolarsResult<()> {
    polars_ensure!(
        frame
            .column("value")?
            .f64()?
            .iter()
            .flatten()
            .all(|value| value.is_finite() && value.abs() <= 1.0 + 1e-8),
        InvalidOperation: "correlation factor outside [-1, 1]; refusing to report invalid results"
    );
    Ok(())
}
