//! 因子模块：因子实现与查找表。
//! 因子查找表把名字映射到计算函数、所需面板列与可选校验。
//! 因子数量少时用 match 保持接口最小；扩展到插件式注册前先证明有第二个实现。

pub mod alpha101;

use polars::prelude::*;

use crate::data::schema::PanelColumn;

use self::alpha101::{alpha001, alpha003};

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

pub const ALPHA003: FactorSpec = FactorSpec {
    name: "alpha003",
    required_columns: &[PanelColumn::Open, PanelColumn::Volume],
    compute: alpha003,
    check: Some(check_correlation_range),
};

pub fn lookup(name: &str) -> Option<&'static FactorSpec> {
    match name {
        "alpha001" => Some(&ALPHA001),
        "alpha003" => Some(&ALPHA003),
        _ => None,
    }
}

pub fn names() -> &'static [&'static str] {
    &["alpha001", "alpha003"]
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
        InvalidOperation: "alpha003 correlation outside [-1, 1]; refusing to report invalid results"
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
