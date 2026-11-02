//! 将回测使用的原始因子值写入 ClickHouse 因子库。
//!
//! `factor_meta.factor_id` 由 ClickHouse 的 `generateUUIDv4()` 生成；同名因子
//! 复用已有 id，并累计维护数据日期范围。`factor_data.symbol` 使用带市场后缀
//! 的规范完整代码，例如 `000001.XSHE`。

use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use clickhouse::Client;
use polars::prelude::DataFrame;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

const FACTOR_META_TABLE: &str = "factor_meta";
const FACTOR_DATA_TABLE: &str = "factor_data";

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

#[derive(clickhouse::Row, Serialize)]
struct NewFactorMetaRow {
    factor_name: String,
    #[serde(with = "clickhouse::serde::chrono::date")]
    start_date: NaiveDate,
    #[serde(with = "clickhouse::serde::chrono::date")]
    end_date: NaiveDate,
}

#[derive(clickhouse::Row, Serialize)]
struct FactorMetaRow {
    #[serde(with = "clickhouse::serde::uuid")]
    factor_id: Uuid,
    factor_name: String,
    #[serde(with = "clickhouse::serde::chrono::date")]
    start_date: NaiveDate,
    #[serde(with = "clickhouse::serde::chrono::date")]
    end_date: NaiveDate,
}

#[derive(clickhouse::Row, Deserialize)]
struct ExistingFactorMeta {
    #[serde(with = "clickhouse::serde::uuid")]
    factor_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::date")]
    start_date: NaiveDate,
    #[serde(with = "clickhouse::serde::chrono::date")]
    end_date: NaiveDate,
}

#[derive(clickhouse::Row, Deserialize)]
struct FactorIdRow {
    #[serde(with = "clickhouse::serde::uuid")]
    factor_id: Uuid,
}

#[derive(clickhouse::Row, Serialize)]
struct FactorDataRow {
    #[serde(with = "clickhouse::serde::uuid")]
    factor_id: Uuid,
    #[serde(with = "clickhouse::serde::chrono::date")]
    dt: NaiveDate,
    symbol: String,
    value: f64,
}

/// 写入一个因子的元信息和全部有限因子值。
///
/// 同名因子复用原有 UUID；元信息日期范围取新旧数据的并集。
/// 空值、NaN 和无穷大不会入库。
pub async fn store_factor(
    client: &Client,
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

    let existing = client
        .query(
            "SELECT factor_id, start_date, end_date
             FROM factor_meta FINAL
             WHERE factor_name = ?
             ORDER BY updated_at DESC
             LIMIT 1",
        )
        .bind(factor_name)
        .fetch_optional::<ExistingFactorMeta>()
        .await
        .context("failed to read existing factor metadata")?;

    let (factor_id, start_date, end_date) = match existing {
        Some(existing) => {
            let meta = FactorMetaRow {
                factor_id: existing.factor_id,
                factor_name: factor_name.to_owned(),
                start_date: existing.start_date.min(range.start_date),
                end_date: existing.end_date.max(range.end_date),
            };
            let stored = (meta.factor_id, meta.start_date, meta.end_date);
            write_meta(client, meta).await?;
            stored
        }
        None => {
            // 不传 factor_id，让 ClickHouse 的 DEFAULT generateUUIDv4() 生成。
            write_new_meta(
                client,
                NewFactorMetaRow {
                    factor_name: factor_name.to_owned(),
                    start_date: range.start_date,
                    end_date: range.end_date,
                },
            )
            .await?;
            let factor_id = client
                .query(
                    "SELECT factor_id
                     FROM factor_meta FINAL
                     WHERE factor_name = ?
                     ORDER BY updated_at DESC
                     LIMIT 1",
                )
                .bind(factor_name)
                .fetch_one::<FactorIdRow>()
                .await
                .context("failed to read generated factor id")?
                .factor_id;
            (factor_id, range.start_date, range.end_date)
        }
    };

    eprintln!(
        "[store] Writing {} factor values for {factor_name} ({factor_id})...",
        range.rows
    );
    let mut insert = client
        .insert::<FactorDataRow>(FACTOR_DATA_TABLE)
        .await
        .context("failed to start factor_data insert")?;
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

    let mut written = 0;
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
        let row = FactorDataRow {
            factor_id,
            dt,
            symbol: format!("{symbol}.{market}"),
            value,
        };
        insert
            .write(&row)
            .await
            .context("failed to write factor_data row")?;
        written += 1;
        if written % 1_000_000 == 0 {
            eprintln!("[store] Wrote {written} factor values...");
        }
    }
    ensure!(
        written == range.rows,
        "factor value row count changed during save: {} != {}",
        written,
        range.rows
    );
    insert
        .end()
        .await
        .context("failed to finish factor_data insert")?;

    Ok(StoreStats {
        factor_id,
        rows: written,
        start_date,
        end_date,
    })
}

async fn write_meta(client: &Client, row: FactorMetaRow) -> Result<()> {
    let mut insert = client
        .insert::<FactorMetaRow>(FACTOR_META_TABLE)
        .await
        .context("failed to start factor_meta insert")?;
    insert
        .write(&row)
        .await
        .context("failed to write factor_meta row")?;
    insert
        .end()
        .await
        .context("failed to finish factor_meta insert")
}

async fn write_new_meta(client: &Client, row: NewFactorMetaRow) -> Result<()> {
    let mut insert = client
        .insert::<NewFactorMetaRow>(FACTOR_META_TABLE)
        .await
        .context("failed to start factor_meta insert")?;
    insert
        .write(&row)
        .await
        .context("failed to write factor_meta row")?;
    insert
        .end()
        .await
        .context("failed to finish factor_meta insert")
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

    #[tokio::test]
    #[ignore = "requires local ClickHouse with factordb schema from init.sql"]
    async fn store_factor_round_trips_and_reuses_factor_id() -> Result<()> {
        let client = Client::default()
            .with_url("http://localhost:8123")
            .with_database("factordb");
        let name = format!("prismalpha_store_test_{}", std::process::id());
        let frame = frame(&[20_090, 20_091, 20_092], &[Some(1.0), None, Some(2.0)]);

        let first = store_factor(&client, &name, &frame).await?;
        assert_eq!(first.rows, 2);
        assert_eq!(first.start_date.to_string(), "2025-01-02");
        assert_eq!(first.end_date.to_string(), "2025-01-04");

        let second = store_factor(&client, &name, &frame).await?;
        assert_eq!(first.factor_id, second.factor_id);
        assert_eq!(first.start_date, second.start_date);
        assert_eq!(first.end_date, second.end_date);

        let rows: u64 = client
            .query("SELECT count() FROM factor_data FINAL WHERE factor_id = toUUID(?)")
            .bind(first.factor_id.to_string())
            .fetch_one()
            .await?;
        assert_eq!(rows, 2);
        let metas: u64 = client
            .query("SELECT count() FROM factor_meta FINAL WHERE factor_id = toUUID(?)")
            .bind(first.factor_id.to_string())
            .fetch_one()
            .await?;
        assert_eq!(metas, 1);
        let symbols: Vec<String> = client
            .query(
                "SELECT symbol FROM factor_data FINAL
                 WHERE factor_id = toUUID(?) ORDER BY symbol",
            )
            .bind(first.factor_id.to_string())
            .fetch_all()
            .await?;
        assert_eq!(symbols, ["000001.XSHE", "000003.XSHE"]);

        for table in ["factor_data", "factor_meta"] {
            let sql = format!("ALTER TABLE {table} DELETE WHERE factor_id = toUUID(?)");
            client
                .query(&sql)
                .bind(first.factor_id.to_string())
                .execute()
                .await?;
        }
        Ok(())
    }
}
