//! 因子模块：因子实现与查找表。
//! 因子查找表把名字映射到计算函数、所需面板列与可选校验。
//! 因子数量少时用 match 保持接口最小；扩展到插件式注册前先证明有第二个实现。

pub mod alpha101;

use polars::prelude::*;

use crate::data::schema::PanelColumn;

use self::alpha101::{
    alpha001, alpha002, alpha003, alpha004, alpha005, alpha006, alpha007, alpha008, alpha009,
    alpha010, alpha011, alpha012, alpha013, alpha014, alpha015, alpha016, alpha017, alpha018,
    alpha019, alpha020,
};

pub struct FactorSpec {
    pub name: &'static str,
    /// 计算所需的面板列；缺列时运行入口直接报错，避免 schema 漂移。
    pub required_columns: &'static [PanelColumn],
    pub compute: fn(LazyFrame) -> PolarsResult<LazyFrame>,
    /// 对 signal_date/symbol_id/market/value 四列结果的可选校验。
    pub check: Option<fn(&DataFrame) -> PolarsResult<()>>,
}

pub const ALPHA001: FactorSpec = FactorSpec {
    name: "alpha001",
    required_columns: &[PanelColumn::Close, PanelColumn::Returns],
    compute: alpha001,
    check: None,
};

pub const ALPHA002: FactorSpec = FactorSpec {
    name: "alpha002",
    required_columns: &[PanelColumn::Open, PanelColumn::Close, PanelColumn::Volume],
    compute: alpha002,
    check: Some(check_correlation_range),
};

pub const ALPHA003: FactorSpec = FactorSpec {
    name: "alpha003",
    required_columns: &[PanelColumn::Open, PanelColumn::Volume],
    compute: alpha003,
    check: Some(check_correlation_range),
};

pub const ALPHA004: FactorSpec = FactorSpec {
    name: "alpha004",
    required_columns: &[PanelColumn::Low],
    compute: alpha004,
    check: None,
};

pub const ALPHA005: FactorSpec = FactorSpec {
    name: "alpha005",
    required_columns: &[PanelColumn::Open, PanelColumn::Close, PanelColumn::Vwap],
    compute: alpha005,
    check: None,
};

pub const ALPHA006: FactorSpec = FactorSpec {
    name: "alpha006",
    required_columns: &[PanelColumn::Open, PanelColumn::Volume],
    compute: alpha006,
    check: Some(check_correlation_range),
};

pub const ALPHA007: FactorSpec = FactorSpec {
    name: "alpha007",
    required_columns: &[PanelColumn::Volume, PanelColumn::Close],
    compute: alpha007,
    check: None,
};

pub const ALPHA008: FactorSpec = FactorSpec {
    name: "alpha008",
    required_columns: &[PanelColumn::Open, PanelColumn::Returns],
    compute: alpha008,
    check: None,
};

pub const ALPHA009: FactorSpec = FactorSpec {
    name: "alpha009",
    required_columns: &[PanelColumn::Close],
    compute: alpha009,
    check: None,
};

pub const ALPHA010: FactorSpec = FactorSpec {
    name: "alpha010",
    required_columns: &[PanelColumn::Close],
    compute: alpha010,
    check: None,
};

pub const ALPHA011: FactorSpec = FactorSpec {
    name: "alpha011",
    required_columns: &[PanelColumn::Vwap, PanelColumn::Close, PanelColumn::Volume],
    compute: alpha011,
    check: None,
};

pub const ALPHA012: FactorSpec = FactorSpec {
    name: "alpha012",
    required_columns: &[PanelColumn::Volume, PanelColumn::Close],
    compute: alpha012,
    check: None,
};

pub const ALPHA013: FactorSpec = FactorSpec {
    name: "alpha013",
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha013,
    check: None,
};

pub const ALPHA014: FactorSpec = FactorSpec {
    name: "alpha014",
    required_columns: &[PanelColumn::Returns, PanelColumn::Open, PanelColumn::Volume],
    compute: alpha014,
    check: None,
};

pub const ALPHA015: FactorSpec = FactorSpec {
    name: "alpha015",
    required_columns: &[PanelColumn::High, PanelColumn::Volume],
    compute: alpha015,
    check: None,
};

pub const ALPHA016: FactorSpec = FactorSpec {
    name: "alpha016",
    required_columns: &[PanelColumn::High, PanelColumn::Volume],
    compute: alpha016,
    check: None,
};

pub const ALPHA017: FactorSpec = FactorSpec {
    name: "alpha017",
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha017,
    check: None,
};

pub const ALPHA018: FactorSpec = FactorSpec {
    name: "alpha018",
    required_columns: &[PanelColumn::Close, PanelColumn::Open],
    compute: alpha018,
    check: None,
};

pub const ALPHA019: FactorSpec = FactorSpec {
    name: "alpha019",
    required_columns: &[PanelColumn::Close, PanelColumn::Returns],
    compute: alpha019,
    check: None,
};

pub const ALPHA020: FactorSpec = FactorSpec {
    name: "alpha020",
    required_columns: &[
        PanelColumn::Open,
        PanelColumn::High,
        PanelColumn::Close,
        PanelColumn::Low,
    ],
    compute: alpha020,
    check: None,
};

pub fn lookup(name: &str) -> Option<&'static FactorSpec> {
    match name {
        "alpha001" => Some(&ALPHA001),
        "alpha002" => Some(&ALPHA002),
        "alpha003" => Some(&ALPHA003),
        "alpha004" => Some(&ALPHA004),
        "alpha005" => Some(&ALPHA005),
        "alpha006" => Some(&ALPHA006),
        "alpha007" => Some(&ALPHA007),
        "alpha008" => Some(&ALPHA008),
        "alpha009" => Some(&ALPHA009),
        "alpha010" => Some(&ALPHA010),
        "alpha011" => Some(&ALPHA011),
        "alpha012" => Some(&ALPHA012),
        "alpha013" => Some(&ALPHA013),
        "alpha014" => Some(&ALPHA014),
        "alpha015" => Some(&ALPHA015),
        "alpha016" => Some(&ALPHA016),
        "alpha017" => Some(&ALPHA017),
        "alpha018" => Some(&ALPHA018),
        "alpha019" => Some(&ALPHA019),
        "alpha020" => Some(&ALPHA020),
        _ => None,
    }
}

pub fn names() -> &'static [&'static str] {
    &[
        "alpha001", "alpha002", "alpha003", "alpha004", "alpha005", "alpha006", "alpha007",
        "alpha008", "alpha009", "alpha010", "alpha011", "alpha012", "alpha013", "alpha014",
        "alpha015", "alpha016", "alpha017", "alpha018", "alpha019", "alpha020",
    ]
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_covers_registered_factors() {
        for name in names() {
            assert_eq!(lookup(name).unwrap().name, *name);
        }
        assert!(lookup("alpha999").is_none());
    }

    #[test]
    fn correlation_range_check_rejects_out_of_range_values() -> PolarsResult<()> {
        let frame = df!("value" => [0.5_f64, -1.0])?;
        assert!(check_correlation_range(&frame).is_ok());
        let frame = df!("value" => [1.01_f64])?;
        assert!(check_correlation_range(&frame).is_err());
        let frame = df!("value" => [Some(0.2_f64), None])?;
        assert!(check_correlation_range(&frame).is_ok());
        Ok(())
    }
}
