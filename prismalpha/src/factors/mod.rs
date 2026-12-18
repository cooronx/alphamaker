//! 因子模块：因子实现与查找表。
//! 因子查找表把名字映射到计算函数、所需面板列与可选校验。
//! 注册名统一使用 group.name，因子组从注册名推导。

mod alpha101;
mod compute;
pub mod operators;
pub mod store;
pub use compute::FactorPanel;

use std::collections::HashSet;

use anyhow::{Context, Result, ensure};
use polars::prelude::*;

use crate::data::schema::PanelColumn;

// 保留已有的 factors::ALPHA001 等公开常量。
pub use alpha101::*;

pub struct FactorSpec {
    pub name: &'static str,
    /// 信号日前需要的交易日数，包含嵌套窗口、滞后和 returns 首日空值。
    pub warmup_days: usize,
    /// 计算所需的面板列；缺列时运行入口直接报错，避免 schema 漂移。
    pub required_columns: &'static [PanelColumn],
    // 公式仅由 FactorPanel 在已排序的面板上调用。
    compute: fn(LazyFrame) -> PolarsResult<LazyFrame>,
    /// 对 signal_date/symbol_id/market/value 四列结果的可选校验。
    pub check: Option<fn(&DataFrame) -> PolarsResult<()>>,
}

impl FactorSpec {
    pub fn group(&self) -> &'static str {
        self.name
            .split_once('.')
            .expect("registered factor must be group.name")
            .0
    }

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

fn registered() -> impl Iterator<Item = &'static FactorSpec> {
    [alpha101::FACTORS].into_iter().flatten().copied()
}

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
        let names = specs.iter().map(|spec| spec.name).collect::<Vec<_>>();
        let mut label = format!("custom_{}", names.join("_"));
        // 为日期和中性化后缀留出空间，避免超过单个目录名的 255 字节限制。
        if label.len() > 190 {
            use std::hash::{DefaultHasher, Hash, Hasher};
            let mut hash = DefaultHasher::new();
            names.hash(&mut hash);
            label = format!("custom_{}_{:016x}", names.len(), hash.finish());
        }
        return Ok(ResolvedSelection {
            group: None,
            label,
            factors: specs,
        });
    }
    if let Some(group) = group {
        let group = group.trim();
        ensure!(!group.is_empty(), "factor_group must not be empty");
        let specs: Vec<_> = registered().filter(|spec| spec.group() == group).collect();
        ensure!(
            !specs.is_empty(),
            "unknown factor_group: {group} (available: {})",
            group_names().join(", ")
        );
        return Ok(ResolvedSelection {
            group: Some(group.to_owned()),
            label: group.to_owned(),
            factors: specs,
        });
    }
    let specs: Vec<_> = registered().collect();
    ensure!(!specs.is_empty(), "no factors are registered");
    Ok(ResolvedSelection {
        group: None,
        label: "all".to_owned(),
        factors: specs,
    })
}

pub fn group_names() -> Vec<&'static str> {
    let mut groups = Vec::new();
    for spec in registered() {
        if !groups.contains(&spec.group()) {
            groups.push(spec.group());
        }
    }
    groups
}

pub fn lookup(name: &str) -> Option<&'static FactorSpec> {
    registered().find(|spec| spec.name == name)
}

pub fn names() -> Vec<&'static str> {
    registered().map(|spec| spec.name).collect()
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;

    #[test]
    fn lookup_covers_registered_factors() {
        for name in names() {
            assert_eq!(lookup(name).unwrap().name, name);
        }
        assert!(lookup("alpha999").is_none());
    }

    #[test]
    fn registered_names_are_unique_and_qualified() {
        let mut seen = HashSet::new();
        for spec in registered() {
            assert!(seen.insert(spec.name), "duplicate factor {}", spec.name);
            assert_eq!(spec.name.split('.').count(), 2);
            assert!(spec.name.split('.').all(|part| {
                !part.is_empty()
                    && part
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
            }));
        }
    }

    #[test]
    fn selection_prefers_explicit_factors_over_group() {
        let all = resolve(None, &[]).unwrap();
        assert_eq!(all.label, "all");
        assert_eq!(all.factor_names(), names());
        assert!(all.uses_batch_layout());

        let explicit_all = names().into_iter().map(String::from).collect::<Vec<_>>();
        assert!(resolve(None, &explicit_all).unwrap().label.len() <= 190);

        let group = resolve(Some("alpha101"), &[]).unwrap();
        assert_eq!(group.label, "alpha101");
        assert_eq!(group.group.as_deref(), Some("alpha101"));
        assert_eq!(
            group.factor_names(),
            alpha101::FACTORS
                .iter()
                .map(|spec| spec.name)
                .collect::<Vec<_>>()
        );

        let explicit = resolve(
            Some("alpha101"),
            &[
                "alpha101.alpha003".to_owned(),
                " alpha101.alpha003 ".to_owned(),
                "alpha101.alpha005".to_owned(),
            ],
        )
        .unwrap();
        assert_eq!(explicit.label, "custom_alpha101.alpha003_alpha101.alpha005");
        assert!(explicit.group.is_none());
        assert_eq!(
            explicit.factor_names(),
            ["alpha101.alpha003", "alpha101.alpha005"]
        );
    }

    #[test]
    fn selection_rejects_unknown_group_and_factor() {
        for result in [
            resolve(Some("alpha999"), &[]),
            resolve(None, &["alpha999".to_owned()]),
            resolve(None, &["alpha001".to_owned()]),
            resolve(None, &["alpha191.alpha001".to_owned()]),
            resolve(None, &["".to_owned()]),
            resolve(Some("  "), &[]),
        ] {
            assert!(result.is_err());
        }
    }
}
