use std::sync::Arc;

use chrono::NaiveDate;
use polars::prelude::*;

const STOCK_DAILY_GLOB: &str =
    "./.data/stock_daily/2025/stock_daily_distributed_2025*.parquet";
const ADJUSTING_FACTOR_CSV: &str = "./.data/adjusting_factor.csv";

fn qfq_kline(symbol_id: &str, start: NaiveDate, end: NaiveDate) -> PolarsResult<DataFrame> {
    let bars = LazyFrame::scan_parquet(STOCK_DAILY_GLOB.into(), ScanArgsParquet::default())?
        .filter(
            col("symbol_id")
                .eq(lit(symbol_id))
                .and(col("date").gt_eq(lit(start).cast(DataType::Date)))
                .and(col("date").lt_eq(lit(end).cast(DataType::Date))),
        )
        .select([
            col("symbol_id"),
            col("date"),
            col("open"),
            col("high"),
            col("low"),
            col("close"),
        ])
        .sort(["date"], Default::default());

    let factor_schema = Schema::from_iter([
        ("name".into(), DataType::String),
        ("symbol_id".into(), DataType::String),
        ("market".into(), DataType::Int64),
        ("factor_date".into(), DataType::String),
        ("factor".into(), DataType::Float64),
    ]);

    let factors = LazyCsvReader::new(ADJUSTING_FACTOR_CSV.into())
        .with_has_header(false)
        .with_schema(Some(Arc::new(factor_schema)))
        .finish()?
        .filter(col("symbol_id").eq(lit(symbol_id)))
        .with_column(
            col("factor_date")
                .str()
                .to_datetime(
                    None,
                    None,
                    StrptimeOptions {
                        format: Some("%Y-%m-%d %H:%M:%S".into()),
                        ..Default::default()
                    },
                    lit("raise"),
                )
                .dt()
                .date()
                .alias("factor_date"),
        )
        .select([col("factor_date"), col("factor")])
        .sort(["factor_date"], Default::default());

    let latest_factor = factors
        .clone()
        .select([col("factor").last()])
        .collect()?
        .column("factor")?
        .get(0)?
        .try_extract::<f64>()?;

    bars.join(
        factors,
        [col("date")],
        [col("factor_date")],
        JoinArgs::new(JoinType::AsOf(Box::new(AsOfOptions {
            strategy: AsofStrategy::Backward,
            ..Default::default()
        }))),
    )
    .with_column((col("factor").fill_null(1.0) / lit(latest_factor)).alias("qfq_ratio"))
    .with_columns([
        (col("open") * col("qfq_ratio")).alias("open"),
        (col("high") * col("qfq_ratio")).alias("high"),
        (col("low") * col("qfq_ratio")).alias("low"),
        (col("close") * col("qfq_ratio")).alias("close"),
    ])
    .select([
        col("symbol_id"),
        col("date"),
        col("open"),
        col("high"),
        col("low"),
        col("close"),
    ])
    .collect()
}

fn main() -> PolarsResult<()> {
    let start = NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
    let end = NaiveDate::from_ymd_opt(2025, 1, 15).unwrap();
    let df = qfq_kline("000001.XSHE", start, end)?;
    println!("{df}");
    Ok(())
}
