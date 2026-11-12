//! 因子中性化：按信号日做横截面 OLS，取残差。
//!
//! 启用行业和/或市值控制后，每个信号日对因子值做一次最小二乘回归：
//!
//! ```text
//! y_i = α + Σ_g β_g 1(i ∈ g) + γ log(cap_i) + ε_i
//! ```
//!
//! 实现使用 FWL 定理：先按行业去均值，再在组内用 log 市值对因子值做一元
//! 回归，所得残差与联合 OLS 的残差完全一致。只启用行业控制时退化为行业内
//! 去均值；只启用市值控制时退化为带截距的一元回归。缺失已启用控制变量的
//! 股票不参与回归，因子值置空。

use std::collections::HashMap;

use anyhow::{Result, ensure};
use chrono::NaiveDate;
use polars::prelude::*;

use super::during;
use crate::data::{panel, schema::PanelColumn};

const DAY_GROUP: &str = "_neutral_day_group";
const INDUSTRY_GROUP: &str = "_neutral_industry_group";
const LOG_CAP: &str = "_neutral_log_cap";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spec {
    /// 行业控制列；`None` 表示不做行业中性化。
    pub industry: Option<PanelColumn>,
    /// 是否用 log(总市值) 做市值中性化。
    pub market_cap: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Stats {
    /// 因子值有限但行业缺失的股票行数；可与市值缺失计数重叠。
    pub industry_missing_factor_rows: usize,
    /// 因子值有限但市值缺失或非正的股票行数；可与行业缺失计数重叠。
    pub market_cap_missing_factor_rows: usize,
    /// 至少有一只有效股票参与回归的信号日数。
    pub regression_dates: usize,
    /// log 市值在组内无变化、无法估计斜率的信号日数。
    pub market_cap_singular_dates: usize,
}

/// 一批因子共享的中性化控制表；行业、日期和 log 市值只编码一次。
pub struct Context {
    controls: DataFrame,
    spec: Spec,
    days: usize,
}

impl Context {
    pub fn prepare(
        panel_frame: &DataFrame,
        spec: Spec,
        start: NaiveDate,
        end: NaiveDate,
    ) -> Result<Self> {
        let mut select = vec![
            col("date").alias("signal_date"),
            col("symbol_id"),
            col("market"),
        ];
        if spec.market_cap {
            ensure!(
                panel_frame.column(PanelColumn::MarketCap.name()).is_ok(),
                "missing neutralization column {}",
                PanelColumn::MarketCap.name()
            );
            select.push(col(PanelColumn::MarketCap.name()));
        }
        if let Some(column) = spec.industry {
            ensure!(
                panel_frame.column(column.name()).is_ok(),
                "missing neutralization column {}",
                column.name()
            );
            select.push(
                when(col(column.name()).neq(lit("")))
                    .then(col(column.name()))
                    .otherwise(lit(NULL))
                    .alias(column.name()),
            );
        }
        let frame = panel_frame
            .clone()
            .lazy()
            .filter(during("date", start, end).and(panel::eligible()))
            .select(select)
            .collect()?;
        let (controls, days) = prepare_frame(frame, spec)?;
        Ok(Self {
            controls,
            spec,
            days,
        })
    }

    /// 将新因子值对齐到共享控制表，只重算与因子有关的截面残差。
    pub fn apply(&self, values: DataFrame) -> Result<(DataFrame, Stats)> {
        let keys = [col("signal_date"), col("symbol_id"), col("market")];
        let frame = values
            .lazy()
            .select([
                col("signal_date"),
                col("symbol_id"),
                col("market"),
                col("value"),
            ])
            .join(
                self.controls.clone().lazy(),
                keys.clone(),
                keys,
                JoinArgs::new(JoinType::Inner),
            )
            .collect()?;
        apply_prepared(frame, self.spec, self.days)
    }
}

/// 用信号日截面 OLS 残差替换 `value`，返回 `signal_date/symbol_id/market/value`。
pub fn apply(frame: DataFrame, spec: Spec) -> Result<(DataFrame, Stats)> {
    let (frame, days) = prepare_frame(frame, spec)?;
    apply_prepared(frame, spec, days)
}

/// 将原始控制列编码成整数日期、整数行业和预计算的 log 市值。
fn prepare_frame(mut frame: DataFrame, spec: Spec) -> Result<(DataFrame, usize)> {
    ensure!(
        spec.industry.is_some() || spec.market_cap,
        "neutralization needs industry or market-cap control"
    );
    if let Some(column) = spec.industry {
        ensure!(
            matches!(
                column,
                PanelColumn::IndustryL1 | PanelColumn::IndustryL2 | PanelColumn::IndustryL3
            ),
            "industry neutralization requires industry_l1, industry_l2 or industry_l3"
        );
        ensure!(
            frame.column(column.name()).is_ok(),
            "missing neutralization column {}",
            column.name()
        );
    }
    if spec.market_cap {
        ensure!(
            frame.column(PanelColumn::MarketCap.name()).is_ok(),
            "missing neutralization column {}",
            PanelColumn::MarketCap.name()
        );
    }
    for column in ["signal_date", "symbol_id", "market"] {
        ensure!(
            frame.column(column).is_ok(),
            "missing neutralization column {column}"
        );
    }
    ensure!(
        frame.height() <= u32::MAX as usize,
        "neutralization input has too many rows"
    );

    let (day_groups, days) = {
        let dates = anyhow::Context::context(
            frame.column("signal_date")?.date(),
            "neutralization signal_date must be Date",
        )?;
        ensure!(
            dates.null_count() == 0,
            "neutralization signal_date must not be null"
        );
        let mut by_date = HashMap::<i32, u32>::new();
        let mut groups = Vec::with_capacity(frame.height());
        for day in dates.physical().iter().flatten() {
            let next = by_date.len() as u32;
            groups.push(*by_date.entry(day).or_insert(next));
        }
        (groups, by_date.len())
    };
    let industry_groups = if let Some(column) = spec.industry {
        let industries = anyhow::Context::context(
            frame.column(column.name())?.str(),
            "neutralization industry column must be String",
        )?;
        let mut ids = HashMap::<&str, u32>::new();
        industries
            .iter()
            .map(|industry| {
                industry.map(|industry| {
                    let next = ids.len() as u32;
                    *ids.entry(industry).or_insert(next)
                })
            })
            .collect::<Vec<_>>()
    } else {
        vec![Some(0); frame.height()]
    };
    let log_caps = if spec.market_cap {
        let caps = anyhow::Context::context(
            frame.column(PanelColumn::MarketCap.name())?.f64(),
            "neutralization market_cap must be Float64",
        )?;
        caps.iter()
            .map(|cap| cap.filter(|cap| cap.is_finite() && *cap > 0.0).map(f64::ln))
            .collect::<Vec<_>>()
    } else {
        vec![None; frame.height()]
    };
    frame.with_column(Series::new(DAY_GROUP.into(), day_groups).into())?;
    frame.with_column(Series::new(INDUSTRY_GROUP.into(), industry_groups).into())?;
    frame.with_column(Series::new(LOG_CAP.into(), log_caps).into())?;
    let has_values = frame.column("value").is_ok();
    let mut columns = vec![
        "signal_date",
        "symbol_id",
        "market",
        DAY_GROUP,
        INDUSTRY_GROUP,
        LOG_CAP,
    ];
    if has_values {
        columns.push("value");
    }
    Ok((frame.select(columns)?, days))
}

fn apply_prepared(mut frame: DataFrame, spec: Spec, days: usize) -> Result<(DataFrame, Stats)> {
    ensure!(
        frame.height() <= u32::MAX as usize,
        "neutralization input has too many rows"
    );
    let values = anyhow::Context::context(
        frame.column("value")?.f64(),
        "neutralization value must be Float64",
    )?;
    let day_groups = frame.column(DAY_GROUP)?.u32()?;
    let industries = frame.column(INDUSTRY_GROUP)?.u32()?;
    let caps = frame.column(LOG_CAP)?.f64()?;

    let mut by_date = vec![Vec::new(); days];
    for (row, day) in day_groups.into_no_null_iter().enumerate() {
        by_date[day as usize].push(row as u32);
    }

    let mut residuals = vec![None; frame.height()];
    let mut stats = Stats::default();
    for rows in &by_date {
        let mut valid: Vec<(u32, f64, Option<u32>, Option<f64>)> = Vec::with_capacity(rows.len());
        for &row in rows {
            let index = row as usize;
            let Some(value) = values.get(index).filter(|value| value.is_finite()) else {
                continue;
            };
            let mut complete = true;
            let industry = if spec.industry.is_some() {
                match industries.get(index) {
                    Some(industry) => Some(industry),
                    None => {
                        stats.industry_missing_factor_rows += 1;
                        complete = false;
                        None
                    }
                }
            } else {
                Some(0)
            };
            let log_cap = if spec.market_cap {
                match caps.get(index) {
                    Some(log_cap) => Some(log_cap),
                    None => {
                        stats.market_cap_missing_factor_rows += 1;
                        complete = false;
                        None
                    }
                }
            } else {
                None
            };
            if complete {
                valid.push((row, value, industry, log_cap));
            }
        }
        if valid.is_empty() {
            continue;
        }
        stats.regression_dates += 1;

        // 行业控制关闭时所有股票同属一组，等价于只保留截距。
        let mut group_stats: HashMap<u32, (usize, f64, f64)> = HashMap::new();
        for (_, value, industry, log_cap) in &valid {
            let entry = group_stats
                .entry(industry.unwrap_or(0))
                .or_insert((0, 0.0, 0.0));
            entry.0 += 1;
            entry.1 += *value;
            if let Some(log_cap) = log_cap {
                entry.2 += *log_cap;
            }
        }

        let mut y_tilde = Vec::with_capacity(valid.len());
        let mut z_tilde = Vec::with_capacity(valid.len());
        for (_, value, industry, log_cap) in &valid {
            let (count, sum_value, sum_log_cap) = group_stats[&industry.unwrap_or(0)];
            let count = count as f64;
            y_tilde.push(*value - sum_value / count);
            z_tilde.push(log_cap.map(|log_cap| log_cap - sum_log_cap / count));
        }

        if spec.market_cap {
            let denominator: f64 = z_tilde.iter().flatten().map(|z| z * z).sum();
            if denominator > 0.0 {
                // 归一化后再算斜率，避免极小方差时的数值放大。
                let scale = denominator.sqrt();
                let z_hat: Vec<f64> = z_tilde.iter().map(|z| z.unwrap_or(0.0) / scale).collect();
                let beta: f64 = z_hat.iter().zip(&y_tilde).map(|(z, y)| z * y).sum();
                for (i, (row, _, _, _)) in valid.iter().enumerate() {
                    residuals[*row as usize] = Some(y_tilde[i] - beta * z_hat[i]);
                }
            } else {
                // log 市值在组内无变化时落在行业哑变量张成的空间内；
                // 斜率和截距不可分别识别，但残差唯一，等价于省略市值项。
                stats.market_cap_singular_dates += 1;
                for (i, (row, _, _, _)) in valid.iter().enumerate() {
                    residuals[*row as usize] = Some(y_tilde[i]);
                }
            }
        } else {
            for (i, (row, _, _, _)) in valid.iter().enumerate() {
                residuals[*row as usize] = Some(y_tilde[i]);
            }
        }
    }

    frame.with_column(Series::new("value".into(), residuals).into())?;
    let result = frame.select(["signal_date", "symbol_id", "market", "value"])?;
    Ok((result, stats))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn date(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).unwrap()
    }

    fn values(frame: &DataFrame) -> Vec<Option<f64>> {
        frame
            .column("value")
            .unwrap()
            .f64()
            .unwrap()
            .iter()
            .collect()
    }

    fn reference_residual(y: &[f64], design: &[Vec<f64>]) -> Vec<f64> {
        let p = design.len();
        let n = y.len();
        assert!(p > 0 && design.iter().all(|column| column.len() == n));
        let mut gram = vec![vec![0.0; p]; p];
        let mut rhs = vec![0.0; p];
        for i in 0..n {
            for j in 0..p {
                rhs[j] += design[j][i] * y[i];
                for k in 0..p {
                    gram[j][k] += design[j][i] * design[k][i];
                }
            }
        }
        for column in 0..p {
            let pivot = (column..p)
                .max_by(|&left, &right| {
                    gram[left][column]
                        .abs()
                        .partial_cmp(&gram[right][column].abs())
                        .unwrap()
                })
                .unwrap();
            gram.swap(column, pivot);
            rhs.swap(column, pivot);
            let divisor = gram[column][column];
            assert!(divisor.abs() > 1e-12);
            for row in column + 1..p {
                let factor = gram[row][column] / divisor;
                for k in column..p {
                    gram[row][k] -= factor * gram[column][k];
                }
                rhs[row] -= factor * rhs[column];
            }
        }
        let mut beta = vec![0.0; p];
        for row in (0..p).rev() {
            let tail: f64 = (row + 1..p).map(|k| gram[row][k] * beta[k]).sum();
            beta[row] = (rhs[row] - tail) / gram[row][row];
        }
        (0..n)
            .map(|i| y[i] - (0..p).map(|j| design[j][i] * beta[j]).sum::<f64>())
            .collect()
    }

    fn joint_reference(y: &[f64], caps: &[f64], industries: &[&str]) -> Vec<f64> {
        let design = vec![
            vec![1.0; y.len()],
            industries
                .iter()
                .map(|industry| if *industry == "B" { 1.0 } else { 0.0 })
                .collect(),
            caps.iter().map(|cap| cap.ln()).collect(),
        ];
        reference_residual(y, &design)
    }

    #[test]
    fn joint_regression_matches_reference_ols() -> Result<()> {
        let day1 = date(2025, 1, 1);
        let day2 = date(2025, 1, 2);
        let frame = df!(
            "signal_date" => [day1, day1, day1, day1, day1, day1, day2, day2, day2, day2],
            "symbol_id" => ["A", "B", "C", "D", "E", "F", "G", "H", "I", "J"],
            "market" => ["XSHE"; 10],
            "value" => [1.0, 4.0, 2.0, 8.0, 7.0, 3.0, 2.0, 5.0, 9.0, 6.0],
            "industry_l1" => [
                Some("A"), Some("A"), Some("B"), Some("B"), Some("B"),
                Some("A"), Some("A"), Some("B"), Some("B"), Some("A")
            ],
            "market_cap" => [
                Some(10.0), Some(20.0), Some(15.0), Some(30.0), Some(400.0),
                Some(8.0), Some(12.0), Some(18.0), Some(25.0), Some(9.0)
            ]
        )?;
        let (out, stats) = apply(
            frame,
            Spec {
                industry: Some(PanelColumn::IndustryL1),
                market_cap: true,
            },
        )?;
        let expected1 = joint_reference(
            &[1.0, 4.0, 2.0, 8.0, 7.0, 3.0],
            &[10.0, 20.0, 15.0, 30.0, 400.0, 8.0],
            &["A", "A", "B", "B", "B", "A"],
        );
        let expected2 = joint_reference(
            &[2.0, 5.0, 9.0, 6.0],
            &[12.0, 18.0, 25.0, 9.0],
            &["A", "B", "B", "A"],
        );
        let actual = values(&out);
        for (actual, expected) in actual.iter().zip(expected1.iter().chain(expected2.iter())) {
            assert!((actual.unwrap() - expected).abs() < 1e-10);
        }
        assert_eq!(stats.regression_dates, 2);
        assert_eq!(stats.market_cap_singular_dates, 0);
        assert_eq!(stats.industry_missing_factor_rows, 0);
        assert_eq!(stats.market_cap_missing_factor_rows, 0);
        Ok(())
    }

    #[test]
    fn industry_only_is_within_group_demeaning() -> Result<()> {
        let day = date(2025, 1, 1);
        let frame = df!(
            "signal_date" => [day; 5],
            "symbol_id" => ["A", "B", "C", "D", "E"],
            "market" => ["XSHE"; 5],
            "value" => [1.0, 3.0, 5.0, 9.0, 7.0],
            "industry_l1" => [Some("A"), Some("A"), Some("A"), Some("B"), None]
        )?;
        let (out, stats) = apply(
            frame,
            Spec {
                industry: Some(PanelColumn::IndustryL1),
                market_cap: false,
            },
        )?;
        assert_eq!(
            values(&out),
            [Some(-2.0), Some(0.0), Some(2.0), Some(0.0), None]
        );
        assert_eq!(stats.industry_missing_factor_rows, 1);
        assert_eq!(stats.regression_dates, 1);
        Ok(())
    }

    #[test]
    fn market_cap_only_regression_matches_closed_form() -> Result<()> {
        let day = date(2025, 1, 1);
        let frame = df!(
            "signal_date" => [day; 3],
            "symbol_id" => ["A", "B", "D"],
            "market" => ["XSHE"; 3],
            "value" => [1.0, 3.0, 7.0],
            "market_cap" => [Some(1.0), Some(2.0), Some(4.0)]
        )?;
        let (out, stats) = apply(
            frame,
            Spec {
                industry: None,
                market_cap: true,
            },
        )?;
        let actual = values(&out);
        for (actual, expected) in actual.iter().zip([1.0 / 3.0, -2.0 / 3.0, 1.0 / 3.0]) {
            assert!((*actual.as_ref().unwrap() - expected).abs() < 1e-12);
        }
        assert_eq!(stats.regression_dates, 1);
        assert_eq!(stats.market_cap_singular_dates, 0);
        Ok(())
    }

    #[test]
    fn missing_controls_null_the_factor_and_are_counted() -> Result<()> {
        let day = date(2025, 1, 1);
        let frame = df!(
            "signal_date" => [day; 4],
            "symbol_id" => ["A", "B", "C", "D"],
            "market" => ["XSHE"; 4],
            "value" => [1.0, 2.0, 3.0, f64::NAN],
            "industry_l1" => [Some("A"), Some("B"), None, Some("A")],
            "market_cap" => [Some(10.0), None, Some(30.0), Some(40.0)]
        )?;
        let (out, stats) = apply(
            frame,
            Spec {
                industry: Some(PanelColumn::IndustryL1),
                market_cap: true,
            },
        )?;
        assert_eq!(stats.industry_missing_factor_rows, 1);
        assert_eq!(stats.market_cap_missing_factor_rows, 1);
        assert_eq!(stats.regression_dates, 1);
        assert_eq!(values(&out), [Some(0.0), None, None, None]);
        Ok(())
    }

    #[test]
    fn shared_context_matches_direct_apply() -> Result<()> {
        let day1 = date(2025, 1, 1);
        let day2 = date(2025, 1, 2);
        let dates = vec![day1; 4]
            .into_iter()
            .chain([day2; 3])
            .collect::<Vec<_>>();
        let frame = df!(
            "signal_date" => dates.clone(),
            "symbol_id" => ["A", "B", "C", "D", "A", "B", "C"],
            "market" => ["XSHE"; 7],
            "value" => [1.0, 4.0, 2.0, f64::NAN, 2.0, 5.0, 9.0],
            "industry_l2" => [Some("A"), Some("A"), Some("B"), None, Some("A"), Some("B"), Some("B")],
            "market_cap" => [Some(10.0), Some(20.0), None, Some(40.0), Some(8.0), Some(12.0), Some(18.0)]
        )?;
        let panel = df!(
            "date" => dates,
            "symbol_id" => ["A", "B", "C", "D", "A", "B", "C"],
            "market" => ["XSHE"; 7],
            "open" => [Some(1.0); 7],
            "industry_l2" => [Some("A"), Some("A"), Some("B"), None, Some("A"), Some("B"), Some("B")],
            "market_cap" => [Some(10.0), Some(20.0), None, Some(40.0), Some(8.0), Some(12.0), Some(18.0)]
        )?;
        let spec = Spec {
            industry: Some(PanelColumn::IndustryL2),
            market_cap: true,
        };
        let context = Context::prepare(&panel, spec, day1, day2)?;
        let (shared, shared_stats) = context.apply(frame.clone())?;
        let (direct, direct_stats) = apply(frame, spec)?;
        assert_eq!(shared_stats, direct_stats);
        assert!(shared.equals_missing(&direct));
        Ok(())
    }

    #[test]
    fn constant_log_cap_within_groups_falls_back_to_demeaning() -> Result<()> {
        let day = date(2025, 1, 1);
        let frame = df!(
            "signal_date" => [day; 4],
            "symbol_id" => ["A", "B", "C", "D"],
            "market" => ["XSHE"; 4],
            "value" => [1.0, 2.0, 4.0, 8.0],
            "industry_l1" => [Some("A"), Some("A"), Some("B"), Some("B")],
            "market_cap" => [Some(10.0); 4]
        )?;
        let (out, stats) = apply(
            frame,
            Spec {
                industry: Some(PanelColumn::IndustryL1),
                market_cap: true,
            },
        )?;
        assert_eq!(values(&out), [Some(-0.5), Some(0.5), Some(-2.0), Some(2.0)]);
        assert_eq!(stats.market_cap_singular_dates, 1);
        Ok(())
    }
}
