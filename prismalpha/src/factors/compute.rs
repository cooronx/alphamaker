//! 共享历史面板。计算原始信号只依赖历史行情和股票池策略。
use super::FactorSpec;
use crate::{
    data::{UniversePolicy, during, panel, schema},
    domain::StEvent,
};
use anyhow::{Context, Result, ensure};
use chrono::NaiveDate;
use polars::prelude::{DataFrame, IntoLazy, col, lit};

pub struct FactorPanel {
    pub(crate) masked: DataFrame,
    pub warmup_days: usize,
    start: NaiveDate,
    end: NaiveDate,
}

impl FactorPanel {
    /// 按证券和日期排序一次，单因子与批量计算都复用此面板。
    pub fn prepare(
        panel: &DataFrame,
        st_events: &[StEvent],
        policy: &UniversePolicy,
        start: NaiveDate,
        end: NaiveDate,
    ) -> Result<Self> {
        ensure!(start <= end, "invalid signal date range");
        let sorted = panel
            .clone()
            .lazy()
            .sort(
                ["symbol_id", "market", "instrument_type", "date"],
                Default::default(),
            )
            .collect()?;
        let masked = if policy.exclude_st || policy.exclude_delisting {
            panel::apply_risk_mask(sorted, st_events, policy)?
        } else {
            panel::mark_unexcluded(sorted)?
        };
        let warmup_days = masked
            .clone()
            .lazy()
            .filter(col("date").lt(lit(start)))
            .select([col("date").n_unique()])
            .collect()?
            .column("date")?
            .u32()?
            .get(0)
            .unwrap_or(0) as usize;

        Ok(Self {
            masked,
            warmup_days,
            start,
            end,
        })
    }

    /// 计算指定因子，返回信号区间内的 signal_date、symbol_id、market、value。
    pub fn compute(&self, spec: &FactorSpec) -> Result<DataFrame> {
        spec.validate_warmup(self.warmup_days)?;
        for &column in spec.required_columns {
            schema::ensure_column(&self.masked, column).with_context(|| {
                format!(
                    "factor {} requires panel column {}",
                    spec.name,
                    column.name()
                )
            })?;
        }
        eprintln!("[compute] Computing {}...", spec.name);
        // 标签尾部只用于计算未来收益，不参与任何因子滚动或截面计算。
        let factor_input = self
            .masked
            .clone()
            .lazy()
            .filter(col(schema::PanelColumn::Date.name()).lt_eq(lit(self.end)));
        let factor_frame = (spec.compute)(factor_input)?
            .filter(during(
                schema::PanelColumn::Date.name(),
                self.start,
                self.end,
            ))
            .select([
                col(schema::PanelColumn::Date.name()).alias("signal_date"),
                col(schema::PanelColumn::SymbolId.name()),
                col(schema::PanelColumn::Market.name()),
                col(spec.name).alias("value"),
            ])
            .collect()?;
        if let Some(check) = spec.check {
            check(&factor_frame)?;
        }

        Ok(factor_frame)
    }
}
