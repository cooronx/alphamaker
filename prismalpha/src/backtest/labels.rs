//! 未来收益标签：按复权开盘价取建仓与退出价格，不跨过缺失行情。

use chrono::NaiveDate;
use polars::prelude::*;

use crate::data::{panel::eligible, schema::PanelColumn};

use crate::data::during;

/// 生成一个期限的收益标签：复权开盘价 K+lag 建仓、K+lag+horizon 退出。
/// 建仓日必须是入池样本；退出价缺失时收益为空但保留行，由回测引擎成对剔除。
pub fn labels(
    panel: &DataFrame,
    horizon: u32,
    lag: u32,
    start: NaiveDate,
    end: NaiveDate,
) -> PolarsResult<DataFrame> {
    let keys = [
        col(PanelColumn::SymbolId.name()),
        col(PanelColumn::Market.name()),
    ];
    let lag = i64::from(lag);
    let exit_shift = i64::from(horizon) + lag;
    panel
        .clone()
        .lazy()
        .with_columns([
            col(PanelColumn::AdjustedOpen.name())
                .shift(lit(-lag))
                .over(keys.clone())?
                .alias("entry_price"),
            col(PanelColumn::AdjustedOpen.name())
                .shift(lit(-exit_shift))
                .over(keys.clone())?
                .alias("exit_price"),
            col(PanelColumn::Date.name())
                .shift(lit(-lag))
                .over(keys.clone())?
                .alias("entry_date"),
            col(PanelColumn::Date.name())
                .shift(lit(-exit_shift))
                .over(keys)?
                .alias("exit_date"),
        ])
        .filter(during(PanelColumn::Date.name(), start, end).and(eligible()))
        .filter(
            col("entry_date")
                .is_not_null()
                .and(col("exit_date").is_not_null()),
        )
        .select([
            col(PanelColumn::Date.name()).alias("signal_date"),
            col(PanelColumn::SymbolId.name()),
            col(PanelColumn::Market.name()),
            lit(horizon).cast(DataType::UInt32).alias("horizon"),
            col("entry_date"),
            col("exit_date"),
            (col("exit_price") / col("entry_price") - lit(1.0)).alias("return"),
        ])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    #[test]
    fn labels_include_signal_end_but_not_dates_outside_requested_period() -> PolarsResult<()> {
        let data = df!(
            "date" => [date(2009, 12, 31), date(2010, 1, 4), date(2010, 1, 5),
                date(2019, 4, 30), date(2019, 5, 6), date(2019, 5, 7), date(2019, 5, 8)],
            "symbol_id" => ["000001"; 7], "market" => ["XSHE"; 7],
            "open" => [10.0; 7], "adjusted_open" => [10.0; 7]
        )?;
        let result = labels(&data, 1, 1, date(2010, 1, 1), date(2019, 4, 30))?;
        let dates: Vec<_> = result
            .column("signal_date")?
            .date()?
            .as_date_iter()
            .flatten()
            .collect();
        assert_eq!(
            dates,
            [date(2010, 1, 4), date(2010, 1, 5), date(2019, 4, 30)]
        );
        assert_eq!(
            result.column("exit_date")?.date()?.as_date_iter().last(),
            Some(Some(date(2019, 5, 7)))
        );
        Ok(())
    }
}
