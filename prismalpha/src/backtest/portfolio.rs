//! 固定周期分组持仓回测。每日收盘估值，信号延后 lag 个交易日在开盘执行。
//! 首个信号日净值为 1；区间为 start..end，期末不强制清仓。
//! 股数使用同一复权基准下的份额；只交易目标差额，费用从现金扣除。

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use polars::prelude::{DataFrame, df};
use rayon::prelude::*;

use crate::{
    backtest::{FactorBacktestInput, PREDICTION_HORIZONS, assign_quantiles},
    data::schema::PanelColumn,
    domain::{DailyQuote, InstrumentType, SecurityId},
};

/// 所有回测日期统一使用的卖出印花税率，不按历史日期切换。
pub const SELL_STAMP_TAX_RATE: f64 = 0.0005;

/// 组合执行参数与因子选择、预热和中性化无关。
pub struct PortfolioConfig {
    pub start: NaiveDate,
    pub end: NaiveDate,
    pub label_lag: u32,
    pub benchmark: String,
    pub fee_rate: f64,
    pub write_trades: bool,
}

impl PortfolioConfig {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.start <= self.end, "start must not be after end");
        ensure!(
            self.fee_rate.is_finite()
                && self.fee_rate >= 0.0
                && self.fee_rate + SELL_STAMP_TAX_RATE < 1.0,
            "fee_rate must be finite and nonnegative; fee_rate + sell stamp tax must be below 1"
        );
        ensure!(
            SecurityId::parse_with_type(&self.benchmark, InstrumentType::Index).is_ok(),
            "benchmark must be a full index code, e.g. 000300.XSHG"
        );
        ensure!(self.label_lag >= 1, "label lag must be positive");
        Ok(())
    }
}

/// 可直接供 Python 绘制净值、回撤、基准对比，并追溯调仓。
pub struct PortfolioOutput {
    pub daily: DataFrame,
    pub benchmark: DataFrame,
    pub summary: DataFrame,
    pub rebalance: DataFrame,
}

/// 与因子无关的组合行情、交易日和基准输出；整批因子只构建一次。
pub struct PortfolioContext<'a> {
    config: PortfolioConfig,
    quotes: BTreeMap<NaiveDate, BTreeMap<Security<'a>, Quote>>,
    dates: Vec<NaiveDate>,
    primary_benchmark_nav_end: f64,
    benchmark: DataFrame,
}

struct PortfolioSeries<'a> {
    daily: Vec<Daily>,
    rebalances: Vec<Rebalance<'a>>,
    summary: DataFrame,
}

type Security<'a> = (&'a str, &'a str);

#[derive(Clone, Copy, Default)]
struct Quote {
    open: Option<f64>,
    close: Option<f64>,
    can_buy: bool,
    can_sell: bool,
}

struct Position {
    quantity: f64,
    mark: f64,
}

struct Daily {
    date: NaiveDate,
    horizon: u32,
    quantile: u32,
    daily_return: f64,
    nav: f64,
    drawdown: f64,
    holding_count: u64,
    cash_weight: f64,
    turnover: f64,
    fee: f64,
    stale_price_count: u64,
}

struct Trade<'a> {
    security: Security<'a>,
    before_weight: f64,
    target_weight: f64,
    after_weight: f64,
    quantity_delta: f64,
    traded_value: f64,
    fee: f64,
    status: &'static str,
}

struct Rebalance<'a> {
    date: NaiveDate,
    signal_date: NaiveDate,
    horizon: u32,
    quantile: u32,
    trade: Trade<'a>,
}

/// prices 必须包含完整交易日历，使用未经过 ST 屏蔽的执行价和估值价。
/// 空组持有现金；买单失败留现金，卖单失败保留持仓；未成交订单不跨日重试。
/// 停牌/缺价的持仓按最后已知复权价估值，并通过 stale_price_count 披露。
pub fn run(
    config: impl Into<PortfolioConfig>,
    prices: &DataFrame,
    input: &FactorBacktestInput,
    benchmark: &[DailyQuote],
) -> Result<PortfolioOutput> {
    run_horizons(config, prices, input, benchmark, &PREDICTION_HORIZONS)
}

/// 外部模型可以只模拟其选定的调仓周期，沿用同一成交与费用逻辑。
pub fn run_horizons(
    config: impl Into<PortfolioConfig>,
    prices: &DataFrame,
    input: &FactorBacktestInput,
    benchmark: &[DailyQuote],
    horizons: &[u32],
) -> Result<PortfolioOutput> {
    input.validate()?;
    let context = prepare_context(config, prices, benchmark)?;
    let assigned = assign_quantiles(input)?;
    run_with_assigned(&context, input, horizons, assigned)
}

/// 预先构建与因子无关的组合上下文。
pub fn prepare_context<'a>(
    config: impl Into<PortfolioConfig>,
    prices: &'a DataFrame,
    benchmark: &[DailyQuote],
) -> Result<PortfolioContext<'a>> {
    let config = config.into();
    config.validate()?;
    let mut quotes = BTreeMap::<NaiveDate, BTreeMap<Security<'_>, Quote>>::new();
    let symbols = prices.column(PanelColumn::SymbolId.name())?.str()?;
    let markets = prices.column(PanelColumn::Market.name())?.str()?;
    let opens = prices.column(PanelColumn::ExecutionOpen.name())?.f64()?;
    let closes = prices.column(PanelColumn::AdjustedClose.name())?.f64()?;
    let buys = prices.column(PanelColumn::CanBuy.name())?.bool()?;
    let sells = prices.column(PanelColumn::CanSell.name())?.bool()?;
    for (i, date) in prices
        .column(PanelColumn::Date.name())?
        .date()?
        .as_date_iter()
        .enumerate()
    {
        let date = date.context("null price date")?;
        if date < config.start || date > config.end {
            continue;
        }
        let key = (
            symbols.get(i).context("null price symbol")?,
            markets.get(i).context("null price market")?,
        );
        ensure!(
            !key.0.is_empty() && !key.1.is_empty(),
            "empty price identifier"
        );
        let quote = Quote {
            open: opens.get(i),
            close: closes.get(i),
            can_buy: buys.get(i).context("null can_buy")?,
            can_sell: sells.get(i).context("null can_sell")?,
        };
        ensure!(
            [quote.open, quote.close]
                .into_iter()
                .flatten()
                .all(|p| p.is_finite() && p > 0.0),
            "invalid price for {}.{} on {date}",
            key.0,
            key.1
        );
        ensure!(
            quotes.entry(date).or_default().insert(key, quote).is_none(),
            "duplicate price for {}.{} on {date}",
            key.0,
            key.1
        );
    }
    let dates: Vec<_> = quotes.keys().copied().collect();
    ensure!(
        dates.len() > config.label_lag as usize,
        "portfolio period must contain more than lag trading days"
    );
    let primary_benchmark_nav = benchmark_nav(&config, &config.benchmark, &dates, benchmark)?;
    let primary_benchmark_nav_end = *primary_benchmark_nav.last().unwrap();

    let mut benchmark_codes = vec![config.benchmark.clone()];
    for bar in benchmark {
        ensure!(
            bar.security.instrument_type == InstrumentType::Index,
            "unexpected benchmark instrument"
        );
        let code = bar.security.full_code();
        if !benchmark_codes.contains(&code) {
            benchmark_codes.push(code);
        }
    }
    let mut benchmark_output = DataFrame::default();
    for code in benchmark_codes {
        let nav = if code == config.benchmark {
            primary_benchmark_nav.clone()
        } else {
            benchmark_nav(&config, &code, &dates, benchmark)?
        };
        let returns: Vec<_> = nav
            .iter()
            .enumerate()
            .map(|(i, value)| value / if i == 0 { 1.0 } else { nav[i - 1] } - 1.0)
            .collect();
        benchmark_output.vstack_mut(&df!("date" => dates.clone(),
            "benchmark" => vec![code.as_str(); nav.len()], "daily_return" => returns, "nav" => nav)?)?;
    }
    Ok(PortfolioContext {
        config,
        quotes,
        dates,
        primary_benchmark_nav_end,
        benchmark: benchmark_output,
    })
}

/// 使用共享行情上下文和已计算的分组执行组合模拟。
pub(super) fn run_with_assigned(
    context: &PortfolioContext<'_>,
    input: &FactorBacktestInput,
    horizons: &[u32],
    assigned: DataFrame,
) -> Result<PortfolioOutput> {
    ensure!(
        !horizons.is_empty() && horizons.iter().all(|h| *h > 0),
        "rebalance horizons must be nonempty and positive"
    );
    let config = &context.config;
    let quotes = &context.quotes;
    let dates = &context.dates;
    let primary_benchmark_nav_end = context.primary_benchmark_nav_end;
    let started = std::time::Instant::now();
    eprintln!("[portfolio] Building groups from shared quantiles...");
    let symbols = assigned.column("symbol_id")?.str()?;
    let markets = assigned.column("market")?.str()?;
    let quantiles = assigned.column("quantile")?.u32()?;
    let mut groups = BTreeMap::<(NaiveDate, u32), BTreeSet<Security<'_>>>::new();
    for (i, date) in assigned
        .column("signal_date")?
        .date()?
        .as_date_iter()
        .enumerate()
    {
        if let Some(quantile) = quantiles.get(i) {
            groups
                .entry((date.context("null signal date")?, quantile))
                .or_default()
                .insert((
                    symbols.get(i).context("null factor symbol")?,
                    markets.get(i).context("null factor market")?,
                ));
        }
    }
    eprintln!(
        "[portfolio] Built {} groups in {:.1}s",
        groups.len(),
        started.elapsed().as_secs_f64()
    );
    // 3 个期限 × 10 个分组互相独立；按任务并行模拟，收集顺序与原来的
    // horizon/quantile 循环一致，后续排序保证最终输出确定。
    let tasks: Vec<(u32, u32)> = horizons
        .iter()
        .copied()
        .flat_map(|horizon| (1..=input.quantiles as u32).map(move |quantile| (horizon, quantile)))
        .collect();
    let started = std::time::Instant::now();
    let series: Vec<PortfolioSeries<'_>> = tasks
        .par_iter()
        .map(|&(horizon, quantile)| {
            simulate_series(
                config,
                dates,
                quotes,
                &groups,
                horizon,
                quantile,
                primary_benchmark_nav_end,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let mut daily = Vec::new();
    let mut rebalances = Vec::new();
    let mut summaries = Vec::new();
    for series in series {
        daily.extend(series.daily);
        rebalances.extend(series.rebalances);
        summaries.push(series.summary);
    }
    eprintln!(
        "[portfolio] Simulated {} portfolios in {:.1}s",
        tasks.len(),
        started.elapsed().as_secs_f64()
    );
    if config.write_trades {
        eprintln!(
            "[portfolio] Formatting {} daily rows and {} rebalance rows...",
            daily.len(),
            rebalances.len()
        );
    } else {
        eprintln!(
            "[portfolio] Formatting {} daily rows (trade details disabled)...",
            daily.len()
        );
    }
    let daily = df!(
        "date" => daily.iter().map(|r| r.date).collect::<Vec<_>>(),
        "horizon" => daily.iter().map(|r| r.horizon).collect::<Vec<_>>(),
        "quantile" => daily.iter().map(|r| r.quantile).collect::<Vec<_>>(),
        "daily_return" => daily.iter().map(|r| r.daily_return).collect::<Vec<_>>(),
        "nav" => daily.iter().map(|r| r.nav).collect::<Vec<_>>(),
        "drawdown" => daily.iter().map(|r| r.drawdown).collect::<Vec<_>>(),
        "holding_count" => daily.iter().map(|r| r.holding_count).collect::<Vec<_>>(),
        "cash_weight" => daily.iter().map(|r| r.cash_weight).collect::<Vec<_>>(),
        "turnover" => daily.iter().map(|r| r.turnover).collect::<Vec<_>>(),
        "fee" => daily.iter().map(|r| r.fee).collect::<Vec<_>>(),
        "stale_price_count" => daily.iter().map(|r| r.stale_price_count).collect::<Vec<_>>()
    )?
    .sort(["date", "horizon", "quantile"], Default::default())?;
    let benchmark = context.benchmark.clone();
    let rebalance = if rebalances.is_empty() {
        DataFrame::empty()
    } else {
        df!(
            "date" => rebalances.iter().map(|r| r.date).collect::<Vec<_>>(),
            "signal_date" => rebalances.iter().map(|r| r.signal_date).collect::<Vec<_>>(),
            "horizon" => rebalances.iter().map(|r| r.horizon).collect::<Vec<_>>(),
            "quantile" => rebalances.iter().map(|r| r.quantile).collect::<Vec<_>>(),
            "symbol_id" => rebalances.iter().map(|r| r.trade.security.0).collect::<Vec<_>>(),
            "market" => rebalances.iter().map(|r| r.trade.security.1).collect::<Vec<_>>(),
            "before_weight" => rebalances.iter().map(|r| r.trade.before_weight).collect::<Vec<_>>(),
            "target_weight" => rebalances.iter().map(|r| r.trade.target_weight).collect::<Vec<_>>(),
            "after_weight" => rebalances.iter().map(|r| r.trade.after_weight).collect::<Vec<_>>(),
            "quantity_delta" => rebalances.iter().map(|r| r.trade.quantity_delta).collect::<Vec<_>>(),
            "traded_value" => rebalances.iter().map(|r| r.trade.traded_value).collect::<Vec<_>>(),
            "fee" => rebalances.iter().map(|r| r.trade.fee).collect::<Vec<_>>(),
            "status" => rebalances.iter().map(|r| r.trade.status).collect::<Vec<_>>()
        )?
        .sort(
            ["date", "horizon", "quantile", "symbol_id", "market"],
            Default::default(),
        )?
    };
    let mut summary = summaries.remove(0);
    for frame in summaries {
        summary.vstack_mut(&frame)?;
    }
    Ok(PortfolioOutput {
        daily,
        benchmark,
        summary,
        rebalance,
    })
}

/// 模拟一个 (horizon, quantile) 组合；各任务互不共享可变状态，可并行运行。
fn simulate_series<'a>(
    config: &PortfolioConfig,
    dates: &[NaiveDate],
    quotes: &BTreeMap<NaiveDate, BTreeMap<Security<'a>, Quote>>,
    groups: &BTreeMap<(NaiveDate, u32), BTreeSet<Security<'a>>>,
    horizon: u32,
    quantile: u32,
    primary_benchmark_nav: f64,
) -> Result<PortfolioSeries<'a>> {
    let lag = config.label_lag as usize;
    let empty = BTreeSet::new();
    let mut positions = BTreeMap::<Security<'a>, Position>::new();
    let mut cash = 1.0;
    let mut previous_nav = 1.0;
    let mut peak = 1.0_f64;
    let mut daily = Vec::with_capacity(dates.len());
    let mut rebalances = Vec::new();
    for (i, &date) in dates.iter().enumerate() {
        let today = &quotes[&date];
        for (key, position) in &mut positions {
            if let Some(open) = today.get(key).and_then(|q| q.open) {
                position.mark = open;
            }
        }
        let mut turnover = 0.0;
        let mut fee = 0.0;
        if i >= lag && (i - lag).is_multiple_of(horizon as usize) {
            let signal_date = dates[i - lag];
            let targets = groups.get(&(signal_date, quantile)).unwrap_or(&empty);
            let (traded, paid, trades) =
                rebalance(&mut positions, &mut cash, today, targets, config.fee_rate)?;
            turnover = traded;
            fee = paid;
            if config.write_trades {
                rebalances.extend(trades.into_iter().map(|trade| Rebalance {
                    date,
                    signal_date,
                    horizon,
                    quantile,
                    trade,
                }));
            }
        }
        let mut stale_price_count = 0;
        for (key, position) in &mut positions {
            if let Some(close) = today.get(key).and_then(|q| q.close) {
                position.mark = close;
            } else {
                stale_price_count += 1;
            }
        }
        let nav = cash + positions.values().map(|p| p.quantity * p.mark).sum::<f64>();
        ensure!(
            nav.is_finite() && nav > 0.0,
            "invalid portfolio NAV on {date}"
        );
        let daily_return = nav / previous_nav - 1.0;
        ensure!(
            daily_return.is_finite(),
            "invalid portfolio return on {date}"
        );
        peak = peak.max(nav);
        daily.push(Daily {
            date,
            horizon,
            quantile,
            daily_return,
            nav,
            drawdown: nav / peak - 1.0,
            holding_count: positions.len() as u64,
            cash_weight: cash / nav,
            turnover,
            fee,
            stale_price_count,
        });
        previous_nav = nav;
    }
    let summary = summary(&daily, primary_benchmark_nav)?;
    Ok(PortfolioSeries {
        daily,
        rebalances,
        summary,
    })
}

fn rebalance<'a>(
    positions: &mut BTreeMap<Security<'a>, Position>,
    cash: &mut f64,
    quotes: &BTreeMap<Security<'a>, Quote>,
    targets: &BTreeSet<Security<'a>>,
    fee_rate: f64,
) -> Result<(f64, f64, Vec<Trade<'a>>)> {
    let equity = *cash + positions.values().map(|p| p.quantity * p.mark).sum::<f64>();
    ensure!(
        equity.is_finite() && equity > 0.0,
        "invalid opening portfolio equity"
    );
    let weight = if targets.is_empty() {
        0.0
    } else {
        1.0 / targets.len() as f64
    };
    let keys: BTreeSet<_> = positions.keys().chain(targets.iter()).copied().collect();
    // 同一次调仓的行情、当前市值和目标权重不变，只查询一次。
    let orders: Vec<_> = keys
        .into_iter()
        .map(|key| {
            let quote = quotes.get(&key).copied().unwrap_or_default();
            let before = positions.get(&key).map_or(0.0, |p| p.quantity * p.mark);
            let target_weight = if targets.contains(&key) { weight } else { 0.0 };
            (key, quote, before, target_weight)
        })
        .collect();
    // 求解费用后的目标净资产，使可正常成交的组合在扣费后仍然等权。
    // 手续费是分段线性函数：每只股票只在 B = before / target_weight 处改变
    // 买卖方向。方向不变的一段内 fees(B) = slope * B + constant，所以
    // B + fees(B) = equity 是一元一次方程，可以直接解出，无需二分。
    // 先按 B = equity 分类并求解，再检查解出的 B 是否让某些股票越过分界点；
    // 越过就翻转并重解。B 只会下降，且每次至少翻转一个买单，因此最多
    // orders.len() + 1 轮收敛；正常组合通常 1-2 轮。
    let sell_fee_rate = fee_rate + SELL_STAMP_TAX_RATE;
    let mut budget = equity;
    let mut converged = false;
    for _ in 0..=orders.len() {
        let mut slope = 0.0;
        let mut constant = 0.0;
        for (_, quote, before, target_weight) in &orders {
            let delta = budget * target_weight - before;
            if quote.open.is_some() && delta > 0.0 && quote.can_buy {
                slope += target_weight * fee_rate;
                constant -= before * fee_rate;
            } else if quote.open.is_some() && delta < 0.0 && quote.can_sell {
                slope -= target_weight * sell_fee_rate;
                constant += before * sell_fee_rate;
            }
        }
        let next = ((equity - constant) / (1.0 + slope)).clamp(0.0, equity);
        if (next - budget).abs() <= 1e-12 * equity.max(1.0) {
            budget = next;
            converged = true;
            break;
        }
        budget = next;
    }
    debug_assert!(converged, "rebalance budget solve did not converge");
    let mut trades = Vec::new();
    let mut buys = Vec::new();
    for (key, quote, before, target_weight) in orders {
        let delta = budget * target_weight - before;
        let mut trade = Trade {
            security: key,
            before_weight: before / equity,
            target_weight,
            after_weight: 0.0,
            quantity_delta: 0.0,
            traded_value: 0.0,
            fee: 0.0,
            status: "unchanged",
        };
        if delta < -equity * 1e-12 {
            if let Some(open) = quote.open.filter(|_| quote.can_sell) {
                trade.quantity_delta = delta / open;
                trade.traded_value = -delta;
                trade.fee = -delta * sell_fee_rate;
                trade.status = "filled";
                positions.get_mut(&key).unwrap().quantity = budget * target_weight / open;
                *cash += -delta - trade.fee;
            } else {
                trade.status = "blocked_sell";
            }
        } else if delta > equity * 1e-12 {
            if let Some(open) = quote.open.filter(|_| quote.can_buy) {
                buys.push((trades.len(), open, delta));
            } else {
                trade.status = "blocked_buy";
            }
        }
        trades.push(trade);
    }
    // 先卖后买；费用及无法卖出的仓位减少可用现金，买单按同一比例缩减。
    let needed = buys
        .iter()
        .map(|(_, _, value)| value * (1.0 + fee_rate))
        .sum::<f64>();
    let scale = if needed > 0.0 {
        (*cash / needed).clamp(0.0, 1.0)
    } else {
        0.0
    };
    for (i, open, desired) in buys {
        let trade = &mut trades[i];
        trade.traded_value = desired * scale;
        trade.fee = trade.traded_value * fee_rate;
        trade.quantity_delta = trade.traded_value / open;
        trade.status = if scale < 1.0 - 1e-12 {
            "partial"
        } else {
            "filled"
        };
        positions
            .entry(trade.security)
            .or_insert(Position {
                quantity: 0.0,
                mark: open,
            })
            .quantity += trade.quantity_delta;
        *cash -= trade.traded_value + trade.fee;
    }
    ensure!(*cash >= -equity * 1e-10, "rebalance overspent cash");
    *cash = cash.max(0.0);
    positions.retain(|_, p| p.quantity > 0.0);
    let fee = trades.iter().map(|t| t.fee).sum::<f64>();
    let turnover = trades.iter().map(|t| t.traded_value).sum::<f64>() / equity;
    for trade in &mut trades {
        trade.after_weight = positions
            .get(&trade.security)
            .map_or(0.0, |p| p.quantity * p.mark)
            / (equity - fee);
    }
    Ok((turnover, fee, trades))
}

fn benchmark_nav(
    config: &PortfolioConfig,
    code: &str,
    dates: &[NaiveDate],
    bars: &[DailyQuote],
) -> Result<Vec<f64>> {
    let benchmark = SecurityId::parse_with_type(code, InstrumentType::Index)?;
    let mut quotes = BTreeMap::new();
    for bar in bars.iter().filter(|bar| bar.security == benchmark) {
        ensure!(
            quotes.insert(bar.date, bar).is_none(),
            "duplicate benchmark date {}",
            bar.date
        );
    }
    let lag = config.label_lag as usize;
    let entry = quotes
        .get(&dates[lag])
        .with_context(|| format!("missing benchmark entry on {}", dates[lag]))?
        .open
        .with_context(|| format!("missing benchmark entry price on {}", dates[lag]))?;
    ensure!(
        entry.is_finite() && entry > 0.0,
        "invalid benchmark entry price"
    );
    dates
        .iter()
        .enumerate()
        .map(|(i, date)| {
            if i < lag {
                return Ok(1.0);
            }
            let close = quotes
                .get(date)
                .with_context(|| format!("missing benchmark close on {date}"))?
                .close
                .with_context(|| format!("missing benchmark close price on {date}"))?;
            ensure!(
                close.is_finite() && close > 0.0,
                "invalid benchmark close on {date}"
            );
            let nav = close / entry;
            ensure!(
                nav.is_finite() && nav > 0.0,
                "invalid benchmark NAV on {date}"
            );
            Ok(nav)
        })
        .collect()
}

fn summary(rows: &[Daily], benchmark_nav: f64) -> Result<DataFrame> {
    let last = rows.last().context("empty portfolio series")?;
    // 首行是初始净值基点，不计入收益样本；现金等待日计入。
    let count = rows.len() - 1;
    let mean = rows[1..].iter().map(|r| r.daily_return).sum::<f64>() / count as f64;
    let std = if count > 1 {
        Some(
            (rows[1..]
                .iter()
                .map(|r| (r.daily_return - mean).powi(2))
                .sum::<f64>()
                / (count - 1) as f64)
                .sqrt(),
        )
    } else {
        None
    };
    let annualized = last.nav.powf(252.0 / count as f64) - 1.0;
    let sharpe = std
        .filter(|s| *s > 0.0)
        .map(|s| mean / s * 252.0_f64.sqrt())
        .filter(|s| s.is_finite());
    Ok(df!(
        "horizon" => [last.horizon], "quantile" => [last.quantile],
        "trading_days" => [count as u64], "total_return" => [last.nav - 1.0],
        "annualized_return" => [annualized.is_finite().then_some(annualized)],
        "annualized_volatility" => [std.map(|s| s * 252.0_f64.sqrt())],
        "sharpe" => [sharpe],
        "max_drawdown" => [-rows.iter().map(|r| r.drawdown).fold(0.0_f64, f64::min)],
        "total_turnover" => [rows.iter().map(|r| r.turnover).sum::<f64>()],
        "total_fees" => [rows.iter().map(|r| r.fee).sum::<f64>()],
        "benchmark_return" => [benchmark_nav - 1.0],
        "relative_return" => [last.nav / benchmark_nav - 1.0]
    )?)
}

#[cfg(test)]
mod performance_tests {
    use super::*;

    #[test]
    #[ignore = "manual release performance regression: cargo test --release rebalance_large_universe -- --ignored --nocapture"]
    fn rebalance_large_universe() -> Result<()> {
        let names: Vec<_> = (0..500).map(|i| format!("{i:06}")).collect();
        let keys: Vec<_> = names.iter().map(|s| (s.as_str(), "XSHE")).collect();
        let quotes: BTreeMap<_, _> = keys
            .iter()
            .map(|&key| {
                (
                    key,
                    Quote {
                        open: Some(1.0),
                        close: Some(1.0),
                        can_buy: true,
                        can_sell: true,
                    },
                )
            })
            .collect();
        let targets = [
            keys[..250].iter().copied().collect::<BTreeSet<_>>(),
            keys[250..].iter().copied().collect::<BTreeSet<_>>(),
        ];
        let mut positions = BTreeMap::new();
        let mut cash = 1.0;
        let mut fees = 0.0;
        let start = std::time::Instant::now();
        for i in 0..100 {
            let (_, fee, trades) =
                rebalance(&mut positions, &mut cash, &quotes, &targets[i % 2], 0.0001)?;
            fees += fee;
            assert!(trades.iter().all(|t| t.status == "filled"));
        }
        let elapsed = start.elapsed();
        let nav = cash + positions.values().map(|p| p.quantity * p.mark).sum::<f64>();
        assert!((nav + fees - 1.0).abs() < 1e-10);
        assert_eq!(positions.len(), 250);
        eprintln!("100 rebalances / 500 securities: {elapsed:?}; NAV={nav:.12}; fees={fees:.12}");
        assert!(
            elapsed.as_secs_f64() < 0.25,
            "rebalance exceeded 250 milliseconds: {elapsed:?}"
        );
        Ok(())
    }
}
