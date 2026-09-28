//! 因子回测的运行配置；同一结构既可从 TOML 读取，也可由命令行覆盖。

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use chrono::{Months, NaiveDate};
use serde::Deserialize;

/// 默认股票池前缀：沪深主板、创业板和科创板。
pub const DEFAULT_PREFIXES: &[&str] = &[
    "000", "001", "002", "003", "300", "301", "600", "601", "603", "605", "688", "689",
];

/// 单因子研究的一次运行参数。
#[derive(Debug, Clone, Deserialize)]
pub struct ResearchConfig {
    /// alpha101 因子名，例如 alpha003；未知名字在运行时报错。
    pub factor: String,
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
    /// 结果目录；缺省为 .data/backtests/{factor}_{start}_{end}。
    #[serde(default)]
    pub output_dir: Option<PathBuf>,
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
        toml::from_str(text).context("invalid research TOML config")
    }

    pub fn output_dir(&self) -> PathBuf {
        self.output_dir.clone().unwrap_or_else(|| {
            PathBuf::from(format!(
                ".data/backtests/{}_{}_{}",
                self.factor,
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
        ensure!(!self.factor.trim().is_empty(), "factor must not be empty");
        ensure!(self.start <= self.end, "start must not be after end");
        ensure!(self.label_lag >= 1, "label lag must be positive");
        ensure!(
            self.start
                .checked_sub_months(Months::new(self.warmup_months))
                .is_some(),
            "warmup start is out of range"
        );
        ensure!(
            self.end
                .checked_add_months(Months::new(self.label_months))
                .is_some(),
            "label data end is out of range"
        );
        ensure!(
            !self.universe.active_prefixes().is_empty(),
            "universe prefixes are empty"
        );
        Ok(())
    }
}

/// 历史股票池策略；决定加载哪些代码以及如何在信号日屏蔽样本。
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct UniversePolicy {
    /// 证券代码前缀白名单（不含市场后缀的代码或完整代码均可匹配）。
    pub prefixes: Vec<String>,
    /// 信号日 ST / *ST 屏蔽因子输入，但保留日历行与全部标签价格。
    pub exclude_st: bool,
    /// 是否包含科创板（688/689 前缀）。
    pub include_star: bool,
}

impl Default for UniversePolicy {
    fn default() -> Self {
        Self {
            prefixes: DEFAULT_PREFIXES.iter().map(|s| (*s).to_owned()).collect(),
            exclude_st: true,
            include_star: true,
        }
    }
}

impl UniversePolicy {
    /// 生效前缀：include_star 关闭时剔除 688/689。
    pub fn active_prefixes(&self) -> Vec<&str> {
        self.prefixes
            .iter()
            .map(String::as_str)
            .filter(|prefix| {
                self.include_star || !prefix.starts_with("688") && !prefix.starts_with("689")
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_defaults_and_overrides() -> Result<()> {
        let config = ResearchConfig::parse(
            r#"
factor = "alpha003"
start = "2010-01-01"
end = "2019-04-30"
yearly = true
label_lag = 2

[universe]
exclude_st = false
"#,
        )?;
        assert_eq!(config.warmup_start().to_string(), "2009-11-01");
        assert_eq!(config.label_data_end().to_string(), "2019-05-30");
        assert_eq!(config.label_lag, 2);
        assert!(!config.universe.exclude_st);
        assert!(config.yearly);
        assert_eq!(
            config.output_dir().to_string_lossy(),
            ".data/backtests/alpha003_20100101_20190430"
        );
        config.validate()?;
        Ok(())
    }

    #[test]
    fn minimal_config_uses_defaults() -> Result<()> {
        let config = ResearchConfig::parse(
            r#"
factor = "alpha001"
start = "2025-01-01"
end = "2025-12-31"
"#,
        )?;
        assert_eq!(config.label_lag, 1);
        assert_eq!(config.universe.prefixes, DEFAULT_PREFIXES);
        assert_eq!(
            config.universe.active_prefixes().len(),
            DEFAULT_PREFIXES.len()
        );
        assert!(config.universe.exclude_st && config.universe.include_star);
        config.validate()?;
        Ok(())
    }

    #[test]
    fn invalid_configs_are_rejected() {
        let missing_factor =
            ResearchConfig::parse("start = \"2025-01-01\"\nend = \"2025-12-31\"\n");
        let error = missing_factor.unwrap_err();
        assert_eq!(error.to_string(), "invalid research TOML config");
        assert!(error.downcast_ref::<toml::de::Error>().is_some());
        let mut config = ResearchConfig::parse(
            "factor = \"alpha003\"\nstart = \"2019-04-30\"\nend = \"2010-01-01\"\n",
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
    }

    #[test]
    fn config_read_errors_keep_path_and_io_cause() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml/missing.toml");
        let research_error = ResearchConfig::load(&path).unwrap_err();
        let database_error = crate::common::config::DatabaseConfig::load(&path)
            .err()
            .unwrap();
        for error in [research_error, database_error] {
            assert!(error.to_string().contains(&path.display().to_string()));
            assert!(error.downcast_ref::<std::io::Error>().is_some());
        }
    }
}
