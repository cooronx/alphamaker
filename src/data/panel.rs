use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;
use polars::prelude::*;

use crate::domain::{AdjustmentEvent, DailyQuote, SecurityId, StEvent};

use super::schema::{self, MASKABLE_FACTOR_INPUTS, PanelColumn};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PanelStats {
    pub securities: usize,
    pub off_calendar: usize,
    pub securities_without_events: usize,
}

/// 把日线铺到完整交易日历上；缺失行情保留空行，不跳过停牌日。
/// close 仅在自身为正时写入；open/volume/adjusted_open 需要开高低收量同时有效。
/// returns 为复权收盘价的日频简单收益率，首日为空。
pub fn build(
    calendar: &[NaiveDate],
    quotes: Vec<DailyQuote>,
    events: Vec<AdjustmentEvent>,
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
    let mut days = Vec::new();
    let mut symbols = Vec::new();
    let mut markets = Vec::new();
    let mut instrument_types = Vec::new();
    let mut opens = Vec::new();
    let mut volumes = Vec::new();
    let mut closes = Vec::new();
    let mut adjusted_opens = Vec::new();
    let mut adjusted_closes = Vec::new();
    let mut execution_opens = Vec::new();
    let mut can_buy = Vec::new();
    let mut can_sell = Vec::new();
    let mut without_events = 0;
    for (security, rows) in securities_by_id {
        let events = adjustments.get(&security).map(Vec::as_slice).unwrap_or(&[]);
        if events.is_empty() {
            without_events += 1;
        }
        let anchor = adjustment(events, calendar[0]);
        let mut prices = vec![None; calendar.len()];
        let mut volume = vec![None; calendar.len()];
        let mut adjusted_open = vec![None; calendar.len()];
        let mut close_prices = vec![None; calendar.len()];
        let mut adjusted_close = vec![None; calendar.len()];
        let mut execution_open = vec![None; calendar.len()];
        let mut buy = vec![false; calendar.len()];
        let mut sell = vec![false; calendar.len()];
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
            let open = row.open.filter(|value| value.is_finite() && *value > 0.0);
            let close = row.close.filter(|value| value.is_finite() && *value > 0.0);
            let volume_value = row.volume.filter(|value| value.is_finite() && *value > 0.0);
            // 成交价独立于当天收盘价；零成交量日视为停牌。
            if let (Some(open), Some(_)) = (open, volume_value) {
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
        for (i, &day) in calendar.iter().enumerate() {
            days.push(day);
            symbols.push(security.code.clone());
            markets.push(security.market.code());
            instrument_types.push(security.instrument_type as u32);
            opens.push(prices[i]);
            volumes.push(volume[i]);
            closes.push(close_prices[i]);
            adjusted_opens.push(adjusted_open[i]);
            adjusted_closes.push(adjusted_close[i]);
            execution_opens.push(execution_open[i]);
            can_buy.push(buy[i]);
            can_sell.push(sell[i]);
        }
    }
    let panel = df!(
        "date" => days, "symbol_id" => symbols, "market" => markets,
        "instrument_type" => instrument_types, "open" => opens,
        "volume" => volumes, "close" => closes,
        "adjusted_open" => adjusted_opens, "adjusted_close" => adjusted_closes,
        "execution_open" => execution_opens, "can_buy" => can_buy, "can_sell" => can_sell,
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
                        .is_some_and(|e| e.is_st || e.is_star_st)
            })
            .collect()
    };
    let mut data = data;
    data.with_column(Series::new(PanelColumn::ExcludedSt.name().into(), excluded).into())?;
    let expressions: Vec<Expr> = MASKABLE_FACTOR_INPUTS
        .iter()
        .filter_map(|column| {
            let name = column.name();
            data.column(name).ok().map(|_| {
                when(col(PanelColumn::ExcludedSt.name()))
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

fn adjustment(events: &[(NaiveDate, f64)], day: NaiveDate) -> f64 {
    let index = events.partition_point(|&(date, _)| date <= day);
    if index == 0 { 1.0 } else { events[index - 1].1 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        domain::{DailyQuote, InstrumentType, Market, SecurityId, StEvent, TradingLimits},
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
            limits: TradingLimits::default(),
        }
    }

    #[test]
    fn st_mask_preserves_calendar_labels_and_reentry_window() -> PolarsResult<()> {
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
        let factors = crate::factors::alpha101::alpha003(filtered.clone().lazy())?.collect()?;
        let values = factors.column("alpha003")?.f64()?;
        assert!(values.get(9).is_some());
        for i in 10..23 {
            assert_eq!(values.get(i), None);
        }
        assert!(values.get(23).is_some());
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
        let (data, stats) = build(&days, bars, events)?;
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
                    up: (i == 1).then_some(10.0),
                    down: (i == 2).then_some(10.0),
                    suspended: None,
                };
                bar
            })
            .collect();
        let (frame, _) = build(&days, bars, vec![])?;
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
