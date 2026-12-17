use polars::prelude::*;

use super::FactorBacktestInput;

impl FactorBacktestInput {
    /// 校验类型、必填值、唯一键、有限数值及收益区间；不排序、不填充、不删行。
    pub fn validate(&self) -> PolarsResult<()> {
        polars_ensure!(
            (2..=u32::MAX as usize).contains(&self.quantiles),
            InvalidOperation: "quantiles must be in 2..=u32::MAX"
        );
        let keys = ["signal_date", "symbol_id", "market"];
        validate_table(
            "factor_values",
            &self.factor_values,
            &[("value", DataType::Float64, true)],
            &keys,
        )?;
        validate_table(
            "forward_returns",
            &self.forward_returns,
            &[
                ("horizon", DataType::UInt32, false),
                ("entry_date", DataType::Date, false),
                ("exit_date", DataType::Date, false),
                ("return", DataType::Float64, true),
            ],
            &["signal_date", "symbol_id", "market", "horizon"],
        )?;
        validate_table("universe", &self.universe, &[], &keys)?;

        let returns = &self.forward_returns;
        polars_ensure!(
            returns.column("horizon")?.u32()?.into_no_null_iter().all(|h| h > 0),
            InvalidOperation: "forward_returns.horizon must be positive"
        );
        let signals = returns.column("signal_date")?.date()?.physical();
        let entries = returns.column("entry_date")?.date()?.physical();
        let exits = returns.column("exit_date")?.date()?.physical();
        polars_ensure!(
            signals.into_no_null_iter()
                .zip(entries.into_no_null_iter())
                .zip(exits.into_no_null_iter())
                .all(|((signal, entry), exit)| signal < entry && entry < exit),
            InvalidOperation: "forward_returns requires signal_date < entry_date < exit_date"
        );
        Ok(())
    }
}

fn validate_table(
    name: &str,
    frame: &DataFrame,
    extra_columns: &[(&str, DataType, bool)],
    keys: &[&str],
) -> PolarsResult<()> {
    let common_columns = [
        ("signal_date", DataType::Date, false),
        ("symbol_id", DataType::String, false),
        ("market", DataType::String, false),
    ];
    for (column_name, dtype, nullable) in common_columns.iter().chain(extra_columns) {
        let column = frame.column(column_name)?;
        polars_ensure!(
            column.dtype() == dtype,
            SchemaMismatch: "{}.{} must have type {:?}, got {:?}",
            name, column_name, dtype, column.dtype()
        );
        polars_ensure!(
            *nullable || column.null_count() == 0,
            InvalidOperation: "{}.{} must not contain nulls", name, column_name
        );
        if *dtype == DataType::Float64 {
            polars_ensure!(
                column.f64()?.iter().flatten().all(f64::is_finite),
                InvalidOperation: "{}.{} must contain only finite values or nulls", name, column_name
            );
        }
        if *dtype == DataType::String {
            polars_ensure!(
                column.str()?.iter().flatten().all(|s| !s.trim().is_empty()),
                InvalidOperation: "{}.{} must not contain blank identifiers", name, column_name
            );
        }
    }
    polars_ensure!(
        !frame.select(keys.iter().copied())?.is_duplicated()?.any(),
        InvalidOperation: "{} contains duplicate keys {:?}", name, keys
    );
    Ok(())
}
