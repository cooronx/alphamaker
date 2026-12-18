use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;
use polars::prelude::*;

use crate::domain::{
    AdjustmentEvent, DailyQuote, IndustryMembership, MarketCap, SecurityId, StEvent,
};

use super::schema::{self, MASKABLE_FACTOR_INPUTS, PanelColumn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelStats {
    pub securities: usize,
    pub off_calendar: usize,
    pub securities_without_events: usize,
}

/// 把日线铺到完整交易日历上；缺失行情保留空行，不跳过停牌日。
/// close 仅在自身为正时写入；open/volume/adjusted_open 需要开高低收量同时有效。
/// high/low/amount/vwap 从行情保留；market_cap/industry_* 按日期对齐参考数据。
/// returns 为复权收盘价的日频简单收益率，首日为空。
pub fn build(
    calendar: &[NaiveDate],
    quotes: Vec<DailyQuote>,
    events: Vec<AdjustmentEvent>,
    market_caps: Vec<MarketCap>,
    industries: Vec<IndustryMembership>,
) -> PolarsResult<(DataFrame, PanelStats)> {
    polars_ensure!(
        !calendar.is_empty() && calendar.windows(2).all(|window| window[0] < window[1]),
        InvalidOperation: "invalid calendar"
    );
    let day_index: HashMap<_, _> = calendar
        .iter()
        .enumerate()
        .map(|(i, &day)| (day, i))
        .collect();
    let mut adjustments: HashMap<SecurityId, Vec<(NaiveDate, f64)>> = HashMap::new();
    for event in events {
        polars_ensure!(
            event.cumulative_factor.is_finite() && event.cumulative_factor > 0.0,
            InvalidOperation: "invalid adjustment"
        );
        let records = adjustments.entry(event.security).or_default();
        polars_ensure!(
            records.last().is_none_or(|&(day, _)| day < event.ex_date),
            Duplicate: "duplicate/unsorted adjustment events"
        );
        records.push((event.ex_date, event.cumulative_factor));
    }
    let mut market_caps_by_security: HashMap<SecurityId, HashMap<NaiveDate, f64>> = HashMap::new();
    for market_cap in market_caps {
        market_caps_by_security
            .entry(market_cap.security)
            .or_default()
            .insert(market_cap.date, market_cap.total);
    }
    let mut industries_by_security: HashMap<SecurityId, Vec<IndustryMembership>> = HashMap::new();
    for industry in industries {
        industries_by_security
            .entry(industry.security.clone())
            .or_default()
            .push(industry);
    }
    for history in industries_by_security.values_mut() {
        history.sort_by_key(|membership| membership.as_of);
    }
    let mut securities_by_id: BTreeMap<SecurityId, Vec<DailyQuote>> = BTreeMap::new();
    let mut off_calendar = 0;
    for quote in quotes {
        if !day_index.contains_key(&quote.date) {
            off_calendar += 1;
            continue;
        }
        securities_by_id
            .entry(quote.security.clone())
            .or_default()
            .push(quote);
    }
    let securities = securities_by_id.len();
    let mut outside = Vec::new();
    let mut days = Vec::new();
    let mut symbols = Vec::new();
    let mut markets = Vec::new();
    let mut instrument_types = Vec::new();
    let mut opens = Vec::new();
    let mut highs = Vec::new();
    let mut lows = Vec::new();
    let mut volumes = Vec::new();
    let mut amounts = Vec::new();
    let mut vwaps = Vec::new();
    let mut closes = Vec::new();
    let mut adjusted_opens = Vec::new();
    let mut adjusted_closes = Vec::new();
    let mut execution_opens = Vec::new();
    let mut can_buy = Vec::new();
    let mut can_sell = Vec::new();
    let mut market_cap_values = Vec::new();
    let mut industry_l1 = Vec::new();
    let mut industry_l2 = Vec::new();
    let mut industry_l3 = Vec::new();
    let mut without_events = 0;
    for (security, rows) in securities_by_id {
        let events = adjustments.get(&security).map(Vec::as_slice).unwrap_or(&[]);
        if events.is_empty() {
            without_events += 1;
        }
        let anchor = adjustment(events, calendar[0]);
        let mut prices = vec![None; calendar.len()];
        let mut volume = vec![None; calendar.len()];
        let mut high_values = vec![None; calendar.len()];
        let mut low_values = vec![None; calendar.len()];
        let mut amount_values = vec![None; calendar.len()];
        let mut vwap_values = vec![None; calendar.len()];
        let mut adjusted_open = vec![None; calendar.len()];
        let mut close_prices = vec![None; calendar.len()];
        let mut adjusted_close = vec![None; calendar.len()];
        let mut execution_open = vec![None; calendar.len()];
        let mut buy = vec![false; calendar.len()];
        let mut sell = vec![false; calendar.len()];
        let mut excluded = vec![false; calendar.len()];
        let mut seen = vec![false; calendar.len()];
        for row in rows {
            let i = day_index[&row.date];
            polars_ensure!(
                !seen[i],
                Duplicate: "duplicate bar for {} on {}",
                security.code,
                row.date
            );
            seen[i] = true;
            excluded[i] = row.outside_universe;
            let open = row.open.filter(|value| value.is_finite() && *value > 0.0);
            let close = row.close.filter(|value| value.is_finite() && *value > 0.0);
            let volume_value = row.volume.filter(|value| value.is_finite() && *value > 0.0);
            high_values[i] = row.high.filter(|value| value.is_finite() && *value > 0.0);
            low_values[i] = row.low.filter(|value| value.is_finite() && *value > 0.0);
            amount_values[i] = row
                .amount
                .filter(|value| value.is_finite() && *value >= 0.0);
            vwap_values[i] = derived_vwap(&row);
            // 成交价独立于当天收盘价；零成交量日视为停牌。
            if let (Some(open), Some(_)) = (open, volume_value)
                && row.limits.suspended != Some(true)
                && !row.limits.unknown_price_limit
            {
                execution_open[i] = Some(open * adjustment(events, row.date) / anchor);
                buy[i] = row
                    .limits
                    .up
                    .is_none_or(|limit| limit.is_finite() && open < limit);
                sell[i] = row
                    .limits
                    .down
                    .is_none_or(|limit| limit.is_finite() && open > limit);
            }
            if let (Some(open), Some(volume_value), Some(_)) = (open, volume_value, close) {
                prices[i] = Some(open);
                volume[i] = Some(volume_value);
                adjusted_open[i] = Some(open * adjustment(events, row.date) / anchor);
            }
            if let Some(close) = close {
                close_prices[i] = Some(close);
                adjusted_close[i] = Some(close * adjustment(events, row.date) / anchor);
            }
        }
        let market_caps = market_caps_by_security.get(&security);
        let industry_history = industries_by_security.get(&security);
        for (i, &day) in calendar.iter().enumerate() {
            outside.push(excluded[i]);
            days.push(day);
            symbols.push(security.code.clone());
            markets.push(security.market.code());
            instrument_types.push(security.instrument_type as u32);
            opens.push(prices[i]);
            highs.push(high_values[i]);
            lows.push(low_values[i]);
            volumes.push(volume[i]);
            amounts.push(amount_values[i]);
            vwaps.push(vwap_values[i]);
            closes.push(close_prices[i]);
            adjusted_opens.push(adjusted_open[i]);
            adjusted_closes.push(adjusted_close[i]);
            execution_opens.push(execution_open[i]);
            can_buy.push(buy[i]);
            can_sell.push(sell[i]);
            market_cap_values.push(
                market_caps
                    .and_then(|caps| caps.get(&day))
                    .copied()
                    .filter(|value| value.is_finite() && *value > 0.0),
            );
            let industry = industry_history
                .map(Vec::as_slice)
                .and_then(|history| industry_at(history, day));
            industry_l1.push(industry.and_then(|membership| membership.level1.clone()));
            industry_l2.push(industry.and_then(|membership| membership.level2.clone()));
            industry_l3.push(industry.and_then(|membership| membership.level3.clone()));
        }
    }
    let panel = df!(
        "date" => days, "symbol_id" => symbols, "market" => markets,
        "instrument_type" => instrument_types, "open" => opens,
        "high" => highs, "low" => lows, "close" => closes,
        "volume" => volumes, "amount" => amounts, "vwap" => vwaps,
        "adjusted_open" => adjusted_opens, "adjusted_close" => adjusted_closes,
        "execution_open" => execution_opens, "can_buy" => can_buy, "can_sell" => can_sell,
        "market_cap" => market_cap_values,
        "industry_l1" => industry_l1, "industry_l2" => industry_l2,
        "industry_l3" => industry_l3,
    )?
    .lazy()
    .with_column(
        (col("adjusted_close")
            / col("adjusted_close").shift(lit(1i64)).over([
                col("symbol_id"),
                col("market"),
                col("instrument_type"),
            ])?
            - lit(1.0))
        .alias("returns"),
    )
    .collect()?;
    let panel = if outside.iter().any(|&v| v) {
        mask_inputs(panel, lit(Series::new("outside_universe".into(), outside)))?
    } else {
        panel
    };
    schema::validate(&panel)?;
    Ok((
        panel,
        PanelStats {
            securities,
            off_calendar,
            securities_without_events: without_events,
        },
    ))
}

/// 屏蔽信号日 ST / *ST 的因子输入列；adjusted_* 标签价格保持不变。
pub fn apply_st_mask(data: DataFrame, events: &[StEvent]) -> PolarsResult<DataFrame> {
    apply_risk_mask(data, events, &crate::data::UniversePolicy::default())
}

/// 只屏蔽信号输入，标签价格和持仓估值保持不变。
pub fn apply_risk_mask(
    data: DataFrame,
    events: &[StEvent],
    policy: &crate::data::UniversePolicy,
) -> PolarsResult<DataFrame> {
    let mut history: HashMap<(&str, &str), Vec<&StEvent>> = HashMap::new();
    for event in events {
        history
            .entry((&event.security.code, event.security.market.code()))
            .or_default()
            .push(event);
    }
    let excluded: Vec<bool> = {
        let symbols = data.column(PanelColumn::SymbolId.name())?.str()?;
        let markets = data.column(PanelColumn::Market.name())?.str()?;
        let opens = data.column(PanelColumn::Open.name())?.f64()?;
        data.column(PanelColumn::Date.name())?
            .date()?
            .as_date_iter()
            .enumerate()
            .map(|(i, day)| {
                let day = day.unwrap();
                opens.get(i).is_some()
                    && history
                        .get(&(symbols.get(i).unwrap(), markets.get(i).unwrap()))
                        .and_then(|events| {
                            events
                                .iter()
                                .rev()
                                .find(|e| e.effective_date <= day && e.published_date <= day)
                        })
                        .is_some_and(|e| {
                            (policy.exclude_st && (e.is_st || e.is_star_st))
                                || (policy.exclude_delisting && e.is_delisting)
                        })
            })
            .collect()
    };
    let mut data = data;
    data.with_column(Series::new(PanelColumn::ExcludedSt.name().into(), excluded).into())?;
    mask_inputs(data, col(PanelColumn::ExcludedSt.name()))
}

fn mask_inputs(data: DataFrame, excluded: Expr) -> PolarsResult<DataFrame> {
    let expressions: Vec<Expr> = MASKABLE_FACTOR_INPUTS
        .iter()
        .filter_map(|column| {
            let name = column.name();
            data.column(name).ok().map(|_| {
                when(excluded.clone())
                    .then(lit(NULL))
                    .otherwise(col(name))
                    .alias(name)
            })
        })
        .collect();
    if expressions.is_empty() {
        return Ok(data);
    }
    data.lazy().with_columns(expressions).collect()
}

/// 不启用 ST 屏蔽时补齐 excluded_st 列，保持下游输出结构一致。
pub fn mark_unexcluded(data: DataFrame) -> PolarsResult<DataFrame> {
    let height = data.height();
    let mut data = data;
    data.with_column(
        Series::new(PanelColumn::ExcludedSt.name().into(), vec![false; height]).into(),
    )?;
    Ok(data)
}

/// 入池判定：面板有效行情（正开高低收量）在信号日成立。
pub(crate) fn eligible() -> Expr {
    col(PanelColumn::Open.name()).is_not_null()
}

fn derived_vwap(quote: &DailyQuote) -> Option<f64> {
    let valid = |value: f64| value.is_finite() && value > 0.0;
    quote.vwap.filter(|value| valid(*value)).or_else(|| {
        let amount = quote.amount?;
        let volume = quote.volume?;
        (amount.is_finite() && amount >= 0.0 && volume.is_finite() && volume > 0.0)
            .then_some(amount / volume)
            .filter(|value| valid(*value))
    })
}

/// 取不晚于当天的最近一条行业归属；最新记录被取消时不再回退到旧记录。
fn industry_at(history: &[IndustryMembership], day: NaiveDate) -> Option<&IndustryMembership> {
    let latest = history
        .iter()
        .rev()
        .find(|membership| membership.as_of <= day)?;
    latest
        .valid_to
        .is_none_or(|valid_to| day < valid_to)
        .then_some(latest)
}

fn adjustment(events: &[(NaiveDate, f64)], day: NaiveDate) -> f64 {
    let index = events.partition_point(|&(date, _)| date <= day);
    if index == 0 { 1.0 } else { events[index - 1].1 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::{
            DailyQuote, IndustryMembership, IndustryScheme, InstrumentType, Market, MarketCap,
            SecurityId, StEvent, TradingLimits,
        },
        research::{during, labels::labels},
    };

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn stock(symbol: &str) -> SecurityId {
        SecurityId::new(symbol, Market::Shenzhen, InstrumentType::Stock)
    }

    fn quote(
        security: SecurityId,
        day: NaiveDate,
        open: Option<f64>,
        close: Option<f64>,
        volume: Option<f64>,
    ) -> DailyQuote {
        DailyQuote {
            security,
            date: day,
            open,
            high: Some(10.0),
            low: Some(10.0),
            close,
            volume,
            amount: Some(1000.0),
            vwap: None,
            outside_universe: false,
            limits: TradingLimits::default(),
        }
    }

    #[test]
    fn st_mask_preserves_calendar_labels_and_reentry_window() -> anyhow::Result<()> {
        let days: Vec<_> = (1..=25).map(|d| date(2015, 1, d)).collect();
        let mut dates = Vec::new();
        let mut symbols = Vec::new();
        let mut opens = Vec::new();
        let mut volumes = Vec::new();
        for j in 0..3 {
            for (i, &day) in days.iter().enumerate() {
                dates.push(day);
                symbols.push(format!("00000{}", j + 1));
                opens.push(10.0 + ((i + j) % 3) as f64);
                volumes.push(20.0 + ((2 * i + j) % 3) as f64);
            }
        }
        let original = df!(
            "date" => dates, "symbol_id" => symbols, "market" => vec!["XSHE"; 75],
            "instrument_type" => vec![1u32; 75], "open" => opens.clone(),
            "volume" => volumes, "adjusted_open" => opens,
        )?;
        let events: Vec<_> = [
            (10, 9, true, false),
            (11, 10, false, true),
            (12, 14, false, false),
        ]
        .into_iter()
        .map(|(effective, published, is_st, is_star_st)| StEvent {
            security: stock("000001"),
            effective_date: days[effective],
            published_date: days[published],
            is_st,
            is_star_st,
            is_delisting: false,
        })
        .collect();
        let filtered = apply_st_mask(original.clone(), &events)?;
        assert_eq!(filtered.height(), original.height());
        assert_eq!(filtered.column("date")?, original.column("date")?);
        assert_eq!(
            filtered.column("adjusted_open")?,
            original.column("adjusted_open")?
        );
        assert!(filtered.column("open")?.f64()?.get(9).is_some());
        for i in 10..14 {
            assert_eq!(filtered.column("open")?.f64()?.get(i), None);
            assert_eq!(filtered.column("volume")?.f64()?.get(i), None);
        }
        assert!(filtered.column("open")?.f64()?.get(14).is_some());
        let ranks = filtered
            .clone()
            .lazy()
            .with_column(
                crate::operators::rank(col("open"))
                    .over([col("date")])?
                    .alias("rank"),
            )
            .collect()?;
        assert_eq!(ranks.column("rank")?.f64()?.get(60), Some(0.5));
        let panel = crate::factors::FactorPanel::prepare(
            &original,
            &events,
            &crate::data::UniversePolicy::default(),
            days[9],
            days[24],
        )?;
        let factors = panel.compute(&crate::factors::ALPHA003)?;
        let values = factors.column("value")?.f64()?;
        assert!(values.get(0).is_some());
        for i in 1..14 {
            assert_eq!(values.get(i), None);
        }
        assert!(values.get(14).is_some());
        let signal =
            during("signal_date", days[9], days[9]).and(col("symbol_id").eq(lit("000001")));
        let before = labels(&original, 1, 1, days[0], days[24])?
            .lazy()
            .filter(signal.clone())
            .collect()?;
        let after = labels(&filtered, 1, 1, days[0], days[24])?
            .lazy()
            .filter(signal)
            .collect()?;
        assert_eq!(before.height(), 1);
        assert_eq!(before.column("return")?, after.column("return")?);
        assert!(after.column("return")?.f64()?.get(0).is_some());
        Ok(())
    }

    #[test]
    fn labels_respect_calendar_gaps_adjustments_and_missing_quotes() -> PolarsResult<()> {
        let days = [2, 5, 6, 7, 8, 9, 12].map(|d| date(2015, 1, d));
        let bars = days
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != 3)
            .map(|(i, &day)| {
                quote(
                    stock("000001"),
                    day,
                    Some(if i >= 2 { 5.0 + i as f64 } else { 10.0 }),
                    Some(10.0),
                    Some(100.0),
                )
            })
            .collect();
        let events = vec![AdjustmentEvent {
            security: stock("000001"),
            ex_date: days[2],
            cumulative_factor: 2.0,
        }];
        let (data, stats) = build(&days, bars, events, Vec::new(), Vec::new())?;
        assert_eq!(stats.securities, 1);
        assert_eq!(data.column("open")?.f64()?.get(2), Some(7.0));
        assert_eq!(data.column("adjusted_open")?.f64()?.get(2), Some(14.0));
        let one = labels(&data, 1, 1, days[0], days[6])?;
        assert!((one.column("return")?.f64()?.get(0).unwrap() - 0.4).abs() < 1e-12);
        assert_eq!(one.column("return")?.f64()?.get(1), None);
        assert_eq!(one.column("return")?.f64()?.get(2), None);
        assert_eq!(
            one.column("exit_date")?
                .date()?
                .as_date_iter()
                .next()
                .unwrap(),
            Some(days[2])
        );
        let five = labels(&data, 5, 1, days[0], days[6])?;
        assert_eq!(five.height(), 1);
        assert!((five.column("return")?.f64()?.get(0).unwrap() - 1.2).abs() < 1e-12);
        assert_eq!(adjustment(&[(days[2], 2.0)], days[1]), 1.0);
        Ok(())
    }

    #[test]
    fn execution_prices_respect_limits_suspension_and_ignore_future_close() -> PolarsResult<()> {
        let days: Vec<_> = (1..=4).map(|d| date(2025, 1, d)).collect();
        let bars = days
            .iter()
            .enumerate()
            .map(|(i, &day)| {
                let mut bar = quote(
                    stock("000001"),
                    day,
                    Some(10.0),
                    (i != 0).then_some(10.0),
                    (i != 3).then_some(100.0),
                );
                bar.limits = TradingLimits {
                    unknown_price_limit: false,
                    up: (i == 1).then_some(10.0),
                    down: (i == 2).then_some(10.0),
                    suspended: None,
                };
                bar
            })
            .collect();
        let (frame, _) = build(&days, bars, vec![], Vec::new(), Vec::new())?;
        assert_eq!(frame.column("execution_open")?.f64()?.get(0), Some(10.0));
        assert_eq!(frame.column("adjusted_close")?.f64()?.get(0), None);
        assert_eq!(frame.column("can_buy")?.bool()?.get(1), Some(false));
        assert_eq!(frame.column("can_sell")?.bool()?.get(1), Some(true));
        assert_eq!(frame.column("can_buy")?.bool()?.get(2), Some(true));
        assert_eq!(frame.column("can_sell")?.bool()?.get(2), Some(false));
        assert_eq!(frame.column("execution_open")?.f64()?.get(3), None);
        assert_eq!(frame.column("can_buy")?.bool()?.get(3), Some(false));
        assert_eq!(frame.column("can_sell")?.bool()?.get(3), Some(false));
        Ok(())
    }

    #[test]
    fn panel_carries_alpha_inputs_and_aligns_reference_data() -> PolarsResult<()> {
        let days = [2, 3, 6].map(|day| date(2025, 1, day));
        let security = stock("000001");
        let quotes = vec![
            DailyQuote {
                security: security.clone(),
                date: days[0],
                open: Some(10.0),
                high: Some(11.0),
                low: Some(9.0),
                close: Some(10.5),
                volume: Some(100.0),
                amount: Some(1050.0),
                vwap: None,
                outside_universe: false,
                limits: TradingLimits::default(),
            },
            DailyQuote {
                security: security.clone(),
                date: days[1],
                open: Some(11.0),
                high: Some(12.0),
                low: Some(10.0),
                close: Some(11.5),
                volume: Some(200.0),
                amount: Some(2040.0),
                vwap: Some(10.1),
                outside_universe: false,
                limits: TradingLimits::default(),
            },
            DailyQuote {
                security: security.clone(),
                date: days[2],
                open: Some(12.0),
                high: Some(13.0),
                low: Some(11.0),
                close: Some(12.5),
                volume: Some(300.0),
                amount: Some(3750.0),
                vwap: None,
                outside_universe: false,
                limits: TradingLimits::default(),
            },
        ];
        let market_caps = vec![
            MarketCap {
                security: security.clone(),
                date: days[0],
                total: 1_000.0,
            },
            MarketCap {
                security: security.clone(),
                date: days[1],
                total: 2_000.0,
            },
        ];
        let industries = vec![
            IndustryMembership {
                security: security.clone(),
                as_of: days[0],
                valid_to: Some(days[1]),
                scheme: IndustryScheme::Shenwan,
                level1: Some("A".into()),
                level2: Some("A1".into()),
                level3: Some("A11".into()),
            },
            IndustryMembership {
                security: security.clone(),
                as_of: days[1],
                valid_to: None,
                scheme: IndustryScheme::Shenwan,
                level1: Some("B".into()),
                level2: Some("B1".into()),
                level3: Some("B11".into()),
            },
            IndustryMembership {
                security,
                as_of: days[2],
                valid_to: Some(days[2]),
                scheme: IndustryScheme::Shenwan,
                level1: Some("C".into()),
                level2: Some("C1".into()),
                level3: Some("C11".into()),
            },
        ];
        let (panel, _) = build(&days, quotes, Vec::new(), market_caps, industries)?;
        assert_eq!(panel.column("high")?.f64()?.get(0), Some(11.0));
        assert_eq!(panel.column("low")?.f64()?.get(1), Some(10.0));
        assert_eq!(panel.column("amount")?.f64()?.get(2), Some(3750.0));
        assert!((panel.column("vwap")?.f64()?.get(0).unwrap() - 10.5).abs() < 1e-12);
        assert_eq!(panel.column("vwap")?.f64()?.get(1), Some(10.1));
        assert!((panel.column("vwap")?.f64()?.get(2).unwrap() - 12.5).abs() < 1e-12);
        assert_eq!(panel.column("market_cap")?.f64()?.get(0), Some(1_000.0));
        assert_eq!(panel.column("market_cap")?.f64()?.get(2), None);
        assert_eq!(panel.column("industry_l1")?.str()?.get(0), Some("A"));
        assert_eq!(panel.column("industry_l1")?.str()?.get(1), Some("B"));
        assert_eq!(panel.column("industry_l1")?.str()?.get(2), None);
        Ok(())
    }

    #[test]
    fn labels_use_calendar_days_without_filling_missing_prices() -> PolarsResult<()> {
        assert_eq!(
            adjustment(
                &[(date(2025, 1, 3), 2.0), (date(2025, 1, 8), 4.0)],
                date(2025, 1, 2)
            ),
            1.0
        );
        assert_eq!(
            adjustment(
                &[(date(2025, 1, 3), 2.0), (date(2025, 1, 8), 4.0)],
                date(2025, 1, 3)
            ),
            2.0
        );
        assert_eq!(
            adjustment(
                &[(date(2025, 1, 3), 2.0), (date(2025, 1, 8), 4.0)],
                date(2025, 1, 7)
            ),
            2.0
        );
        let dates = [2, 3, 6, 7, 8, 9, 10].map(|d| date(2025, 1, d));
        let data = df!(
            "date" => dates, "symbol_id" => ["000001"; 7], "market" => ["XSHE"; 7],
            "open" => [10.0; 7],
            "adjusted_open" => [Some(8.0), Some(10.0), Some(11.0), None, Some(13.0), Some(14.0), Some(15.0)]
        )?;
        let one = labels(&data, 1, 1, dates[0], dates[6])?;
        assert!((one.column("return")?.f64()?.get(0).unwrap() - 0.1).abs() < 1e-12);
        assert_eq!(one.column("return")?.f64()?.get(1), None);
        assert_eq!(one.column("return")?.f64()?.get(2), None);
        assert_eq!(
            one.column("exit_date")?
                .date()?
                .as_date_iter()
                .next()
                .unwrap(),
            Some(dates[2])
        );
        let five = labels(&data, 5, 1, dates[0], dates[6])?;
        assert_eq!(five.height(), 1);
        assert_eq!(five.column("return")?.f64()?.get(0), Some(0.5));
        Ok(())
    }
}
