use std::{
    collections::HashSet,
    fs::{self, File},
    path::Path,
    time::Instant,
};

use anyhow::{Context, Result, ensure};
use chrono::{Datelike, NaiveDate};
use polars::prelude::{
    ChunkAgg, CsvWriter, DataFrame, DataType, IntoLazy, PolarsResult, SerWriter, UnionArgs, col,
    concat, df, lit,
};

use crate::{
    backtest::{self, FactorBacktestInput, FactorBacktestOutput, PREDICTION_HORIZONS},
    data::{loader, panel, schema},
    domain::{DailyQuote, StEvent},
    factors,
    sources::config::{DatabaseConfig, QdataAdjustment},
};

use super::{
    config::ResearchConfig,
    during, labels, neutralize,
    portfolio::{self, PortfolioOutput},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceStats {
    pub qdata: Option<QdataAdjustment>,
    pub source_rows: usize,
    pub securities: usize,
    pub off_calendar: usize,
    pub securities_without_events: usize,
}

impl SourceStats {
    fn adjustment_sources(&self) -> &'static str {
        match self.qdata {
            Some(QdataAdjustment::Raw) => "adjustment_factor.cumulative_factor",
            Some(QdataAdjustment::Reference) => "reference_adjustment.reference_factor",
            None => {
                "QT_StockAdjustFactor.AdjustingFactor + LC_STIBAdjustingFactor.RatioAdjustingFactor"
            }
        }
    }
}

pub struct YearlyRun {
    pub year: i32,
    pub output: FactorBacktestOutput,
}

pub struct RunResult {
    pub factor_id: Option<uuid::Uuid>,
    pub adjustment_sources: &'static str,
    pub overall: FactorBacktestOutput,
    pub portfolio: PortfolioOutput,
    pub yearly: Vec<YearlyRun>,
    pub yearly_summary: Option<DataFrame>,
    pub st_exclusions: DataFrame,
    pub audit: String,
    /// 中性化前的原始因子值；供 `--save` 写入因子库，不写入 CSV。
    pub factor_values: DataFrame,
}

#[derive(Debug, Clone, Copy)]
struct RunStats {
    excluded_count: u64,
    star_securities: usize,
    star_factor_rows: usize,
    neutralization: neutralize::Stats,
}

/// 一批因子共享的输入；构建一次后每个因子只重算因子值与组合。
struct PreparedPanel {
    factors: factors::FactorPanel,
    universe: DataFrame,
    forward_returns: DataFrame,
    st_exclusions: DataFrame,
    excluded_count: u64,
    star_securities: usize,
    neutralization: Option<neutralize::Context>,
}

struct StoredFactors {
    connection: duckdb::Connection,
    calculation_config: String,
    signal_days: Vec<NaiveDate>,
}

/// 已完成数据加载和面板准备的一批因子。
pub struct PreparedBatch {
    config: ResearchConfig,
    selection: factors::ResolvedSelection,
    panel: DataFrame,
    prepared: PreparedPanel,
    source: SourceStats,
    benchmark: Vec<DailyQuote>,
    store: Option<StoredFactors>,
}

impl PreparedBatch {
    /// 导出同一时点口径的股票池、标签与执行行情，不计算任何因子。
    pub fn export_training_data(&self, output_dir: &Path) -> Result<()> {
        super::dataset::export(
            &self.config,
            &self.panel,
            &self.prepared.universe,
            &self.prepared.forward_returns,
            &self.benchmark,
            output_dir,
        )
    }

    pub fn selection(&self) -> &factors::ResolvedSelection {
        &self.selection
    }

    pub fn factors(&self) -> &[&'static factors::FactorSpec] {
        &self.selection.factors
    }

    /// 构建整批因子共享的组合行情和基准上下文。
    pub fn portfolio_context(&self) -> Result<portfolio::PortfolioContext<'_>> {
        portfolio::prepare_context(&self.config, &self.panel, &self.benchmark)
    }

    /// 运行一个属于本批次的因子；结果由调用方立即写盘或入库后释放。
    pub fn run(&self, spec: &'static factors::FactorSpec) -> Result<RunResult> {
        let context = self.portfolio_context()?;
        self.run_with_portfolio(spec, &context)
    }

    /// 使用批次级组合上下文运行一个因子，避免重复索引行情和计算基准。
    pub fn run_with_portfolio(
        &self,
        spec: &'static factors::FactorSpec,
        context: &portfolio::PortfolioContext<'_>,
    ) -> Result<RunResult> {
        run_prepared(
            &self.config,
            &self.panel,
            spec,
            &self.prepared,
            &self.source,
            context,
            self.store.as_ref(),
        )
    }
}

fn single_spec(config: &ResearchConfig) -> Result<&'static factors::FactorSpec> {
    let selection = config.resolve_selection()?;
    ensure!(
        selection.factors.len() == 1,
        "this entry point runs exactly one factor, got {}; use prepare_batch for a factor selection",
        selection.factors.len()
    );
    Ok(selection.factors[0])
}

/// 从数据库加载并完成一次单因子运行；结果留在内存，由调用方决定是否 write。
pub async fn execute(config: &ResearchConfig, db: &DatabaseConfig) -> Result<RunResult> {
    let spec = single_spec(config)?;
    prepare_batch(config, db).await?.run(spec)
}

// 整批预热校验要早于首个因子的导出或入库。
fn validate_batch_warmup(
    selection: &factors::ResolvedSelection,
    calendar: &[NaiveDate],
    start: NaiveDate,
) -> Result<()> {
    if let Some(spec) = selection.factors.iter().max_by_key(|s| s.warmup_days) {
        spec.validate_warmup(calendar.partition_point(|d| *d < start))?;
    }
    Ok(())
}

/// 独立生产原始因子。仅加载预热期到信号截止日的行情。
pub async fn prepare_compute(
    config: &ResearchConfig,
    db: &DatabaseConfig,
    selection: &factors::ResolvedSelection,
) -> Result<factors::FactorPanel> {
    config.validate_compute()?;
    let columns = selection.required_columns();
    let request = loader::DataRequest {
        start: config.warmup_start(),
        end: config.end,
        universe: &config.universe,
        columns: &columns,
        benchmark: None,
    };
    let loaded = loader::load(&request, db).await?;
    validate_batch_warmup(selection, loaded.calendar.as_slice(), config.start)?;
    let (frame, _) = panel::build(
        loaded.calendar.as_slice(),
        loaded.quotes,
        loaded.adjustments,
        loaded.market_caps,
        loaded.industries,
    )?;
    let factors = factors::FactorPanel::prepare(
        &frame,
        &loaded.st_events,
        &config.universe,
        config.start,
        config.end,
    )?;
    ensure!(
        factors
            .masked
            .clone()
            .lazy()
            .filter(during("date", config.start, config.end).and(panel::eligible()))
            .limit(1)
            .collect()?
            .height()
            > 0,
        "empty universe"
    );
    Ok(factors)
}

/// 为一批因子加载一次数据，并准备共享面板、股票池和收益标签。
///
/// 返回的对象只保留共享输入；调用方应逐个运行因子、立即写盘并释放结果。
pub async fn prepare_batch(config: &ResearchConfig, db: &DatabaseConfig) -> Result<PreparedBatch> {
    config.validate()?;
    let selection = config.resolve_selection()?;
    prepare_inputs(config, db, selection, None).await
}

/// 读库回测只加载评估所需的行情与中性化控制列。
pub async fn prepare_from_store(
    config: &ResearchConfig,
    db: &DatabaseConfig,
) -> Result<PreparedBatch> {
    config.validate()?;
    let selection = config.resolve_selection()?;
    prepare_inputs(config, db, selection, Some(db.factor_reader()?)).await
}

/// 导出标签无需因子输入的市值、行业等可选数据，也不运行因子公式。
pub async fn export_training_data(
    config: &ResearchConfig,
    db: &DatabaseConfig,
    output_dir: &Path,
) -> Result<()> {
    config.validate()?;
    let selection = factors::ResolvedSelection {
        label: "training".into(),
        group: None,
        factors: Vec::new(),
    };
    prepare_inputs(config, db, selection, None)
        .await?
        .export_training_data(output_dir)
}

async fn prepare_inputs(
    config: &ResearchConfig,
    db: &DatabaseConfig,
    selection: factors::ResolvedSelection,
    reader: Option<duckdb::Connection>,
) -> Result<PreparedBatch> {
    let started = Instant::now();
    eprintln!("[backtest] Loading market data...");
    let mut columns = if reader.is_some() {
        Vec::new()
    } else {
        selection.required_columns()
    };
    let controls = neutralization_spec(config)?;
    columns.extend(controls.industry);
    if controls.market_cap {
        columns.push(schema::PanelColumn::MarketCap);
    }
    let request = loader::DataRequest {
        start: if reader.is_some() {
            config.start
        } else {
            config.warmup_start()
        },
        end: config.label_data_end(),
        universe: &config.universe,
        columns: &columns,
        benchmark: Some((&config.benchmark, config.start, config.end)),
    };
    let loaded = loader::load(&request, db)
        .await
        .context("failed to load research data")?;
    let store = if let Some(connection) = reader {
        Some(StoredFactors {
            connection,
            calculation_config: super::FactorVersion::from_config(config, db)?.calculation_config,
            signal_days: loaded
                .calendar
                .as_slice()
                .iter()
                .copied()
                .filter(|d| *d <= config.end)
                .collect(),
        })
    } else {
        validate_batch_warmup(&selection, loaded.calendar.as_slice(), config.start)?;
        None
    };
    let source_rows = loaded.quotes.len();
    eprintln!(
        "[backtest] Loaded {source_rows} bars in {:.1}s; building panel...",
        started.elapsed().as_secs_f64()
    );
    let started = Instant::now();
    let (frame, stats) = panel::build(
        loaded.calendar.as_slice(),
        loaded.quotes,
        loaded.adjustments,
        loaded.market_caps,
        loaded.industries,
    )
    .context("failed to build research panel")?;
    eprintln!(
        "[backtest] Built {} panel rows in {:.1}s",
        frame.height(),
        started.elapsed().as_secs_f64()
    );
    let source = SourceStats {
        qdata: db.duckdb_qdata.as_ref().map(|q| q.adjustment),
        source_rows,
        securities: stats.securities,
        off_calendar: stats.off_calendar,
        securities_without_events: stats.securities_without_events,
    };
    let prepared = prepare_panel(config, &frame, &loaded.st_events)?;
    Ok(PreparedBatch {
        config: config.clone(),
        selection,
        panel: frame,
        prepared,
        source,
        benchmark: loaded.benchmark,
        store,
    })
}

/// 在给定面板上运行一个因子；不访问数据库、不写盘。
pub fn run(
    config: &ResearchConfig,
    panel: &DataFrame,
    st_events: &[StEvent],
    source: &SourceStats,
    benchmark: &[DailyQuote],
) -> Result<RunResult> {
    config.validate()?;
    let spec = single_spec(config)?;
    let prepared = prepare_panel(config, panel, st_events)?;
    spec.validate_warmup(prepared.factors.warmup_days)?;
    let context = portfolio::prepare_context(config, panel, benchmark)?;
    run_prepared(config, panel, spec, &prepared, source, &context, None)
}

/// ST 屏蔽、股票池、收益标签和审计统计只依赖日期/股票池，所有因子共用。
fn prepare_panel(
    config: &ResearchConfig,
    panel: &DataFrame,
    st_events: &[StEvent],
) -> Result<PreparedPanel> {
    let started = Instant::now();
    eprintln!("[backtest] Sorting panel and applying universe/ST policy...");
    let factors = factors::FactorPanel::prepare(
        panel,
        st_events,
        &config.universe,
        config.start,
        config.end,
    )?;
    let masked = &factors.masked;
    let universe = masked
        .clone()
        .lazy()
        .filter(
            during(schema::PanelColumn::Date.name(), config.start, config.end)
                .and(panel::eligible()),
        )
        .select([
            col(schema::PanelColumn::Date.name()).alias("signal_date"),
            col(schema::PanelColumn::SymbolId.name()),
            col(schema::PanelColumn::Market.name()),
        ])
        .collect()?;
    ensure!(universe.height() > 0, "empty universe");
    let forward_returns = concat(
        PREDICTION_HORIZONS
            .into_iter()
            .map(|horizon| {
                labels::labels(masked, horizon, config.label_lag, config.start, config.end)
                    .map(|frame| frame.lazy())
            })
            .collect::<PolarsResult<Vec<_>>>()?,
        UnionArgs::default(),
    )?
    .collect()?;
    ensure!(
        forward_returns.height() == universe.height() * PREDICTION_HORIZONS.len(),
        "incomplete forward calendar: {} labels for {} universe rows",
        forward_returns.height(),
        universe.height()
    );
    let st_exclusions = masked
        .clone()
        .lazy()
        .filter(during(
            schema::PanelColumn::Date.name(),
            config.start,
            config.end,
        ))
        .group_by([col(schema::PanelColumn::Date.name())])
        .agg([
            col(schema::PanelColumn::ExcludedSt.name())
                .cast(DataType::UInt64)
                .sum()
                .alias("excluded_count"),
            col(schema::PanelColumn::Open.name())
                .count()
                .cast(DataType::UInt64)
                .alias("eligible_count"),
        ])
        .sort([schema::PanelColumn::Date.name()], Default::default())
        .collect()?;
    let excluded_count = st_exclusions
        .column("excluded_count")?
        .u64()?
        .sum()
        .unwrap_or(0);
    let star_securities = universe
        .column(schema::PanelColumn::SymbolId.name())?
        .str()?
        .iter()
        .flatten()
        .filter(|symbol| symbol.starts_with("68"))
        .collect::<HashSet<_>>()
        .len();
    let neutralization =
        if config.industry_neutralization.is_some() || config.market_cap_neutralization {
            Some(neutralize::Context::prepare(
                masked,
                neutralization_spec(config)?,
                config.start,
                config.end,
            )?)
        } else {
            None
        };
    eprintln!(
        "[backtest] Shared panel inputs ready in {:.1}s",
        started.elapsed().as_secs_f64()
    );
    Ok(PreparedPanel {
        factors,
        universe,
        forward_returns,
        st_exclusions,
        excluded_count,
        star_securities,
        neutralization,
    })
}

/// 获取一个因子的原始值，统一执行中性化、指标与组合评估。
fn run_prepared(
    config: &ResearchConfig,
    panel: &DataFrame,
    spec: &'static factors::FactorSpec,
    prepared: &PreparedPanel,
    source: &SourceStats,
    portfolio_context: &portfolio::PortfolioContext<'_>,
    store: Option<&StoredFactors>,
) -> Result<RunResult> {
    config.validate()?;
    let started = Instant::now();
    let (mut factor_frame, provenance) = if let Some(store) = store {
        let (values, version) = factors::store::read_factor(
            &store.connection,
            spec.name,
            config.start,
            config.end,
            &store.calculation_config,
            &store.signal_days,
        )?;
        (
            values,
            format!(
                "factor_source=store\nformula_version={}\ncode_version={}",
                version.formula_version, version.code_version
            ),
        )
    } else {
        (
            prepared.factors.compute(spec)?,
            "factor_source=compute".to_owned(),
        )
    };

    // 入库保留中性化前的原始因子值；只有开启中性化时才多留一份。
    let neutralization_enabled =
        config.industry_neutralization.is_some() || config.market_cap_neutralization;
    let raw_factor_values = neutralization_enabled.then(|| factor_frame.clone());
    let mut neutralization = neutralize::Stats::default();
    if neutralization_enabled {
        let context = prepared
            .neutralization
            .as_ref()
            .context("missing shared neutralization context")?;
        (factor_frame, neutralization) = context.apply(factor_frame)?;
    }
    let star_factor_rows = factor_frame
        .column(schema::PanelColumn::SymbolId.name())?
        .str()?
        .iter()
        .zip(factor_frame.column("value")?.f64()?.iter())
        .filter(|(symbol, value)| {
            symbol.is_some_and(|s| s.starts_with("68")) && value.is_some_and(f64::is_finite)
        })
        .count();
    let input = FactorBacktestInput::new(
        factor_frame,
        prepared.forward_returns.clone(),
        prepared.universe.clone(),
    );
    eprintln!(
        "[backtest] {} computed in {:.1}s; computing factor metrics...",
        spec.name,
        started.elapsed().as_secs_f64()
    );
    let (overall, portfolio) = backtest::evaluate(&input, portfolio_context, &PREDICTION_HORIZONS)?;
    let (yearly, yearly_summary) = if config.yearly {
        run_yearly(config, &input)?
    } else {
        (Vec::new(), None)
    };
    let mut audit = audit_text(
        config,
        spec.name,
        source,
        panel,
        if store.is_some() { None } else { Some(spec) },
        &input,
        &RunStats {
            excluded_count: prepared.excluded_count,
            star_securities: prepared.star_securities,
            star_factor_rows,
            neutralization,
        },
    )?;
    audit.push_str(&format!("\n{provenance}\n"));
    let FactorBacktestInput { factor_values, .. } = input;
    let factor_values = raw_factor_values.unwrap_or(factor_values);
    let factor_id = store
        .map(|store| {
            store.connection.query_row(
                "SELECT factor_id FROM factor_meta WHERE factor_name=?",
                [spec.name],
                |row| row.get(0),
            )
        })
        .transpose()?;
    Ok(RunResult {
        factor_id,
        adjustment_sources: source.adjustment_sources(),
        overall,
        portfolio,
        yearly,
        yearly_summary,
        st_exclusions: prepared.st_exclusions.clone(),
        audit,
        factor_values,
    })
}

/// 构造中性化回归设定；行业列只接受申万三级分类。
fn neutralization_spec(config: &ResearchConfig) -> Result<neutralize::Spec> {
    let industry = config
        .industry_neutralization
        .as_deref()
        .map(|column| match column {
            "industry_l1" => Ok(schema::PanelColumn::IndustryL1),
            "industry_l2" => Ok(schema::PanelColumn::IndustryL2),
            "industry_l3" => Ok(schema::PanelColumn::IndustryL3),
            _ => anyhow::bail!("invalid industry column: {column}"),
        })
        .transpose()?;
    Ok(neutralize::Spec {
        industry,
        market_cap: config.market_cap_neutralization,
    })
}

/// 测试用的单次中性化入口；正式批次使用 PreparedPanel 中的共享上下文。
#[cfg(test)]
fn neutralize_factor(
    values: DataFrame,
    panel: &DataFrame,
    spec: neutralize::Spec,
) -> Result<(DataFrame, neutralize::Stats)> {
    use polars::prelude::{JoinArgs, JoinType};

    let keys = [col("signal_date"), col("symbol_id"), col("market")];
    let mut select = vec![
        col("date").alias("signal_date"),
        col("symbol_id"),
        col("market"),
    ];
    if spec.market_cap {
        schema::ensure_column(panel, schema::PanelColumn::MarketCap)?;
        select.push(col(schema::PanelColumn::MarketCap.name()));
    }
    if let Some(column) = spec.industry {
        schema::ensure_column(panel, column)?;
        select.push(
            polars::prelude::when(col(column.name()).neq(lit("")))
                .then(col(column.name()))
                .otherwise(lit(polars::prelude::NULL))
                .alias(column.name()),
        );
    }
    let joined = values
        .lazy()
        .join(
            panel
                .clone()
                .lazy()
                .filter(panel::eligible())
                .select(select),
            keys.clone(),
            keys,
            JoinArgs::new(JoinType::Inner),
        )
        .collect()?;
    neutralize::apply(joined, spec)
}

fn run_yearly(
    config: &ResearchConfig,
    input: &FactorBacktestInput,
) -> PolarsResult<(Vec<YearlyRun>, Option<DataFrame>)> {
    let mut yearly = Vec::new();
    let mut summaries = Vec::new();
    for year in config.start.year()..=config.end.year() {
        let select = |frame: &DataFrame| -> PolarsResult<DataFrame> {
            frame
                .clone()
                .lazy()
                .filter(during(
                    "signal_date",
                    NaiveDate::from_ymd_opt(year, 1, 1).unwrap(),
                    NaiveDate::from_ymd_opt(year, 12, 31).unwrap(),
                ))
                .collect()
        };
        let output = backtest::run(&FactorBacktestInput::new(
            select(&input.factor_values)?,
            select(&input.forward_returns)?,
            select(&input.universe)?,
        ))?;
        summaries.push(
            output
                .summary
                .clone()
                .lazy()
                .with_column(lit(year).alias("year")),
        );
        yearly.push(YearlyRun { year, output });
    }
    let summary = concat(summaries, UnionArgs::default())?.collect()?;
    Ok((yearly, Some(summary)))
}

fn audit_text(
    config: &ResearchConfig,
    factor_name: &str,
    source: &SourceStats,
    panel: &DataFrame,
    computed: Option<&factors::FactorSpec>,
    input: &FactorBacktestInput,
    stats: &RunStats,
) -> PolarsResult<String> {
    let calendar_days = panel.column(schema::PanelColumn::Date.name())?.n_unique()?;
    let st_policy = if config.universe.exclude_st || config.universe.exclude_delisting {
        "mask all factor input columns before cross-sectional ranks; retain calendar rows and all label prices"
    } else {
        "no ST masking"
    };
    let lines = vec![
        if source.qdata.is_some() { "source=qdata DuckDB; unknown price limits block execution" } else { "source=sources adapters (CQuote + Gildata); no local market files" }.to_owned(),
        format!("factor={factor_name}"),
        format!("build_version={}", env!("PRISMALPHA_BUILD_VERSION")),
        format!("industry_neutralization={}", config.industry_neutralization.as_deref().unwrap_or("none")),
        format!("market_cap_neutralization={}", config.market_cap_neutralization),
        format!("industry_missing_factor_rows={}", stats.neutralization.industry_missing_factor_rows),
        format!("market_cap_missing_factor_rows={}", stats.neutralization.market_cap_missing_factor_rows),
        format!("neutralization_regression_dates={}", stats.neutralization.regression_dates),
        format!("market_cap_singular_dates={}", stats.neutralization.market_cap_singular_dates),
        "neutralization_policy=after raw factor check, before IC and quantiles; per signal date cross-sectional OLS residual on finite eligible factors with enabled industry dummies and log(total market cap); controls fitted jointly with implicit intercept; missing control gives null; no winsorization or standardization; original universe retained for coverage; no portfolio industry or size constraints".to_owned(),
        format!("signal_period={}..{}", config.start, config.end),
        format!("warmup_start={}", if computed.is_some() {config.warmup_start()} else {config.start}),
        format!("required_warmup_trading_days={}", computed.map_or(0,|s|s.warmup_days)),
        format!("label_data_end={}", config.label_data_end()),
        format!("source_rows={}", source.source_rows),
        format!("securities={}", source.securities),
        format!(
            "securities_without_adjustment_events={}",
            source.securities_without_events
        ),
        format!("calendar_days={calendar_days}"),
        format!("off_calendar_rows={}", source.off_calendar),
        format!("universe_rows={}", input.universe.height()),
        format!("exclude_st={}", config.universe.exclude_st),
        format!("exclude_delisting={}", config.universe.exclude_delisting),
        format!("{}={}", if config.universe.exclude_delisting { "risk_excluded_stock_days" } else { "st_excluded_stock_days" }, stats.excluded_count),
        if source.qdata.is_some() { "st_source=security_status effective intervals; no publication dates" } else { "st_source=LC_SpecialTrade + LC_STIBSpecialNotice; effective date and publication date <= signal date; STAR state from explicit historical name changes, not warning announcements" }.to_owned(),
        format!("st_policy={st_policy}"),
        format!(
            "factor_inputs={}",
            computed.map_or(&[][..],|s|s.required_columns)
                .iter()
                .map(|column| column.name())
                .collect::<Vec<_>>()
                .join(" + ")
        ),
        "label_adjustment=asof cumulative factor / warmup-start factor".to_owned(),
        format!("label_lag={}", config.label_lag),
        "return=adjusted open(K+lag) -> adjusted open(K+lag+horizon)".to_owned(),
        format!("adjustment_sources={}", source.adjustment_sources()),
        format!("universe_prefixes={}", config.universe.active_prefixes().join(",")),
        format!("include_star={}", config.universe.include_star),
        format!(
            "star_securities_in_signal_period={}",
            stats.star_securities
        ),
        format!("star_valid_factor_rows={}", stats.star_factor_rows),
        "missing_prices=null; no skipping calendar sessions".to_owned(),
        "factor_statistics_costs=not modeled; portfolio fees are modeled separately".to_owned(),
        format!("portfolio_benchmark={}", config.benchmark),
        format!("portfolio_fee_rate={}", config.fee_rate),
        format!("portfolio_sell_stamp_tax_rate={}", super::config::SELL_STAMP_TAX_RATE),
        "portfolio_period=start..end trading days; first signal close NAV=1; terminal close mark, no liquidation".to_owned(),
        "portfolio_rebalance=every 1/5/10 trading days from first signal; execution at signal+lag open".to_owned(),
        "portfolio_weighting=equal targets after fees; fixed adjusted units between rebalances; sells first, buys scaled to available cash".to_owned(),
        "portfolio_execution=positive open and volume; no buys at upper limit or sells at lower limit; blocked orders expire".to_owned(),
        "portfolio_missing_prices=last known adjusted price; stale_price_count disclosed; blocked sales retain holdings".to_owned(),
        "portfolio_costs=fee_rate * traded value on each side + fixed sell stamp tax on actual sales at all dates; fee/total_fees include both; fractional adjusted units; no slippage, lot size or cash interest".to_owned(),
        "portfolio_turnover=(buy value + sell value) / pretrade opening NAV; fee in initial-capital units".to_owned(),
        "portfolio_statistics=252 trading days/year; volatility ddof=1; Sharpe risk-free rate=0; first NAV row excluded".to_owned(),
        "portfolio_benchmark_policy=price index, no fees; cash until same first execution open, then buy and hold".to_owned(),
        "portfolio_yearly=continuous full-period portfolios, no annual resets; yearly folders contain factor statistics only".to_owned(),
        "rank_icir=rank_ic_mean / rank_ic_std; ddof=1; nonannualized".to_owned(),
        "regression=return ~ intercept + factor; OLS; no controls or weights".to_owned(),
        "regression_t_mean=signed mean of valid daily slope t statistics".to_owned(),
    ];
    Ok(lines.join("\n") + "\n")
}

/// 汇总每个因子每个期限的整体指标；仅保存轻量 summary 表。
pub fn write_batch_summary(
    summaries: &[(String, DataFrame)],
    group: Option<&str>,
    path: &Path,
) -> Result<()> {
    if summaries.is_empty() {
        return Ok(());
    }
    let group = group.unwrap_or("");
    let frames = summaries
        .iter()
        .map(|(factor, summary)| {
            summary.clone().lazy().with_columns([
                lit(factor.as_str()).alias("factor"),
                lit(factor.split_once('.').map_or(group, |(group, _)| group)).alias("factor_group"),
            ])
        })
        .collect::<Vec<_>>();
    let mut combined = concat(frames, UnionArgs::default())?.collect()?;
    write_csv(&mut combined, path)
}

/// 批量运行中失败的因子；没有失败时不生成文件。
pub fn write_batch_failures(failures: &[(String, String)], path: &Path) -> Result<()> {
    if failures.is_empty() {
        return Ok(());
    }
    let mut frame = df!(
        "factor" => failures.iter().map(|(factor, _)| factor.as_str()).collect::<Vec<_>>(),
        "error" => failures.iter().map(|(_, error)| error.as_str()).collect::<Vec<_>>(),
    )?;
    write_csv(&mut frame, path)
}

/// 落盘：因子统计、四张组合表、ST 排除表和审计文本；yearly 额外输出逐年因子统计。
pub fn write(result: &mut RunResult, output_dir: &Path) -> Result<()> {
    fs::create_dir_all(output_dir)
        .with_context(|| format!("failed to create output directory {}", output_dir.display()))?;
    write_evaluation(&mut result.overall, &mut result.portfolio, output_dir)?;
    write_csv(
        &mut result.st_exclusions,
        &output_dir.join("st_exclusions.csv"),
    )?;
    let audit_path = output_dir.join("data_audit.txt");
    fs::write(&audit_path, &result.audit)
        .with_context(|| format!("failed to write {}", audit_path.display()))?;
    for run in &mut result.yearly {
        let dir = output_dir.join(run.year.to_string());
        fs::create_dir_all(&dir)
            .with_context(|| format!("failed to create output directory {}", dir.display()))?;
        write_output(&mut run.output, &dir)?;
    }
    if let Some(summary) = result.yearly_summary.as_mut() {
        write_csv(summary, &output_dir.join("yearly_summary.csv"))?;
    }
    Ok(())
}

pub(super) fn write_evaluation(
    metrics: &mut FactorBacktestOutput,
    portfolio: &mut PortfolioOutput,
    output_dir: &Path,
) -> Result<()> {
    write_output(metrics, output_dir)?;
    for (name, frame) in [
        ("portfolio_daily", &mut portfolio.daily),
        ("benchmark_daily", &mut portfolio.benchmark),
        ("portfolio_summary", &mut portfolio.summary),
        ("rebalance", &mut portfolio.rebalance),
    ] {
        // 逐笔调仓默认不收集；没有明细时不写空文件。
        if name == "rebalance" && frame.height() == 0 {
            continue;
        }
        let started = Instant::now();
        eprintln!("[output] Writing {name}.csv ({} rows)...", frame.height());
        write_csv(frame, &output_dir.join(format!("{name}.csv")))?;
        eprintln!(
            "[output] Wrote {name}.csv in {:.1}s",
            started.elapsed().as_secs_f64()
        );
    }
    Ok(())
}

fn write_output(output: &mut FactorBacktestOutput, dir: &Path) -> Result<()> {
    for (name, frame) in [
        ("summary", &mut output.summary),
        ("ic", &mut output.ic),
        ("quantile_returns", &mut output.quantile_returns),
        ("quantile_summary", &mut output.quantile_summary),
        ("coverage", &mut output.coverage),
    ] {
        write_csv(frame, &dir.join(format!("{name}.csv")))?;
    }
    Ok(())
}

fn write_csv(frame: &mut DataFrame, path: &Path) -> Result<()> {
    let file =
        File::create(path).with_context(|| format!("failed to create {}", path.display()))?;
    CsvWriter::new(file)
        .finish(frame)
        .with_context(|| format!("failed to write {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::{DailyQuote, InstrumentType, Market, SecurityId, TradingLimits},
        research::config::UniversePolicy,
    };
    use polars::prelude::NamedFrom;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn sample_panel(securities: usize, days: usize) -> DataFrame {
        let calendar: Vec<_> = (0..days)
            .map(|i| date(2025, 1, 1) + chrono::Duration::days(i as i64))
            .collect();
        let mut bars = Vec::new();
        for j in 0..securities {
            for (i, &day) in calendar.iter().enumerate() {
                let price = 10.0 + ((i * 7 + j * 5) % 13) as f64;
                bars.push(DailyQuote {
                    security: SecurityId::new(
                        format!("0000{:02}", j + 1),
                        Market::Shenzhen,
                        InstrumentType::Stock,
                    ),
                    date: day,
                    open: Some(price),
                    high: Some(price),
                    low: Some(price),
                    close: Some(price),
                    volume: Some(100.0 + ((i * 5 + j * 3) % 7) as f64),
                    amount: Some(1000.0 + i as f64),
                    vwap: None,
                    outside_universe: false,
                    limits: TradingLimits::default(),
                });
            }
        }
        let (panel, stats) =
            panel::build(&calendar, bars, Vec::new(), Vec::new(), Vec::new()).unwrap();
        assert_eq!(stats.securities, securities);
        panel
    }

    #[test]
    fn run_writes_factor_and_portfolio_outputs() -> Result<()> {
        let days = 40;
        let panel = sample_panel(3, days);
        let config = ResearchConfig {
            factor: Some("alpha101.alpha003".into()),
            factors: Vec::new(),
            factor_group: None,
            start: date(2025, 1, 12),
            end: date(2025, 1, 29),
            warmup_months: 2,
            label_months: 1,
            label_lag: 1,
            universe: UniversePolicy::default(),
            yearly: true,
            write_trades: true,
            output_dir: None,
            benchmark: super::super::config::default_benchmark(),
            fee_rate: 0.0,
            industry_neutralization: None,
            market_cap_neutralization: false,
        };
        let source = SourceStats {
            qdata: None,
            source_rows: 3 * days,
            securities: 3,
            off_calendar: 0,
            securities_without_events: 3,
        };
        let benchmark: Vec<_> = (0..days)
            .map(|i| DailyQuote {
                security: SecurityId::new("000300", Market::Shanghai, InstrumentType::Index),
                date: date(2025, 1, 1) + chrono::Duration::days(i as i64),
                open: Some(100.0),
                close: Some(100.0),
                high: Some(100.0),
                low: Some(100.0),
                volume: Some(1.0),
                amount: Some(100.0),
                vwap: None,
                outside_universe: false,
                limits: TradingLimits::default(),
            })
            .collect();
        let mut result = run(&config, &panel, &[], &source, &benchmark)?;
        assert_eq!(result.portfolio.daily.height(), 18 * 30);
        assert_eq!(result.portfolio.benchmark.height(), 18);
        assert_eq!(result.portfolio.summary.height(), 30);
        assert_eq!(result.overall.summary.height(), 3);
        let count = result
            .overall
            .summary
            .column("rank_ic_count")?
            .u64()?
            .get(0)
            .unwrap();
        assert!(count > 0);
        assert_eq!(result.yearly.len(), 1);
        assert_eq!(result.yearly[0].year, 2025);
        assert!(result.yearly_summary.is_some());
        assert!(result.st_exclusions.height() > 0);
        assert!(result.audit.contains("factor=alpha101.alpha003"));
        assert!(result.audit.contains("label_lag=1"));
        assert!(
            result
                .audit
                .contains("portfolio_sell_stamp_tax_rate=0.0005")
        );
        let dir = std::env::temp_dir().join(format!(
            "prismalpha-portfolio-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        write(&mut result, &dir)?;
        for (name, rows) in [
            ("portfolio_daily", 18 * 30),
            ("benchmark_daily", 18),
            ("portfolio_summary", 30),
            ("rebalance", result.portfolio.rebalance.height()),
        ] {
            let text = fs::read_to_string(dir.join(format!("{name}.csv")))?;
            assert_eq!(text.lines().count(), rows + 1, "{name}");
        }
        assert!(dir.join("2025/summary.csv").is_file());
        assert!(dir.join("yearly_summary.csv").is_file());
        fs::remove_dir_all(dir)?;
        let mut neutral_config = config.clone();
        neutral_config.industry_neutralization = Some("industry_l1".into());
        let mut neutral_panel = panel.clone();
        let industries: Vec<_> = neutral_panel
            .column("symbol_id")?
            .str()?
            .iter()
            .map(|symbol| {
                if symbol == Some("000003") {
                    None
                } else {
                    Some("X")
                }
            })
            .collect();
        neutral_panel
            .with_column(polars::prelude::Series::new("industry_l1".into(), industries).into())?;
        let neutral = run(&neutral_config, &neutral_panel, &[], &source, &benchmark)?;
        assert!(
            neutral
                .audit
                .contains("industry_neutralization=industry_l1")
        );
        assert!(!neutral.audit.contains("industry_missing_factor_rows=0\n"));
        assert!(
            neutral
                .overall
                .coverage
                .column("universe_count")?
                .u64()?
                .into_no_null_iter()
                .all(|v| v == 3)
        );
        assert!(
            neutral
                .overall
                .coverage
                .column("factor_count")?
                .u64()?
                .into_no_null_iter()
                .all(|v| v <= 2)
        );
        assert!(
            neutral
                .overall
                .coverage
                .column("factor_count")?
                .u64()?
                .into_no_null_iter()
                .any(|v| v == 2)
        );
        Ok(())
    }

    #[test]
    fn industry_regression_uses_eligible_daily_peers_and_preserves_missing_values() -> Result<()> {
        let dates = vec![date(2025, 1, 1); 6]
            .into_iter()
            .chain([date(2025, 1, 2); 2])
            .collect::<Vec<_>>();
        let symbols = ["A", "B", "C", "D", "E", "F", "A", "B"];
        let values = polars::prelude::df!("signal_date" => dates.clone(), "symbol_id" => symbols,
            "market" => ["XSHE"; 8], "value" => [1.0, 3.0, 9.0, 1000.0, 5.0, f64::NAN, 10.0, 14.0])?;
        for industry in ["industry_l1", "industry_l2", "industry_l3"] {
            let panel = polars::prelude::df!("date" => dates.clone(), "symbol_id" => symbols,
                "market" => ["XSHE"; 8], "open" => [Some(1.0), Some(1.0), Some(1.0), None, Some(1.0), Some(1.0), Some(1.0), Some(1.0)],
                industry => [Some("X"), Some("X"), Some("Y"), Some("X"), None, Some("X"), Some("X"), Some("X")])?;
            let column = match industry {
                "industry_l1" => schema::PanelColumn::IndustryL1,
                "industry_l2" => schema::PanelColumn::IndustryL2,
                "industry_l3" => schema::PanelColumn::IndustryL3,
                _ => unreachable!(),
            };
            let spec = neutralize::Spec {
                industry: Some(column),
                market_cap: false,
            };
            let (neutral, stats) = neutralize_factor(values.clone(), &panel, spec)?;
            assert_eq!(stats.industry_missing_factor_rows, 1);
            let neutral = neutral
                .lazy()
                .sort(["signal_date", "symbol_id"], Default::default())
                .collect()?;
            let actual: Vec<_> = neutral.column("value")?.f64()?.iter().collect();
            assert_eq!(
                actual,
                [
                    Some(-1.0),
                    Some(1.0),
                    Some(0.0),
                    None,
                    None,
                    Some(-2.0),
                    Some(2.0)
                ]
            );
        }
        Ok(())
    }

    #[test]
    fn market_cap_neutralization_joins_log_cap_and_excludes_missing() -> Result<()> {
        let day = date(2025, 1, 1);
        let symbols = ["A", "B", "C", "D"];
        let values = polars::prelude::df!(
            "signal_date" => [day; 4], "symbol_id" => symbols,
            "market" => ["XSHE"; 4], "value" => [1.0, 3.0, 5.0, 7.0]
        )?;
        let panel = polars::prelude::df!(
            "date" => [day; 4], "symbol_id" => symbols, "market" => ["XSHE"; 4],
            "open" => [Some(1.0); 4],
            "market_cap" => [Some(1.0), Some(2.0), None, Some(4.0)]
        )?;
        let (neutral, stats) = neutralize_factor(
            values,
            &panel,
            neutralize::Spec {
                industry: None,
                market_cap: true,
            },
        )?;
        assert_eq!(stats.market_cap_missing_factor_rows, 1);
        let neutral = neutral
            .lazy()
            .sort(["symbol_id"], Default::default())
            .collect()?;
        let actual: Vec<_> = neutral.column("value")?.f64()?.iter().collect();
        for (actual, expected) in actual
            .iter()
            .zip([1.0 / 3.0, -2.0 / 3.0, f64::NAN, 1.0 / 3.0])
        {
            match actual {
                Some(actual) => assert!((*actual - expected).abs() < 1e-12),
                None => assert!(expected.is_nan()),
            }
        }
        Ok(())
    }

    #[test]
    fn warmup_counts_unique_dates_before_start_and_rejects_short_history() -> Result<()> {
        let mut config: ResearchConfig =
            toml::from_str("factor='alpha101.alpha019'\nstart='2025-09-08'\nend='2025-09-09'")?;
        let frame = sample_panel(3, 270);
        let prepared = prepare_panel(&config, &frame, &[])?;
        assert_eq!(prepared.factors.warmup_days, 250);
        for name in factors::names() {
            let spec = factors::lookup(name).unwrap();
            assert!(spec.validate_warmup(spec.warmup_days).is_ok());
            if spec.warmup_days > 0 {
                assert!(spec.validate_warmup(spec.warmup_days - 1).is_err());
            }
        }
        factors::ALPHA019.validate_warmup(prepared.factors.warmup_days)?;
        config.start -= chrono::Duration::days(1);
        let prepared = prepare_panel(&config, &frame, &[])?;
        assert_eq!(prepared.factors.warmup_days, 249);
        let source = SourceStats {
            qdata: None,
            source_rows: frame.height(),
            securities: 3,
            off_calendar: 0,
            securities_without_events: 3,
        };
        let error = run(&config, &frame, &[], &source, &[]).err().unwrap();
        assert!(
            error
                .to_string()
                .contains("alpha101.alpha019 requires 250 warmup trading days")
        );
        assert!(error.to_string().contains("got 249"));
        Ok(())
    }

    #[test]
    fn prepared_panel_runs_multiple_factors() -> Result<()> {
        let days = 40;
        let panel = sample_panel(3, days);
        let config = ResearchConfig {
            factor: None,
            factors: Vec::new(),
            factor_group: None,
            start: date(2025, 1, 25),
            end: date(2025, 1, 29),
            warmup_months: 2,
            label_months: 1,
            label_lag: 1,
            universe: UniversePolicy::default(),
            yearly: false,
            write_trades: false,
            output_dir: None,
            benchmark: super::super::config::default_benchmark(),
            fee_rate: 0.0,
            industry_neutralization: None,
            market_cap_neutralization: false,
        };
        let source = SourceStats {
            qdata: None,
            source_rows: 3 * days,
            securities: 3,
            off_calendar: 0,
            securities_without_events: 3,
        };
        let benchmark: Vec<_> = (0..days)
            .map(|i| DailyQuote {
                security: SecurityId::new("000300", Market::Shanghai, InstrumentType::Index),
                date: date(2025, 1, 1) + chrono::Duration::days(i as i64),
                open: Some(100.0),
                close: Some(100.0),
                high: Some(100.0),
                low: Some(100.0),
                volume: Some(1.0),
                amount: Some(100.0),
                vwap: None,
                outside_universe: false,
                limits: TradingLimits::default(),
            })
            .collect();
        let prepared = prepare_panel(&config, &panel, &[])?;
        let context = portfolio::prepare_context(&config, &panel, &benchmark)?;
        let history = panel
            .clone()
            .lazy()
            .filter(col("date").lt_eq(lit(config.end)))
            .collect()?;
        let standalone = factors::FactorPanel::prepare(
            &history,
            &[],
            &config.universe,
            config.start,
            config.end,
        )?;
        assert!(
            prepare_panel(&config, &history, &[])
                .err()
                .unwrap()
                .to_string()
                .contains("incomplete forward calendar")
        );
        for name in ["alpha101.alpha001", "alpha101.alpha003"] {
            let spec = factors::lookup(name).unwrap();
            let result = run_prepared(&config, &panel, spec, &prepared, &source, &context, None)?;
            assert!(
                standalone
                    .compute(spec)?
                    .equals_missing(&result.factor_values)
            );
            assert!(result.audit.contains(&format!("factor={name}")));
            assert_eq!(result.overall.summary.height(), 3);
        }
        Ok(())
    }

    #[test]
    fn batch_summary_and_failures_include_factor_names() -> Result<()> {
        let summary = df!(
            "horizon" => [1u32, 5, 10],
            "rank_ic_mean" => [Some(0.1), Some(0.2), Some(0.3)],
        )?;
        let dir = std::env::temp_dir().join(format!(
            "prismalpha-batch-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        fs::create_dir_all(&dir)?;
        let summary_path = dir.join("batch_summary.csv");
        write_batch_summary(
            &[("alpha101.alpha001".to_owned(), summary)],
            Some("alpha101"),
            &summary_path,
        )?;
        let text = fs::read_to_string(&summary_path)?;
        assert!(text.contains("alpha101.alpha001"));
        assert!(text.contains("alpha101"));

        let failures_path = dir.join("batch_failures.csv");
        write_batch_failures(
            &[("alpha101.alpha002".to_owned(), "boom".to_owned())],
            &failures_path,
        )?;
        let text = fs::read_to_string(&failures_path)?;
        assert!(text.contains("alpha101.alpha002"));
        assert!(text.contains("boom"));
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn unknown_factor_is_rejected() {
        let panel = sample_panel(1, 15);
        let config = ResearchConfig {
            factor: Some("alpha999".into()),
            factors: Vec::new(),
            factor_group: None,
            start: date(2025, 1, 2),
            end: date(2025, 1, 10),
            warmup_months: 2,
            label_months: 1,
            label_lag: 1,
            universe: UniversePolicy::default(),
            yearly: false,
            write_trades: false,
            output_dir: None,
            benchmark: super::super::config::default_benchmark(),
            fee_rate: 0.0,
            industry_neutralization: None,
            market_cap_neutralization: false,
        };
        let source = SourceStats {
            qdata: None,
            source_rows: 15,
            securities: 1,
            off_calendar: 0,
            securities_without_events: 1,
        };
        let error = run(&config, &panel, &[], &source, &[]).err().unwrap();
        assert!(error.to_string().contains("unknown factor: alpha999"));
    }

    #[test]
    fn csv_errors_keep_path_and_io_cause() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"));
        let error = write_csv(&mut DataFrame::empty(), path).unwrap_err();
        assert!(error.to_string().contains(&path.display().to_string()));
        assert!(error.downcast_ref::<std::io::Error>().is_some());
    }
}
