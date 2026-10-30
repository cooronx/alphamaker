//! 标准面板的列定义与校验。
//!
//! 因子、标签和组合都通过这里引用列名与类型，避免字符串散落在多个模块。

use polars::prelude::*;

/// 面板列。`required` 表示面板构建器必须产出；`ExcludedSt` 在 ST 屏蔽阶段补齐。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelColumn {
    Date,
    SymbolId,
    Market,
    InstrumentType,

    Open,
    High,
    Low,
    Close,
    Volume,
    Amount,
    Vwap,
    Returns,

    AdjustedOpen,
    AdjustedClose,
    ExecutionOpen,
    CanBuy,
    CanSell,

    MarketCap,
    IndustryL1,
    IndustryL2,
    IndustryL3,
    ExcludedSt,
}

#[derive(Debug, Clone)]
pub struct ColumnSpec {
    pub name: &'static str,
    pub dtype: DataType,
    pub nullable: bool,
    /// 当前面板构建器必须产出该列。
    pub required: bool,
}

impl PanelColumn {
    pub const ALL: &'static [PanelColumn] = &[
        Self::Date,
        Self::SymbolId,
        Self::Market,
        Self::InstrumentType,
        Self::Open,
        Self::High,
        Self::Low,
        Self::Close,
        Self::Volume,
        Self::Amount,
        Self::Vwap,
        Self::Returns,
        Self::AdjustedOpen,
        Self::AdjustedClose,
        Self::ExecutionOpen,
        Self::CanBuy,
        Self::CanSell,
        Self::MarketCap,
        Self::IndustryL1,
        Self::IndustryL2,
        Self::IndustryL3,
        Self::ExcludedSt,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Date => "date",
            Self::SymbolId => "symbol_id",
            Self::Market => "market",
            Self::InstrumentType => "instrument_type",
            Self::Open => "open",
            Self::High => "high",
            Self::Low => "low",
            Self::Close => "close",
            Self::Volume => "volume",
            Self::Amount => "amount",
            Self::Vwap => "vwap",
            Self::Returns => "returns",
            Self::AdjustedOpen => "adjusted_open",
            Self::AdjustedClose => "adjusted_close",
            Self::ExecutionOpen => "execution_open",
            Self::CanBuy => "can_buy",
            Self::CanSell => "can_sell",
            Self::MarketCap => "market_cap",
            Self::IndustryL1 => "industry_l1",
            Self::IndustryL2 => "industry_l2",
            Self::IndustryL3 => "industry_l3",
            Self::ExcludedSt => "excluded_st",
        }
    }

    pub const fn spec(self) -> ColumnSpec {
        let (dtype, nullable, required) = match self {
            Self::Date => (DataType::Date, false, true),
            Self::SymbolId | Self::Market => (DataType::String, false, true),
            Self::InstrumentType => (DataType::UInt32, false, true),
            Self::Open
            | Self::High
            | Self::Low
            | Self::Close
            | Self::Volume
            | Self::Amount
            | Self::Vwap
            | Self::Returns
            | Self::AdjustedOpen
            | Self::AdjustedClose
            | Self::ExecutionOpen
            | Self::MarketCap => (DataType::Float64, true, true),
            Self::CanBuy | Self::CanSell => (DataType::Boolean, false, true),
            Self::IndustryL1 | Self::IndustryL2 | Self::IndustryL3 => {
                (DataType::String, true, true)
            }
            Self::ExcludedSt => (DataType::Boolean, false, false),
        };
        ColumnSpec {
            name: self.name(),
            dtype,
            nullable,
            required,
        }
    }
}

/// 因子输入列；ST 屏蔽统一使用这份清单，避免和因子注册表各维护一份。
pub const MASKABLE_FACTOR_INPUTS: &[PanelColumn] = &[
    PanelColumn::Open,
    PanelColumn::High,
    PanelColumn::Low,
    PanelColumn::Close,
    PanelColumn::Volume,
    PanelColumn::Amount,
    PanelColumn::Vwap,
    PanelColumn::Returns,
    PanelColumn::MarketCap,
    PanelColumn::IndustryL1,
    PanelColumn::IndustryL2,
    PanelColumn::IndustryL3,
];

/// 校验当前面板必须具备的列；可选列存在时也校验类型与可空性。
pub fn validate(frame: &DataFrame) -> PolarsResult<()> {
    for &column in PanelColumn::ALL {
        let spec = column.spec();
        if !spec.required && frame.column(spec.name).is_err() {
            continue;
        }
        check_column(frame, column)?;
    }
    Ok(())
}

/// 校验因子要求的一列；不要求该列属于当前面板的必需列。
pub fn ensure_column(frame: &DataFrame, column: PanelColumn) -> PolarsResult<()> {
    check_column(frame, column)
}

fn check_column(frame: &DataFrame, column: PanelColumn) -> PolarsResult<()> {
    let spec = column.spec();
    let actual = frame.column(spec.name)?;
    polars_ensure!(
        actual.dtype() == &spec.dtype,
        SchemaMismatch: "panel.{} must be {:?}, got {:?}",
        spec.name,
        spec.dtype,
        actual.dtype()
    );
    polars_ensure!(
        spec.nullable || actual.null_count() == 0,
        InvalidOperation: "panel.{} must not contain nulls",
        spec.name
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::NaiveDate;
    use polars::prelude::*;

    use super::*;

    fn valid_panel() -> PolarsResult<DataFrame> {
        df!(
            "date" => [NaiveDate::from_ymd_opt(2025, 1, 2).unwrap()],
            "symbol_id" => ["000001"],
            "market" => ["XSHE"],
            "instrument_type" => [1u32],
            "open" => [Some(10.0)],
            "high" => [Some(10.0)],
            "low" => [Some(10.0)],
            "close" => [Some(10.0)],
            "volume" => [Some(100.0)],
            "amount" => [Some(1000.0)],
            "vwap" => [Some(10.0)],
            "adjusted_open" => [Some(10.0)],
            "adjusted_close" => [Some(10.0)],
            "execution_open" => [Some(10.0)],
            "can_buy" => [true],
            "can_sell" => [true],
            "returns" => [Some(0.0)],
            "market_cap" => [Some(1_000_000.0)],
            "industry_l1" => [Some("银行")],
            "industry_l2" => [Some("银行")],
            "industry_l3" => [Some("国有银行")],
        )
    }

    #[test]
    fn current_panel_schema_is_valid() -> PolarsResult<()> {
        validate(&valid_panel()?)?;
        Ok(())
    }

    #[test]
    fn schema_rejects_wrong_dtype_and_required_null() -> PolarsResult<()> {
        let mut wrong_type = valid_panel()?;
        let wrong_type =
            wrong_type.with_column(Series::new("instrument_type".into(), [1i32]).into())?;
        assert!(validate(wrong_type).is_err());

        let mut null_key = valid_panel()?;
        let null_key =
            null_key.with_column(Series::new("symbol_id".into(), [None::<&str>]).into())?;
        assert!(validate(null_key).is_err());
        Ok(())
    }
}
