//! 因子模块：因子实现与查找表。
//! 因子查找表把名字映射到计算函数、所需面板列与可选校验。
//! 因子数量少时用 match 保持接口最小；扩展到插件式注册前先证明有第二个实现。

pub mod alpha101;
mod compute;
pub mod operators;
pub mod store;
pub use compute::FactorPanel;

use std::collections::HashSet;

use anyhow::{Context, Result, ensure};
use polars::prelude::*;

use crate::data::schema::PanelColumn;

use self::alpha101::*;

pub struct FactorSpec {
    pub name: &'static str,
    /// 信号日前需要的交易日数，包含嵌套窗口、滞后和 returns 首日空值。
    pub warmup_days: usize,
    /// 计算所需的面板列；缺列时运行入口直接报错，避免 schema 漂移。
    pub required_columns: &'static [PanelColumn],
    pub compute: fn(LazyFrame) -> PolarsResult<LazyFrame>,
    /// 批次已按证券、日期排序时使用的入口，避免每个因子重复排序。
    pub compute_presorted: fn(LazyFrame) -> PolarsResult<LazyFrame>,
    /// 对 signal_date/symbol_id/market/value 四列结果的可选校验。
    pub check: Option<fn(&DataFrame) -> PolarsResult<()>>,
}

impl FactorSpec {
    pub fn validate_warmup(&self, available: usize) -> Result<()> {
        ensure!(
            available >= self.warmup_days,
            "factor {} requires {} warmup trading days before start, got {}; increase warmup_months",
            self.name,
            self.warmup_days,
            available
        );
        Ok(())
    }
}

/// 代码内维护的因子集合；配置只负责选择组名，不重复定义成员。
pub struct FactorGroup {
    pub name: &'static str,
    pub factors: &'static [&'static str],
}

const FACTOR_NAMES: &[&str] = &[
    "alpha001", "alpha002", "alpha003", "alpha004", "alpha005", "alpha006", "alpha007", "alpha008",
    "alpha009", "alpha010", "alpha011", "alpha012", "alpha013", "alpha014", "alpha015", "alpha016",
    "alpha017", "alpha018", "alpha019", "alpha020", "alpha021", "alpha022", "alpha023", "alpha024",
    "alpha025", "alpha026", "alpha027", "alpha028", "alpha029", "alpha030", "alpha031", "alpha032",
    "alpha033", "alpha034", "alpha035", "alpha036", "alpha037", "alpha038", "alpha039", "alpha040",
    "alpha041", "alpha042", "alpha043", "alpha044", "alpha045", "alpha046", "alpha047", "alpha048",
    "alpha049", "alpha050",
];

pub const GROUPS: &[FactorGroup] = &[FactorGroup {
    name: "alpha101",
    factors: FACTOR_NAMES,
}];

/// 已解析的因子选择；批处理按这里的顺序执行。
pub struct ResolvedSelection {
    /// 实际生效的组名；显式因子列表或全量选择时为 None。
    pub group: Option<String>,
    /// 默认输出目录和批次摘要使用的标签：组名、all 或 custom_因子列表。
    pub label: String,
    pub factors: Vec<&'static FactorSpec>,
}

impl ResolvedSelection {
    pub fn required_columns(&self) -> Vec<PanelColumn> {
        let mut required_columns = Vec::new();
        for spec in &self.factors {
            for &column in spec.required_columns {
                if !required_columns.contains(&column) {
                    required_columns.push(column);
                }
            }
        }
        required_columns
    }

    /// 单因子且显式指定时保留旧的平铺输出目录；组和批量选择使用子目录。
    pub fn uses_batch_layout(&self) -> bool {
        self.group.is_some() || self.factors.len() > 1
    }

    pub fn factor_names(&self) -> Vec<&'static str> {
        self.factors.iter().map(|spec| spec.name).collect()
    }
}

/// 解析选择：显式因子优先；否则 group；两者都没有时运行全部已注册因子。
pub fn resolve(group: Option<&str>, factors: &[String]) -> Result<ResolvedSelection> {
    let explicit = factors
        .iter()
        .map(|factor| factor.trim().to_owned())
        .collect::<Vec<_>>();
    ensure!(
        explicit.iter().all(|factor| !factor.is_empty()),
        "factor names must not be empty"
    );
    if !explicit.is_empty() {
        let mut seen = HashSet::new();
        let mut specs = Vec::new();
        for name in &explicit {
            if !seen.insert(name.as_str()) {
                continue;
            }
            let spec = lookup(name).with_context(|| {
                format!("unknown factor: {name} (available: {})", names().join(", "))
            })?;
            specs.push(spec);
        }
        return Ok(ResolvedSelection {
            group: None,
            label: format!(
                "custom_{}",
                specs
                    .iter()
                    .map(|spec| spec.name)
                    .collect::<Vec<_>>()
                    .join("_")
            ),
            factors: specs,
        });
    }
    if let Some(group) = group {
        let group = group.trim();
        ensure!(!group.is_empty(), "factor_group must not be empty");
        let entry = GROUPS
            .iter()
            .find(|entry| entry.name == group)
            .with_context(|| {
                format!(
                    "unknown factor_group: {group} (available: {})",
                    group_names().join(", ")
                )
            })?;
        let mut seen = HashSet::new();
        let mut specs = Vec::new();
        for name in entry.factors {
            if !seen.insert(*name) {
                continue;
            }
            let spec = lookup(name).with_context(|| {
                format!("factor_group {group} references unknown factor: {name}")
            })?;
            specs.push(spec);
        }
        ensure!(!specs.is_empty(), "factor_group {group} is empty");
        return Ok(ResolvedSelection {
            group: Some(group.to_owned()),
            label: group.to_owned(),
            factors: specs,
        });
    }
    let specs = FACTOR_NAMES
        .iter()
        .map(|name| lookup(name).expect("registered factor must resolve"))
        .collect::<Vec<_>>();
    ensure!(!specs.is_empty(), "no factors are registered");
    Ok(ResolvedSelection {
        group: None,
        label: "all".to_owned(),
        factors: specs,
    })
}

pub fn group_names() -> Vec<&'static str> {
    GROUPS.iter().map(|group| group.name).collect()
}

pub const ALPHA001: FactorSpec = FactorSpec {
    name: "alpha001",
    warmup_days: 24,
    required_columns: &[PanelColumn::Close, PanelColumn::Returns],
    compute: alpha001,
    compute_presorted: alpha001_sorted,
    check: None,
};

pub const ALPHA002: FactorSpec = FactorSpec {
    name: "alpha002",
    warmup_days: 7,
    required_columns: &[PanelColumn::Open, PanelColumn::Close, PanelColumn::Volume],
    compute: alpha002,
    compute_presorted: alpha002_sorted,
    check: Some(check_correlation_range),
};

pub const ALPHA003: FactorSpec = FactorSpec {
    name: "alpha003",
    warmup_days: 9,
    required_columns: &[PanelColumn::Open, PanelColumn::Volume],
    compute: alpha003,
    compute_presorted: alpha003_sorted,
    check: Some(check_correlation_range),
};

pub const ALPHA004: FactorSpec = FactorSpec {
    name: "alpha004",
    warmup_days: 8,
    required_columns: &[PanelColumn::Low],
    compute: alpha004,
    compute_presorted: alpha004_sorted,
    check: None,
};

pub const ALPHA005: FactorSpec = FactorSpec {
    name: "alpha005",
    warmup_days: 9,
    required_columns: &[PanelColumn::Open, PanelColumn::Close, PanelColumn::Vwap],
    compute: alpha005,
    compute_presorted: alpha005_sorted,
    check: None,
};

pub const ALPHA006: FactorSpec = FactorSpec {
    name: "alpha006",
    warmup_days: 9,
    required_columns: &[PanelColumn::Open, PanelColumn::Volume],
    compute: alpha006,
    compute_presorted: alpha006_sorted,
    check: Some(check_correlation_range),
};

pub const ALPHA007: FactorSpec = FactorSpec {
    name: "alpha007",
    warmup_days: 66,
    required_columns: &[PanelColumn::Volume, PanelColumn::Close],
    compute: alpha007,
    compute_presorted: alpha007_sorted,
    check: None,
};

pub const ALPHA008: FactorSpec = FactorSpec {
    name: "alpha008",
    warmup_days: 15,
    required_columns: &[PanelColumn::Open, PanelColumn::Returns],
    compute: alpha008,
    compute_presorted: alpha008_sorted,
    check: None,
};

pub const ALPHA009: FactorSpec = FactorSpec {
    name: "alpha009",
    warmup_days: 5,
    required_columns: &[PanelColumn::Close],
    compute: alpha009,
    compute_presorted: alpha009_sorted,
    check: None,
};

pub const ALPHA010: FactorSpec = FactorSpec {
    name: "alpha010",
    warmup_days: 4,
    required_columns: &[PanelColumn::Close],
    compute: alpha010,
    compute_presorted: alpha010_sorted,
    check: None,
};

pub const ALPHA011: FactorSpec = FactorSpec {
    name: "alpha011",
    warmup_days: 3,
    required_columns: &[PanelColumn::Vwap, PanelColumn::Close, PanelColumn::Volume],
    compute: alpha011,
    compute_presorted: alpha011_sorted,
    check: None,
};

pub const ALPHA012: FactorSpec = FactorSpec {
    name: "alpha012",
    warmup_days: 1,
    required_columns: &[PanelColumn::Volume, PanelColumn::Close],
    compute: alpha012,
    compute_presorted: alpha012_sorted,
    check: None,
};

pub const ALPHA013: FactorSpec = FactorSpec {
    name: "alpha013",
    warmup_days: 4,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha013,
    compute_presorted: alpha013_sorted,
    check: None,
};

pub const ALPHA014: FactorSpec = FactorSpec {
    name: "alpha014",
    warmup_days: 9,
    required_columns: &[PanelColumn::Returns, PanelColumn::Open, PanelColumn::Volume],
    compute: alpha014,
    compute_presorted: alpha014_sorted,
    check: None,
};

pub const ALPHA015: FactorSpec = FactorSpec {
    name: "alpha015",
    warmup_days: 4,
    required_columns: &[PanelColumn::High, PanelColumn::Volume],
    compute: alpha015,
    compute_presorted: alpha015_sorted,
    check: None,
};

pub const ALPHA016: FactorSpec = FactorSpec {
    name: "alpha016",
    warmup_days: 4,
    required_columns: &[PanelColumn::High, PanelColumn::Volume],
    compute: alpha016,
    compute_presorted: alpha016_sorted,
    check: None,
};

pub const ALPHA017: FactorSpec = FactorSpec {
    name: "alpha017",
    warmup_days: 23,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha017,
    compute_presorted: alpha017_sorted,
    check: None,
};

pub const ALPHA018: FactorSpec = FactorSpec {
    name: "alpha018",
    warmup_days: 9,
    required_columns: &[PanelColumn::Close, PanelColumn::Open],
    compute: alpha018,
    compute_presorted: alpha018_sorted,
    check: None,
};

pub const ALPHA019: FactorSpec = FactorSpec {
    name: "alpha019",
    warmup_days: 250,
    required_columns: &[PanelColumn::Close, PanelColumn::Returns],
    compute: alpha019,
    compute_presorted: alpha019_sorted,
    check: None,
};

pub const ALPHA020: FactorSpec = FactorSpec {
    name: "alpha020",
    warmup_days: 1,
    required_columns: &[
        PanelColumn::Open,
        PanelColumn::High,
        PanelColumn::Close,
        PanelColumn::Low,
    ],
    compute: alpha020,
    compute_presorted: alpha020_sorted,
    check: None,
};

pub const ALPHA021: FactorSpec = FactorSpec {
    name: "alpha021",
    warmup_days: 19,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha021,
    compute_presorted: alpha021_sorted,
    check: None,
};

pub const ALPHA022: FactorSpec = FactorSpec {
    name: "alpha022",
    warmup_days: 19,
    required_columns: &[PanelColumn::High, PanelColumn::Volume, PanelColumn::Close],
    compute: alpha022,
    compute_presorted: alpha022_sorted,
    check: None,
};

pub const ALPHA023: FactorSpec = FactorSpec {
    name: "alpha023",
    warmup_days: 19,
    required_columns: &[PanelColumn::High],
    compute: alpha023,
    compute_presorted: alpha023_sorted,
    check: None,
};

pub const ALPHA024: FactorSpec = FactorSpec {
    name: "alpha024",
    warmup_days: 199,
    required_columns: &[PanelColumn::Close],
    compute: alpha024,
    compute_presorted: alpha024_sorted,
    check: None,
};

pub const ALPHA025: FactorSpec = FactorSpec {
    name: "alpha025",
    warmup_days: 19,
    required_columns: &[
        PanelColumn::Returns,
        PanelColumn::Volume,
        PanelColumn::Vwap,
        PanelColumn::High,
        PanelColumn::Close,
    ],
    compute: alpha025,
    compute_presorted: alpha025_sorted,
    check: None,
};

pub const ALPHA026: FactorSpec = FactorSpec {
    name: "alpha026",
    warmup_days: 10,
    required_columns: &[PanelColumn::Volume, PanelColumn::High],
    compute: alpha026,
    compute_presorted: alpha026_sorted,
    check: None,
};

pub const ALPHA027: FactorSpec = FactorSpec {
    name: "alpha027",
    warmup_days: 6,
    required_columns: &[PanelColumn::Volume, PanelColumn::Vwap],
    compute: alpha027,
    compute_presorted: alpha027_sorted,
    check: None,
};

pub const ALPHA028: FactorSpec = FactorSpec {
    name: "alpha028",
    warmup_days: 23,
    required_columns: &[
        PanelColumn::Volume,
        PanelColumn::Low,
        PanelColumn::High,
        PanelColumn::Close,
    ],
    compute: alpha028,
    compute_presorted: alpha028_sorted,
    check: None,
};

pub const ALPHA029: FactorSpec = FactorSpec {
    name: "alpha029",
    warmup_days: 11,
    required_columns: &[PanelColumn::Close, PanelColumn::Returns],
    compute: alpha029,
    compute_presorted: alpha029_sorted,
    check: None,
};

pub const ALPHA030: FactorSpec = FactorSpec {
    name: "alpha030",
    warmup_days: 19,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha030,
    compute_presorted: alpha030_sorted,
    check: None,
};

pub const ALPHA031: FactorSpec = FactorSpec {
    name: "alpha031",
    warmup_days: 30,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume, PanelColumn::Low],
    compute: alpha031,
    compute_presorted: alpha031_sorted,
    check: None,
};

pub const ALPHA032: FactorSpec = FactorSpec {
    name: "alpha032",
    warmup_days: 234,
    required_columns: &[PanelColumn::Close, PanelColumn::Vwap],
    compute: alpha032,
    compute_presorted: alpha032_sorted,
    check: None,
};

pub const ALPHA033: FactorSpec = FactorSpec {
    name: "alpha033",
    warmup_days: 0,
    required_columns: &[PanelColumn::Open, PanelColumn::Close],
    compute: alpha033,
    compute_presorted: alpha033_sorted,
    check: None,
};

pub const ALPHA034: FactorSpec = FactorSpec {
    name: "alpha034",
    warmup_days: 5,
    required_columns: &[PanelColumn::Returns, PanelColumn::Close],
    compute: alpha034,
    compute_presorted: alpha034_sorted,
    check: None,
};

pub const ALPHA035: FactorSpec = FactorSpec {
    name: "alpha035",
    warmup_days: 32,
    required_columns: &[
        PanelColumn::Volume,
        PanelColumn::Close,
        PanelColumn::High,
        PanelColumn::Low,
        PanelColumn::Returns,
    ],
    compute: alpha035,
    compute_presorted: alpha035_sorted,
    check: None,
};

pub const ALPHA036: FactorSpec = FactorSpec {
    name: "alpha036",
    warmup_days: 199,
    required_columns: &[
        PanelColumn::Close,
        PanelColumn::Open,
        PanelColumn::Volume,
        PanelColumn::Returns,
        PanelColumn::Vwap,
    ],
    compute: alpha036,
    compute_presorted: alpha036_sorted,
    check: None,
};

pub const ALPHA037: FactorSpec = FactorSpec {
    name: "alpha037",
    warmup_days: 200,
    required_columns: &[PanelColumn::Open, PanelColumn::Close],
    compute: alpha037,
    compute_presorted: alpha037_sorted,
    check: None,
};

pub const ALPHA038: FactorSpec = FactorSpec {
    name: "alpha038",
    warmup_days: 9,
    required_columns: &[PanelColumn::Close, PanelColumn::Open],
    compute: alpha038,
    compute_presorted: alpha038_sorted,
    check: None,
};

pub const ALPHA039: FactorSpec = FactorSpec {
    name: "alpha039",
    warmup_days: 250,
    required_columns: &[
        PanelColumn::Close,
        PanelColumn::Volume,
        PanelColumn::Returns,
    ],
    compute: alpha039,
    compute_presorted: alpha039_sorted,
    check: None,
};

pub const ALPHA040: FactorSpec = FactorSpec {
    name: "alpha040",
    warmup_days: 9,
    required_columns: &[PanelColumn::High, PanelColumn::Volume],
    compute: alpha040,
    compute_presorted: alpha040_sorted,
    check: None,
};

pub const ALPHA041: FactorSpec = FactorSpec {
    name: "alpha041",
    warmup_days: 0,
    required_columns: &[PanelColumn::High, PanelColumn::Low, PanelColumn::Vwap],
    compute: alpha041,
    compute_presorted: alpha041_sorted,
    check: None,
};

pub const ALPHA042: FactorSpec = FactorSpec {
    name: "alpha042",
    warmup_days: 0,
    required_columns: &[PanelColumn::Vwap, PanelColumn::Close],
    compute: alpha042,
    compute_presorted: alpha042_sorted,
    check: None,
};

pub const ALPHA043: FactorSpec = FactorSpec {
    name: "alpha043",
    warmup_days: 38,
    required_columns: &[PanelColumn::Volume, PanelColumn::Close],
    compute: alpha043,
    compute_presorted: alpha043_sorted,
    check: None,
};

pub const ALPHA044: FactorSpec = FactorSpec {
    name: "alpha044",
    warmup_days: 4,
    required_columns: &[PanelColumn::High, PanelColumn::Volume],
    compute: alpha044,
    compute_presorted: alpha044_sorted,
    check: None,
};

pub const ALPHA045: FactorSpec = FactorSpec {
    name: "alpha045",
    warmup_days: 24,
    required_columns: &[PanelColumn::Close, PanelColumn::Volume],
    compute: alpha045,
    compute_presorted: alpha045_sorted,
    check: None,
};

pub const ALPHA046: FactorSpec = FactorSpec {
    name: "alpha046",
    warmup_days: 20,
    required_columns: &[PanelColumn::Close],
    compute: alpha046,
    compute_presorted: alpha046_sorted,
    check: None,
};

pub const ALPHA047: FactorSpec = FactorSpec {
    name: "alpha047",
    warmup_days: 19,
    required_columns: &[
        PanelColumn::Close,
        PanelColumn::Volume,
        PanelColumn::High,
        PanelColumn::Vwap,
    ],
    compute: alpha047,
    compute_presorted: alpha047_sorted,
    check: None,
};

pub const ALPHA048: FactorSpec = FactorSpec {
    name: "alpha048",
    warmup_days: 251,
    required_columns: &[PanelColumn::Close, PanelColumn::IndustryL2],
    compute: alpha048,
    compute_presorted: alpha048_sorted,
    check: None,
};

pub const ALPHA049: FactorSpec = FactorSpec {
    name: "alpha049",
    warmup_days: 20,
    required_columns: &[PanelColumn::Close],
    compute: alpha049,
    compute_presorted: alpha049_sorted,
    check: None,
};

pub const ALPHA050: FactorSpec = FactorSpec {
    name: "alpha050",
    warmup_days: 8,
    required_columns: &[PanelColumn::Volume, PanelColumn::Vwap],
    compute: alpha050,
    compute_presorted: alpha050_sorted,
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
        "alpha021" => Some(&ALPHA021),
        "alpha022" => Some(&ALPHA022),
        "alpha023" => Some(&ALPHA023),
        "alpha024" => Some(&ALPHA024),
        "alpha025" => Some(&ALPHA025),
        "alpha026" => Some(&ALPHA026),
        "alpha027" => Some(&ALPHA027),
        "alpha028" => Some(&ALPHA028),
        "alpha029" => Some(&ALPHA029),
        "alpha030" => Some(&ALPHA030),
        "alpha031" => Some(&ALPHA031),
        "alpha032" => Some(&ALPHA032),
        "alpha033" => Some(&ALPHA033),
        "alpha034" => Some(&ALPHA034),
        "alpha035" => Some(&ALPHA035),
        "alpha036" => Some(&ALPHA036),
        "alpha037" => Some(&ALPHA037),
        "alpha038" => Some(&ALPHA038),
        "alpha039" => Some(&ALPHA039),
        "alpha040" => Some(&ALPHA040),
        "alpha041" => Some(&ALPHA041),
        "alpha042" => Some(&ALPHA042),
        "alpha043" => Some(&ALPHA043),
        "alpha044" => Some(&ALPHA044),
        "alpha045" => Some(&ALPHA045),
        "alpha046" => Some(&ALPHA046),
        "alpha047" => Some(&ALPHA047),
        "alpha048" => Some(&ALPHA048),
        "alpha049" => Some(&ALPHA049),
        "alpha050" => Some(&ALPHA050),
        _ => None,
    }
}

pub fn names() -> &'static [&'static str] {
    FACTOR_NAMES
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
    use std::collections::HashSet;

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

    #[test]
    fn groups_cover_every_registered_factor() {
        let mut covered = HashSet::new();
        for group in GROUPS {
            assert!(!group.name.is_empty());
            assert!(!group.factors.is_empty(), "group {} is empty", group.name);
            let mut seen = HashSet::new();
            for name in group.factors {
                assert!(lookup(name).is_some(), "unknown factor in group: {name}");
                assert!(seen.insert(*name), "duplicate factor in group: {name}");
                covered.insert(*name);
            }
        }
        for name in names() {
            assert!(covered.contains(name), "factor {name} belongs to no group");
        }
    }

    #[test]
    fn selection_prefers_explicit_factors_over_group() {
        let all = resolve(None, &[]).unwrap();
        assert_eq!(all.label, "all");
        assert_eq!(all.factor_names(), names().to_vec());
        assert!(all.uses_batch_layout());

        let group = resolve(Some("alpha101"), &[]).unwrap();
        assert_eq!(group.label, "alpha101");
        assert_eq!(group.group.as_deref(), Some("alpha101"));
        assert_eq!(group.factor_names(), names().to_vec());

        let explicit = resolve(
            Some("alpha101"),
            &[
                "alpha003".to_owned(),
                " alpha003 ".to_owned(),
                "alpha005".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(explicit.label, "custom_alpha003_alpha005");
        assert!(explicit.group.is_none());
        assert_eq!(explicit.factor_names(), ["alpha003", "alpha005"]);
    }

    #[test]
    fn selection_rejects_unknown_group_and_factor() {
        for result in [
            resolve(Some("alpha999"), &[]),
            resolve(None, &["alpha999".to_owned()]),
            resolve(None, &["".to_owned()]),
            resolve(Some("  "), &[]),
        ] {
            assert!(result.is_err());
        }
    }
}
