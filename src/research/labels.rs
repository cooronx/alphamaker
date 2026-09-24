//! 未来收益标签：按显式口径从复权价取建仓与退出价格，不跨过缺失行情。

use chrono::NaiveDate;
use polars::prelude::*;

use super::{
    config::{LabelConfig, LabelConvention},
    during,
    panel::eligible,
};

/// 生成一个期限的收益标签：价格为 K+lag 建仓、K+lag+horizon 退出。
/// 建仓日必须是入池样本；退出价缺失时收益为空但保留行，由回测引擎成对剔除。
pub fn labels(
    panel: &DataFrame,
    horizon: u32,
    config: LabelConfig,
    start: NaiveDate,
    end: NaiveDate,
) -> PolarsResult<DataFrame> {
    let keys = [col("symbol_id"), col("market")];
    let price = match config.convention {
        LabelConvention::NextOpen => "adjusted_open",
        LabelConvention::NextClose => "adjusted_close",
    };
    let lag = i64::from(config.lag);
    let exit_shift = i64::from(horizon) + lag;
    panel
        .clone()
        .lazy()
        .with_columns([
            col(price)
                .shift(lit(-lag))
                .over(keys.clone())?
                .alias("entry_price"),
            col(price)
                .shift(lit(-exit_shift))
                .over(keys.clone())?
                .alias("exit_price"),
            col("date")
                .shift(lit(-lag))
                .over(keys.clone())?
                .alias("entry_date"),
            col("date")
                .shift(lit(-exit_shift))
                .over(keys)?
                .alias("exit_date"),
        ])
        .filter(during("date", start, end).and(eligible()))
        .filter(
            col("entry_date")
                .is_not_null()
                .and(col("exit_date").is_not_null()),
        )
        .select([
            col("date").alias("signal_date"),
            col("symbol_id"),
            col("market"),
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
        let result = labels(
            &data,
            1,
            LabelConfig::default(),
            date(2010, 1, 1),
            date(2019, 4, 30),
        )?;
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

    #[test]
    fn close_labels_use_adjusted_close() -> PolarsResult<()> {
        let dates = [date(2025, 1, 2), date(2025, 1, 3), date(2025, 1, 6)];
        let data = df!(
            "date" => dates, "symbol_id" => ["000001"; 3], "market" => ["XSHE"; 3],
            "open" => [1.0; 3], "adjusted_open" => [1.0; 3],
            "adjusted_close" => [10.0, 11.0, 12.1]
        )?;
        let result = labels(
            &data,
            1,
            LabelConfig {
                convention: LabelConvention::NextClose,
                lag: 1,
            },
            dates[0],
            dates[2],
        )?;
        assert_eq!(result.height(), 1);
        assert!((result.column("return")?.f64()?.get(0).unwrap() - 0.1).abs() < 1e-12);
        Ok(())
    }
}
