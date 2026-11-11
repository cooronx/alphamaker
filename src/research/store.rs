//! 将回测使用的原始因子值写入 DuckDB 因子库。
//!
//! `factor_meta.factor_id` 默认由 DuckDB 的 `uuid()` 生成；同名因子复用已有 id，
//! 并累计维护数据日期范围。`factor_data.symbol` 使用带市场后缀的规范完整代码，
//! 例如 `000001.XSHE`。主键 UPSERT 保留原 ReplacingMergeTree 的去重覆盖语义。

use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use duckdb::{Connection, params};
use polars::prelude::DataFrame;
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreStats {
    pub factor_id: Uuid,
    pub rows: usize,
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FactorRange {
    rows: usize,
    start_date: NaiveDate,
    end_date: NaiveDate,
}

/// 在一个事务中写入一个因子的元信息和全部有限因子值。
///
/// 同名因子复用原有 UUID；元信息日期范围取新旧数据的并集。
/// 空值、NaN 和无穷大不会入库。
pub fn store_factor(
    connection: &mut Connection,
    factor_name: &str,
    factor_values: &DataFrame,
) -> Result<StoreStats> {
    ensure!(
        !factor_name.trim().is_empty(),
        "factor name must not be empty"
    );
    let range = factor_range(factor_values)?;
    ensure!(
        range.rows > 0,
        "factor {factor_name} has no finite values to store"
    );

    let transaction = connection
        .transaction()
        .context("failed to start factor store transaction")?;
    let (factor_id, start_date, end_date) = transaction
        .query_row(
            "INSERT INTO factor_meta (factor_name, start_date, end_date)
             VALUES (?, ?, ?)
             ON CONFLICT (factor_name) DO UPDATE SET
                 start_date = least(factor_meta.start_date, excluded.start_date),
                 end_date = greatest(factor_meta.end_date, excluded.end_date),
                 updated_at = now()
             RETURNING factor_id, start_date, end_date",
            params![factor_name, range.start_date, range.end_date],
            |row| {
                Ok((
                    row.get::<_, Uuid>(0)?,
                    row.get::<_, NaiveDate>(1)?,
                    row.get::<_, NaiveDate>(2)?,
                ))
            },
        )
        .context("failed to upsert factor metadata")?;

    eprintln!(
        "[store] Writing {} factor values for {factor_name} ({factor_id})...",
        range.rows
    );
    let dates = factor_values
        .column("signal_date")
        .context("factor values are missing signal_date")?
        .date()
        .context("factor values signal_date must be Date")?;
    let symbols = factor_values
        .column("symbol_id")
        .context("factor values are missing symbol_id")?
        .str()
        .context("factor values symbol_id must be String")?;
    let markets = factor_values
        .column("market")
        .context("factor values are missing market")?
        .str()
        .context("factor values market must be String")?;
    let values = factor_values
        .column("value")
        .context("factor values are missing value")?
        .f64()
        .context("factor values value must be Float64")?;

    // Appender 批量写入临时表，再用一条 UPSERT 合并，避免逐行更新主表。
    transaction
        .execute_batch(
            "CREATE TEMPORARY TABLE factor_data_stage (
                 factor_id UUID NOT NULL,
                 dt DATE NOT NULL,
                 symbol VARCHAR NOT NULL,
                 value DOUBLE NOT NULL
             )",
        )
        .context("failed to create factor_data staging table")?;
    let mut written = 0;
    {
        let mut appender = transaction
            .appender("factor_data_stage")
            .context("failed to start factor_data appender")?;
        for (index, (dt, value)) in dates.as_date_iter().zip(values.iter()).enumerate() {
            let Some(value) = value.filter(|value| value.is_finite()) else {
                continue;
            };
            let dt = dt.context("factor value row is missing signal_date")?;
            let symbol = symbols
                .get(index)
                .context("factor value row is missing symbol_id")?;
            let market = markets
                .get(index)
                .context("factor value row is missing market")?;
            appender
                .append_row(params![factor_id, dt, format!("{symbol}.{market}"), value])
                .context("failed to append factor_data row")?;
            written += 1;
            if written % 1_000_000 == 0 {
                eprintln!("[store] Wrote {written} factor values...");
            }
        }
        appender
            .flush()
            .context("failed to flush factor_data appender")?;
    }
    ensure!(
        written == range.rows,
        "factor value row count changed during save: {} != {}",
        written,
        range.rows
    );
    transaction
        .execute(
            "INSERT INTO factor_data (factor_id, dt, symbol, value)
             SELECT factor_id, dt, symbol, value FROM factor_data_stage
             ON CONFLICT (factor_id, dt, symbol) DO UPDATE SET
                 value = excluded.value,
                 updated_at = now()",
            [],
        )
        .context("failed to merge factor_data staging rows")?;
    transaction
        .execute_batch("DROP TABLE factor_data_stage")
        .context("failed to drop factor_data staging table")?;
    transaction
        .commit()
        .context("failed to commit factor store transaction")?;

    Ok(StoreStats {
        factor_id,
        rows: written,
        start_date,
        end_date,
    })
}

fn factor_range(frame: &DataFrame) -> Result<FactorRange> {
    let dates = frame
        .column("signal_date")
        .context("factor values are missing signal_date")?
        .date()
        .context("factor values signal_date must be Date")?;
    let values = frame
        .column("value")
        .context("factor values are missing value")?
        .f64()
        .context("factor values value must be Float64")?;
    ensure!(
        dates.len() == values.len(),
        "factor values signal_date and value lengths differ"
    );
    let mut start_date = None;
    let mut end_date = None;
    let mut rows = 0;
    for (date, value) in dates.as_date_iter().zip(values.iter()) {
        if !value.is_some_and(f64::is_finite) {
            continue;
        }
        let date = date.context("factor value row is missing signal_date")?;
        start_date = Some(start_date.map_or(date, |current: NaiveDate| current.min(date)));
        end_date = Some(end_date.map_or(date, |current: NaiveDate| current.max(date)));
        rows += 1;
    }
    let (Some(start_date), Some(end_date)) = (start_date, end_date) else {
        anyhow::bail!("factor values contain no finite values");
    };
    Ok(FactorRange {
        rows,
        start_date,
        end_date,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use polars::prelude::{Int32Chunked, IntoSeries, NamedFrom, Series};

    fn frame(dates: &[i32], values: &[Option<f64>]) -> DataFrame {
        let dates = Int32Chunked::new("signal_date".into(), dates)
            .into_series()
            .cast(&polars::prelude::DataType::Date)
            .unwrap();
        DataFrame::new(
            3,
            vec![
                dates.into(),
                Series::new("symbol_id".into(), ["000001", "000002", "000003"]).into(),
                Series::new("market".into(), ["XSHE", "XSHG", "XSHE"]).into(),
                Series::new("value".into(), values).into(),
            ],
        )
        .unwrap()
    }

    #[test]
    fn range_ignores_null_and_nonfinite_values() -> Result<()> {
        let values = [Some(1.0), None, Some(f64::NAN)];
        let range = factor_range(&frame(&[20_000, 20_001, 20_002], &values))?;
        assert_eq!(range.rows, 1);
        assert_eq!(range.start_date.to_string(), "2024-10-04");
        assert_eq!(range.end_date.to_string(), "2024-10-04");
        Ok(())
    }

    #[test]
    fn range_rejects_frames_without_finite_values() {
        let error = factor_range(&frame(&[20_000, 20_001, 20_002], &[None; 3])).unwrap_err();
        assert!(error.to_string().contains("no finite values"));
    }

    #[test]
    fn store_factor_round_trips_and_reuses_factor_id() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        connection.execute_batch(include_str!("../../init.sql"))?;
        connection.execute_batch(include_str!("../../init.sql"))?;
        let name = "prismalpha_store_test";
        let dates = [20_090, 20_091, 20_092];
        let first = store_factor(
            &mut connection,
            name,
            &frame(&dates, &[Some(1.0), None, Some(2.0)]),
        )?;
        assert_eq!(first.rows, 2);
        assert_eq!(first.start_date.to_string(), "2025-01-02");
        assert_eq!(first.end_date.to_string(), "2025-01-04");

        let second = store_factor(
            &mut connection,
            name,
            &frame(&dates, &[Some(3.0), None, Some(4.0)]),
        )?;
        assert_eq!(first.factor_id, second.factor_id);
        assert_eq!(first.start_date, second.start_date);
        assert_eq!(first.end_date, second.end_date);

        let rows: i64 = connection.query_row(
            "SELECT count(*) FROM factor_data WHERE factor_id = ?",
            params![first.factor_id],
            |row| row.get(0),
        )?;
        assert_eq!(rows, 2);
        let metas: i64 = connection.query_row(
            "SELECT count(*) FROM factor_meta WHERE factor_id = ?",
            params![first.factor_id],
            |row| row.get(0),
        )?;
        assert_eq!(metas, 1);
        let mut statement = connection
            .prepare("SELECT symbol, value FROM factor_data WHERE factor_id = ? ORDER BY symbol")?;
        let rows = statement
            .query_map(params![first.factor_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, f64>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        assert_eq!(
            rows,
            [
                ("000001.XSHE".to_owned(), 3.0),
                ("000003.XSHE".to_owned(), 4.0),
            ]
        );
        Ok(())
    }
}
