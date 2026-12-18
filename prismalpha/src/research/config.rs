//! 因子回测的运行配置；同一结构既可从 TOML 读取，也可由命令行覆盖。

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, ensure};
use chrono::{Months, NaiveDate};
use serde::{Deserialize, Serialize};

pub use crate::data::universe::{DEFAULT_PREFIXES, UniversePolicy};

use crate::backtest::portfolio::PortfolioConfig;
pub use crate::backtest::portfolio::SELL_STAMP_TAX_RATE;

/// 因子回测的运行参数；同一结构既可从 TOML 读取，也可由命令行覆盖。
#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ResearchConfig {
    /// 兼容旧版单因子字段；与 `factors` 同时出现时报错。
    #[serde(default)]
    pub factor: Option<String>,
    /// 具体因子列表；非空时覆盖 `factor_group` 的默认全选。
    #[serde(default)]
    pub factors: Vec<String>,
    /// 因子组名；仅在 `factors` 为空时生效。
    #[serde(default)]
    pub factor_group: Option<String>,
    /// 信号区间起点（含）。
    pub start: NaiveDate,
    /// 信号区间终点（含）。
    pub end: NaiveDate,
    /// 预热月数：数据从 start 往前多取，保证因子窗口完整。
    #[serde(default = "default_warmup_months")]
    pub warmup_months: u32,
    /// 标签月数：数据从 end 往后多取，保证未来收益完整。
    #[serde(default = "default_label_months")]
    pub label_months: u32,
    /// 信号日到建仓日的交易日数；1 表示次日开盘建仓。
    #[serde(default = "default_label_lag")]
    pub label_lag: u32,
    #[serde(default)]
    pub universe: UniversePolicy,
    /// 是否在总目录下额外输出逐年结果。
    #[serde(default)]
    pub yearly: bool,
    /// 是否收集并输出逐笔调仓明细；默认关闭，避免长期全市场回测生成超大文件。
    #[serde(default)]
    pub write_trades: bool,
    /// 结果目录；缺省为 ../.data/prismalpha/backtests/{factor}_{start}_{end}。
    #[serde(default)]
    pub output_dir: Option<PathBuf>,
    /// 净值对比的价格指数，使用完整代码。
    #[serde(default = "default_benchmark")]
    pub benchmark: String,
    /// 双边手续费率；卖出另加固定万分之五印花税。
    #[serde(default)]
    pub fee_rate: f64,
    /// 因子后处理：按信号日行业哑变量做截面回归；省略关闭，可选 industry_l1/l2/l3。
    #[serde(default)]
    pub industry_neutralization: Option<String>,
    /// 因子后处理：按信号日 log(总市值) 做截面回归；与行业中性化同时启用时联合回归。
    #[serde(default)]
    pub market_cap_neutralization: bool,
}

pub fn default_benchmark() -> String {
    "000300.XSHG".to_owned()
}

fn default_warmup_months() -> u32 {
    2
}

fn default_label_months() -> u32 {
    1
}

fn default_label_lag() -> u32 {
    1
}

impl From<&ResearchConfig> for PortfolioConfig {
    fn from(c: &ResearchConfig) -> Self {
        Self {
            start: c.start,
            end: c.end,
            label_lag: c.label_lag,
            benchmark: c.benchmark.clone(),
            fee_rate: c.fee_rate,
            write_trades: c.write_trades,
        }
    }
}

impl ResearchConfig {
    /// 读取 TOML 运行配置；缺省字段使用默认值。
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = fs::read_to_string(path)
            .with_context(|| format!("failed to read research config {}", path.display()))?;
        Self::parse(&text)
            .with_context(|| format!("failed to parse research config {}", path.display()))
    }

    fn parse(text: &str) -> Result<Self> {
        // 同一文件包含数据库口令，不能将带源文件片段的 TOML 错误加入错误链。
        toml::from_str(text).map_err(|_| anyhow!("invalid research TOML config"))
    }

    /// 解析本次要运行的因子；显式 `factors` 优先于 `factor_group`。
    pub fn resolve_selection(&self) -> Result<crate::factors::ResolvedSelection> {
        let explicit = match (&self.factor, self.factors.is_empty()) {
            (Some(factor), true) => vec![factor.clone()],
            (Some(_), false) => {
                anyhow::bail!("factor and factors cannot be used together")
            }
            (None, false) => self.factors.clone(),
            (None, true) => Vec::new(),
        };
        crate::factors::resolve(self.factor_group.as_deref(), &explicit)
    }

    /// 结果目录。单因子显式选择保持旧版平铺目录；组和批量选择返回父目录。
    pub fn output_dir(&self, selection: &crate::factors::ResolvedSelection) -> PathBuf {
        self.output_dir.clone().unwrap_or_else(|| {
            let suffix = match (
                &self.industry_neutralization,
                self.market_cap_neutralization,
            ) {
                (None, false) => String::new(),
                (Some(column), false) => format!("_{column}_neutral"),
                (None, true) => "_market_cap_neutral".to_owned(),
                (Some(column), true) => format!("_{column}_market_cap_neutral"),
            };
            let label = if selection.uses_batch_layout() {
                selection.label.as_str()
            } else {
                selection
                    .factors
                    .first()
                    .map(|spec| spec.name)
                    .unwrap_or("all")
            };
            PathBuf::from(format!(
                "../.data/prismalpha/backtests/{label}_{}_{}{suffix}",
                self.start.format("%Y%m%d"),
                self.end.format("%Y%m%d")
            ))
        })
    }

    pub fn warmup_start(&self) -> NaiveDate {
        self.start
            .checked_sub_months(Months::new(self.warmup_months))
            .expect("validate() rejects out-of-range warmup dates")
    }

    pub fn label_data_end(&self) -> NaiveDate {
        self.end
            .checked_add_months(Months::new(self.label_months))
            .expect("validate() rejects out-of-range label dates")
    }

    /// 结构校验；命令行与运行入口共用，保证不会带无效配置启动长查询。
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.industry_neutralization
                .as_deref()
                .is_none_or(|column| matches!(
                    column,
                    "industry_l1" | "industry_l2" | "industry_l3"
                )),
            "industry_neutralization must be industry_l1, industry_l2 or industry_l3 (omit to disable)"
        );
        PortfolioConfig::from(self).validate()?;
        ensure!(
            self.end
                .checked_add_months(Months::new(self.label_months))
                .is_some(),
            "label data end is out of range"
        );
        self.validate_compute()
    }

    pub fn validate_compute(&self) -> Result<()> {
        if let Some(factor) = &self.factor {
            ensure!(!factor.trim().is_empty(), "factor must not be empty");
            ensure!(
                self.factors.is_empty(),
                "factor and factors cannot be used together"
            );
        }
        ensure!(
            self.factors.iter().all(|factor| !factor.trim().is_empty()),
            "factors must not contain empty names"
        );
        ensure!(
            self.factor_group
                .as_deref()
                .is_none_or(|group| !group.trim().is_empty()),
            "factor_group must not be empty"
        );
        ensure!(self.start <= self.end, "start must not be after end");
        ensure!(
            self.start
                .checked_sub_months(Months::new(self.warmup_months))
                .is_some(),
            "warmup start is out of range"
        );
        ensure!(
            !self.universe.active_prefixes().is_empty(),
            "universe prefixes are empty"
        );
        Ok(())
    }
}

impl crate::factors::store::FactorVersion {
    pub fn from_config(
        config: &ResearchConfig,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_defaults_and_overrides() -> Result<()> {
        let config = ResearchConfig::parse(
            r#"
factor = "alpha101.alpha003"
start = "2010-01-01"
end = "2019-04-30"
yearly = true
write_trades = true
label_lag = 2
benchmark = "399001.XSHE"
fee_rate = 0.001
industry_neutralization = "industry_l2"

[universe]
exclude_st = false
"#,
        )?;
        assert_eq!(config.warmup_start().to_string(), "2009-11-01");
        assert_eq!(config.label_data_end().to_string(), "2019-05-30");
        assert_eq!(config.label_lag, 2);
        assert_eq!(config.benchmark, "399001.XSHE");
        assert_eq!(config.fee_rate, 0.001);
        assert_eq!(
            config.industry_neutralization.as_deref(),
            Some("industry_l2")
        );
        assert!(!config.market_cap_neutralization);
        assert!(!config.universe.exclude_st);
        assert!(config.yearly);
        assert!(config.write_trades);
        let selection = config.resolve_selection()?;
        assert_eq!(selection.factor_names(), ["alpha101.alpha003"]);
        assert_eq!(
            config.output_dir(&selection).to_string_lossy(),
            "../.data/prismalpha/backtests/alpha101.alpha003_20100101_20190430_industry_l2_neutral"
        );
        config.validate()?;
        Ok(())
    }

    #[test]
    fn market_cap_neutralization_parses_and_names_output() -> Result<()> {
        let config = ResearchConfig::parse(
            r#"
factor = "alpha101.alpha003"
start = "2025-01-01"
end = "2025-12-31"
market_cap_neutralization = true
"#,
        )?;
        assert!(config.market_cap_neutralization);
        let selection = config.resolve_selection()?;
        assert_eq!(
            config.output_dir(&selection).to_string_lossy(),
            "../.data/prismalpha/backtests/alpha101.alpha003_20250101_20251231_market_cap_neutral"
        );

        let config = ResearchConfig::parse(
            r#"
factor = "alpha101.alpha003"
start = "2025-01-01"
end = "2025-12-31"
industry_neutralization = "industry_l2"
market_cap_neutralization = true
"#,
        )?;
        config.validate()?;
        let selection = config.resolve_selection()?;
        assert_eq!(
            config.output_dir(&selection).to_string_lossy(),
            "../.data/prismalpha/backtests/alpha101.alpha003_20250101_20251231_industry_l2_market_cap_neutral"
        );
        Ok(())
    }

    #[test]
    fn factor_group_and_explicit_factors_parse() -> Result<()> {
        let group = ResearchConfig::parse(
            r#"
factor_group = "alpha101"
start = "2025-01-01"
end = "2025-12-31"
"#,
        )?;
        let selection = group.resolve_selection()?;
        assert_eq!(selection.group.as_deref(), Some("alpha101"));
        assert_eq!(selection.factor_names(), crate::factors::names());
        assert_eq!(
            group.output_dir(&selection).to_string_lossy(),
            "../.data/prismalpha/backtests/alpha101_20250101_20251231"
        );

        let explicit = ResearchConfig::parse(
            r#"
factor_group = "alpha101"
factors = ["alpha101.alpha003", "alpha101.alpha005"]
start = "2025-01-01"
end = "2025-12-31"
"#,
        )?;
        let selection = explicit.resolve_selection()?;
        assert!(selection.group.is_none());
        assert_eq!(
            selection.label,
            "custom_alpha101.alpha003_alpha101.alpha005"
        );
        assert_eq!(
            selection.factor_names(),
            ["alpha101.alpha003", "alpha101.alpha005"]
        );
        assert_eq!(
            explicit.output_dir(&selection).to_string_lossy(),
            "../.data/prismalpha/backtests/custom_alpha101.alpha003_alpha101.alpha005_20250101_20251231"
        );
        explicit.validate()?;
        Ok(())
    }

    #[test]
    fn minimal_config_uses_defaults() -> Result<()> {
        let config = ResearchConfig::parse(
            r#"
factor = "alpha101.alpha001"
start = "2025-01-01"
end = "2025-12-31"
"#,
        )?;
        assert_eq!(config.label_lag, 1);
        assert_eq!(config.benchmark, "000300.XSHG");
        assert_eq!(config.fee_rate, 0.0);
        assert!(config.industry_neutralization.is_none());
        assert!(!config.market_cap_neutralization);
        assert!(!config.write_trades);
        assert_eq!(config.universe.prefixes, DEFAULT_PREFIXES);
        assert_eq!(
            config.universe.active_prefixes().len(),
            DEFAULT_PREFIXES.len()
        );
        assert!(
            config.universe.exclude_st
                && config.universe.exclude_delisting
                && config.universe.include_star
        );
        let selection = config.resolve_selection()?;
        assert_eq!(
            config.output_dir(&selection).to_string_lossy(),
            "../.data/prismalpha/backtests/alpha101.alpha001_20250101_20251231"
        );
        config.validate()?;
        Ok(())
    }

    #[test]
    fn invalid_industry_neutralization_is_rejected() -> Result<()> {
        let config = ResearchConfig::parse(
            "factor='alpha101.alpha001'\nstart='2025-01-01'\nend='2025-01-31'\nindustry_neutralization='industry_l4'",
        )?;
        assert!(
            config
                .validate()
                .unwrap_err()
                .to_string()
                .contains("industry_neutralization")
        );
        Ok(())
    }

    #[test]
    fn invalid_configs_are_rejected() {
        let no_selector =
            ResearchConfig::parse("start = \"2025-01-01\"\nend = \"2025-12-31\"\n").unwrap();
        assert_eq!(
            no_selector.resolve_selection().unwrap().factor_names(),
            crate::factors::names()
        );
        assert!(no_selector.validate().is_ok());

        let unknown_factor = ResearchConfig::parse(
            "factor = \"alpha999\"\nstart = \"2025-01-01\"\nend = \"2025-12-31\"\n",
        )
        .unwrap();
        assert!(unknown_factor.resolve_selection().is_err());
        let unknown_group = ResearchConfig::parse(
            "factor_group = \"alpha999\"\nstart = \"2025-01-01\"\nend = \"2025-12-31\"\n",
        )
        .unwrap();
        assert!(unknown_group.resolve_selection().is_err());

        let mut config = ResearchConfig::parse(
            "factor = \"alpha101.alpha003\"\nstart = \"2019-04-30\"\nend = \"2010-01-01\"\n",
        )
        .unwrap();
        assert!(config.validate().is_err());
        config.start = NaiveDate::from_ymd_opt(2010, 1, 1).unwrap();
        config.end = NaiveDate::from_ymd_opt(2019, 4, 30).unwrap();
        config.label_lag = 0;
        assert!(config.validate().is_err());
        config.label_lag = 1;
        config.universe.include_star = false;
        assert_eq!(
            config.universe.active_prefixes(),
            DEFAULT_PREFIXES[..DEFAULT_PREFIXES.len() - 2]
        );
        assert!(config.validate().is_ok());

        config.factor = Some("alpha101.alpha001".into());
        config.factors = vec!["alpha101.alpha003".into()];
        assert!(config.validate().is_err());
        assert!(config.resolve_selection().is_err());

        config.factors.clear();
        config.factor = Some("".into());
        assert!(config.validate().is_err());

        config.factor = None;
        config.factors = vec!["".into()];
        assert!(config.validate().is_err());

        config.factors.clear();
        config.factor_group = Some("".into());
        assert!(config.validate().is_err());
        config.factor_group = None;

        for fee in [-0.001, 0.9995, 1.0, f64::NAN, f64::INFINITY] {
            config.fee_rate = fee;
            assert!(config.validate().is_err());
        }
        config.fee_rate = 0.0;
        for benchmark in ["", "000300", "000300.INDX", "bad.XSHG"] {
            config.benchmark = benchmark.into();
            assert!(config.validate().is_err());
        }
    }

    #[test]
    fn unified_config_parse_errors_do_not_disclose_passwords() {
        for text in [
            "factor='alpha101.alpha003'\nstart='2024-01-01'\nend='2024-12-31'\n[db_gildata]\npass='private-secret",
            "factor='alpha101.alpha003'\nstart='2024-01-01'\nend='2024-12-31'\nfee_rate='private-secret'",
        ] {
            let error = ResearchConfig::parse(text).unwrap_err();
            for rendered in [
                error.to_string(),
                format!("{error:#}"),
                format!("{error:?}"),
            ] {
                assert!(!rendered.contains("private-secret"));
            }
        }
    }

    #[test]
    fn config_read_errors_keep_path_and_io_cause() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml/missing.toml");
        let research_error = ResearchConfig::load(&path).unwrap_err();
        let database_error = crate::sources::config::DatabaseConfig::load(&path)
            .err()
            .unwrap();
        for error in [research_error, database_error] {
            assert!(error.to_string().contains(&path.display().to_string()));
            assert!(error.downcast_ref::<std::io::Error>().is_some());
        }
    }
}
