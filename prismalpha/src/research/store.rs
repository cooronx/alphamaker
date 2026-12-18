//! 将回测使用的原始因子值写入 DuckDB 因子库。
//!
//! `factor_meta.factor_id` 默认由 DuckDB 的 `uuid()` 生成；同名因子复用已有 id，
//! 并累计维护数据日期范围。`factor_data.symbol` 使用带市场后缀的规范完整代码，
//! 例如 `000001.XSHE`。重算区间内的旧值整体替换，区间外保持不变。

use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use duckdb::{Connection, OptionalExt, params};
use polars::prelude::DataFrame;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StoreStats {
    pub factor_id: Uuid,
    pub rows: usize,
    pub start_date: NaiveDate,
    pub end_date: NaiveDate,
}

/// 原始因子的计算口径；源码哈希包含未提交修改，配置中不含连接口令。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FactorVersion {
    pub formula_version: String,
    pub calculation_config: String,
    pub code_version: String,
}

impl FactorVersion {
    pub fn from_config(
        config: &super::ResearchConfig,
        db: &crate::sources::config::DatabaseConfig,
    ) -> Result<Self> {
        #[derive(Serialize)]
        struct CalculationConfig {
            policy_version: u32,
            warmup_months: u32,
            prefixes: Vec<String>,
            exclude_st: bool,
            exclude_delisting: bool,
            sources: String,
        }
        let mut prefixes: Vec<_> = config
            .universe
            .active_prefixes()
            .into_iter()
            .map(str::to_owned)
            .collect();
        prefixes.sort();
        prefixes.dedup();
        Ok(Self {
            formula_version: env!("FACTOR_FORMULA_VERSION").into(),
            code_version: env!("FACTOR_CODE_VERSION").into(),
            calculation_config: toml::to_string(&CalculationConfig {
                policy_version: 1,
                warmup_months: config.warmup_months,
                prefixes,
                exclude_st: config.universe.exclude_st,
                exclude_delisting: config.universe.exclude_delisting,
                sources: db.factor_source_identity()?,
            })?,
        })
    }
}

/// 在一个事务中写入一个因子的元信息和全部有限因子值。
///
/// 同名因子复用原有 UUID；元信息记录已计算区间的日期范围并集。
/// start..=end 内的旧值全部替换；空值、NaN 和无穷大不会入库，仍会清除对应旧值。
pub fn store_factor(
    connection: &mut Connection,
    factor_name: &str,
    factor_values: &DataFrame,
    start: NaiveDate,
    end: NaiveDate,
    version: &FactorVersion,
) -> Result<StoreStats> {
    ensure!(
        !factor_name.trim().is_empty(),
        "factor name must not be empty"
    );
    ensure!(start <= end, "invalid factor replacement range");
    ensure!(
        [
            &version.formula_version,
            &version.calculation_config,
            &version.code_version
        ]
        .iter()
        .all(|value| !value.trim().is_empty()),
        "factor version fields must not be empty"
    );
    let rows = factor_rows(factor_values, start, end)?;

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
            params![factor_name, start, end],
            |row| {
                Ok((
                    row.get::<_, Uuid>(0)?,
                    row.get::<_, NaiveDate>(1)?,
                    row.get::<_, NaiveDate>(2)?,
                ))
            },
        )
        .context("failed to upsert factor metadata")?;

    let previous = transaction.query_row(
        "SELECT formula_version, calculation_config, code_version FROM factor_version WHERE factor_id = ?",
        params![factor_id],
        |row| Ok(FactorVersion { formula_version: row.get(0)?, calculation_config: row.get(1)?, code_version: row.get(2)? }),
    ).optional()?;
    if previous.as_ref() != Some(version) {
        let outside: bool = transaction.query_row(
            "SELECT EXISTS(SELECT 1 FROM factor_data WHERE factor_id = ? AND (dt < ? OR dt > ?))",
            params![factor_id, start, end],
            |row| row.get(0),
        )?;
        ensure!(
            start <= start_date && end >= end_date && !outside,
            "factor {factor_name} version changed or is unknown; recompute the full stored range {start_date}..{end_date}, or use a new factor database"
        );
        transaction.execute(
            "INSERT INTO factor_version VALUES (?, ?, ?, ?) ON CONFLICT (factor_id) DO UPDATE SET formula_version=excluded.formula_version, calculation_config=excluded.calculation_config, code_version=excluded.code_version",
            params![factor_id, version.formula_version, version.calculation_config, version.code_version],
        )?;
    }

    eprintln!(
        "[store] Writing {} factor values for {factor_name} ({factor_id})...",
        rows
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

    // 先暂存全部有效值，验证成功后在同一事务内替换整个重算区间。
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
        written == rows,
        "factor value row count changed during save: {} != {}",
        written,
        rows
    );
    // 暂存表只含一个因子。先检查批内唯一性，再整体替换日期区间。
    let duplicate: bool = transaction.query_row(
        "SELECT EXISTS (SELECT 1 FROM factor_data_stage GROUP BY dt, symbol HAVING count(*) > 1)",
        [],
        |row| row.get(0),
    )?;
    ensure!(!duplicate, "duplicate date and symbol for {factor_name}");
    transaction
        .execute(
            "DELETE FROM factor_data WHERE factor_id = ? AND dt BETWEEN ? AND ?",
            params![factor_id, start, end],
        )
        .context("failed to clear factor replacement range")?;
    transaction
        .execute(
            "INSERT INTO factor_data (factor_id, dt, symbol, value)
             SELECT factor_id, dt, symbol, value FROM factor_data_stage ORDER BY dt, symbol",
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

fn factor_rows(frame: &DataFrame, start: NaiveDate, end: NaiveDate) -> Result<usize> {
    let dates = frame.column("signal_date")?.date()?;
    let values = frame.column("value")?.f64()?;
    for date in dates.as_date_iter() {
        let date = date.context("factor value row is missing signal_date")?;
        ensure!(
            date >= start && date <= end,
            "factor value date {date} outside replacement range {start}..{end}"
        );
    }
    Ok(values
        .iter()
        .filter(|value| value.is_some_and(f64::is_finite))
        .count())
}

#[cfg(test)]
mod tests {
    use super::*;
    use polars::prelude::{Int32Chunked, IntoSeries, NamedFrom, Series};

    fn version() -> FactorVersion {
        FactorVersion {
            formula_version: "formula-v1".into(),
            calculation_config: "policy=1".into(),
            code_version: "code-v1".into(),
        }
    }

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
    fn version_changes_require_full_replacement_and_legacy_data_is_not_relabelled() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        connection.execute_batch(include_str!("../../init.sql"))?;
        let start = NaiveDate::from_ymd_opt(2025, 1, 2).unwrap();
        let middle = start + chrono::Duration::days(1);
        let end = start + chrono::Duration::days(2);
        let values = frame(
            &[20_090, 20_091, 20_092],
            &[Some(1.0), Some(2.0), Some(3.0)],
        );
        let initial = version();
        let first = store_factor(&mut connection, "test", &values, start, end, &initial)?;
        for next in [
            FactorVersion {
                formula_version: "formula-v2".into(),
                ..initial.clone()
            },
            FactorVersion {
                calculation_config: "policy=2".into(),
                ..initial.clone()
            },
            FactorVersion {
                code_version: "code-v2".into(),
                ..initial.clone()
            },
        ] {
            let error = store_factor(
                &mut connection,
                "test",
                &values.slice(1, 1),
                middle,
                middle,
                &next,
            )
            .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains("recompute the full stored range")
            );
            let saved: String = connection.query_row(
                "SELECT formula_version FROM factor_version WHERE factor_id=?",
                params![first.factor_id],
                |row| row.get(0),
            )?;
            assert_eq!(saved, initial.formula_version);
            let replaced = store_factor(&mut connection, "test", &values, start, end, &next)?;
            assert_eq!(replaced.factor_id, first.factor_id);
            store_factor(&mut connection, "test", &values, start, end, &initial)?;
        }
        // 旧库初始化只建表，不给旧值补上当前源码版本。
        connection.execute_batch("DROP TABLE factor_version")?;
        connection.execute_batch(include_str!("../../init.sql"))?;
        assert!(
            store_factor(
                &mut connection,
                "test",
                &values.slice(1, 1),
                middle,
                middle,
                &initial
            )
            .is_err()
        );
        let count: i64 =
            connection.query_row("SELECT count(*) FROM factor_version", [], |row| row.get(0))?;
        assert_eq!(count, 0);
        let old: f64 = connection.query_row(
            "SELECT value FROM factor_data WHERE factor_id=? AND dt=?",
            params![first.factor_id, middle],
            |row| row.get(0),
        )?;
        assert_eq!(old, 2.0);
        store_factor(&mut connection, "test", &values, start, end, &initial)?;
        Ok(())
    }

    #[test]
    fn replacement_clears_stale_values_preserves_other_dates_and_rolls_back() -> Result<()> {
        let mut connection = Connection::open_in_memory()?;
        connection.execute_batch(include_str!("../../init.sql"))?;
        let start = NaiveDate::from_ymd_opt(2025, 1, 2).unwrap();
        let middle = start + chrono::Duration::days(1);
        let end = start + chrono::Duration::days(2);
        let original = frame(
            &[20_090, 20_091, 20_092],
            &[Some(1.0), Some(2.0), Some(3.0)],
        );
        let first = store_factor(&mut connection, "test", &original, start, end, &version())?;
        let other = store_factor(&mut connection, "other", &original, start, end, &version())?;
        let count = |connection: &Connection, id: Uuid| -> Result<i64> {
            Ok(connection.query_row(
                "SELECT count(*) FROM factor_data WHERE factor_id = ?",
                params![id],
                |row| row.get(0),
            )?)
        };
        // 被移出股票池的证券没有输入行，也必须清掉；零值仍然有效。
        let replacement = frame(&[20_091; 3], &[Some(0.0), None, Some(f64::NAN)]).slice(0, 1);
        store_factor(
            &mut connection,
            "test",
            &replacement,
            middle,
            middle,
            &version(),
        )?;
        let rows: Vec<(String, f64)> = connection
            .prepare("SELECT symbol, value FROM factor_data WHERE factor_id = ? ORDER BY dt")?
            .query_map(params![first.factor_id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?
            .collect::<std::result::Result<_, _>>()?;
        assert_eq!(
            rows,
            vec![
                ("000001.XSHE".into(), 1.0),
                ("000001.XSHE".into(), 0.0),
                ("000003.XSHE".into(), 3.0)
            ]
        );
        let index_count: i64 = connection.query_row(
            "SELECT index_count FROM duckdb_tables() WHERE table_name='factor_data'",
            [],
            |row| row.get(0),
        )?;
        assert_eq!(index_count, 0);
        // 批内重复键必须使元信息变更回滚，保留原数据。
        let mut duplicate = frame(&[20_091; 3], &[Some(9.0); 3]);
        duplicate.with_column(Series::new("symbol_id".into(), ["000001"; 3]).into())?;
        duplicate.with_column(Series::new("market".into(), ["XSHE"; 3]).into())?;
        assert!(
            store_factor(
                &mut connection,
                "test",
                &duplicate,
                start,
                end + chrono::Duration::days(1),
                &FactorVersion {
                    code_version: "broken-code".into(),
                    ..version()
                },
            )
            .is_err()
        );
        assert_eq!(count(&connection, first.factor_id)?, 3);
        let value: f64 = connection.query_row(
            "SELECT value FROM factor_data WHERE factor_id = ? AND dt = ?",
            params![first.factor_id, middle],
            |row| row.get(0),
        )?;
        assert_eq!(value, 0.0);
        let stored_end: NaiveDate = connection.query_row(
            "SELECT end_date FROM factor_meta WHERE factor_id = ?",
            params![first.factor_id],
            |row| row.get(0),
        )?;
        assert_eq!(stored_end, end);
        let saved_code: String = connection.query_row(
            "SELECT code_version FROM factor_version WHERE factor_id=?",
            params![first.factor_id],
            |row| row.get(0),
        )?;
        assert_eq!(saved_code, version().code_version);
        // 全空/非有限值及完全没有行的重算，也能清除历史结果。
        let missing = frame(&[20_091; 3], &[None, Some(f64::NAN), Some(f64::INFINITY)]);
        let result = store_factor(
            &mut connection,
            "test",
            &missing,
            middle,
            middle,
            &version(),
        )?;
        assert_eq!(result.rows, 0);
        assert_eq!(result.factor_id, first.factor_id);
        assert_eq!(count(&connection, first.factor_id)?, 2);
        assert!(
            store_factor(
                &mut connection,
                "test",
                &original,
                middle,
                middle,
                &version()
            )
            .is_err()
        );
        assert_eq!(count(&connection, first.factor_id)?, 2);
        store_factor(
            &mut connection,
            "test",
            &original.clear(),
            start,
            end,
            &version(),
        )?;
        assert_eq!(count(&connection, first.factor_id)?, 0);
        assert_eq!(count(&connection, other.factor_id)?, 3);
        Ok(())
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
            NaiveDate::from_ymd_opt(2025, 1, 2).unwrap(),
            NaiveDate::from_ymd_opt(2025, 1, 4).unwrap(),
            &version(),
        )?;
        assert_eq!(first.rows, 2);
        assert_eq!(first.start_date.to_string(), "2025-01-02");
        assert_eq!(first.end_date.to_string(), "2025-01-04");

        let second = store_factor(
            &mut connection,
            name,
            &frame(&dates, &[Some(3.0), None, Some(4.0)]),
            first.start_date,
            first.end_date,
            &version(),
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
