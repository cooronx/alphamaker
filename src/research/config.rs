//! 因子回测的运行配置；同一结构既可从 TOML 读取，也可由命令行覆盖。

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use chrono::{Months, NaiveDate};
use polars::prelude::*;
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
    #[serde(default)]
    pub label: LabelConfig,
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

impl ResearchConfig {
    /// 读取 TOML 运行配置；缺省字段使用默认值。
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::parse(&fs::read_to_string(path)?)
    }

    fn parse(text: &str) -> io::Result<Self> {
        toml::from_str(text).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid research TOML config: {error}"),
            )
        })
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
    pub fn validate(&self) -> PolarsResult<()> {
        polars_ensure!(!self.factor.trim().is_empty(), InvalidOperation: "factor must not be empty");
        polars_ensure!(self.start <= self.end, InvalidOperation: "start must not be after end");
        polars_ensure!(self.label.lag >= 1, InvalidOperation: "label lag must be positive");
        polars_ensure!(
            self.start.checked_sub_months(Months::new(self.warmup_months)).is_some(),
            InvalidOperation: "warmup start is out of range"
        );
        polars_ensure!(
            self.end.checked_add_months(Months::new(self.label_months)).is_some(),
            InvalidOperation: "label data end is out of range"
        );
        polars_ensure!(!self.universe.active_prefixes().is_empty(), InvalidOperation: "universe prefixes are empty");
        Ok(())
    }
}

/// 未来收益标签的取价口径；lag 为信号日到建仓日之间的交易日数。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelConvention {
    /// 复权开盘价：open(K + lag) -> open(K + lag + horizon)。
    NextOpen,
    /// 复权收盘价：close(K + lag) -> close(K + lag + horizon)。
    NextClose,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(default)]
pub struct LabelConfig {
    pub convention: LabelConvention,
    pub lag: u32,
}

impl Default for LabelConfig {
    fn default() -> Self {
        Self {
            convention: LabelConvention::NextOpen,
            lag: 1,
        }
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
    fn toml_defaults_and_overrides() -> Result<(), Box<dyn std::error::Error>> {
        let config = ResearchConfig::parse(
            r#"
factor = "alpha003"
start = "2010-01-01"
end = "2019-04-30"
yearly = true

[label]
convention = "next_close"
lag = 2

[universe]
exclude_st = false
"#,
        )?;
        assert_eq!(config.warmup_start().to_string(), "2009-11-01");
        assert_eq!(config.label_data_end().to_string(), "2019-05-30");
        assert_eq!(config.label.convention, LabelConvention::NextClose);
        assert_eq!(config.label.lag, 2);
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
    fn minimal_config_uses_defaults() -> Result<(), Box<dyn std::error::Error>> {
        let config = ResearchConfig::parse(
            r#"
factor = "alpha001"
start = "2025-01-01"
end = "2025-12-31"
"#,
        )?;
        assert_eq!(config.label.convention, LabelConvention::NextOpen);
        assert_eq!(config.label.lag, 1);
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
        assert!(missing_factor.is_err());
        let mut config = ResearchConfig::parse(
            "factor = \"alpha003\"\nstart = \"2019-04-30\"\nend = \"2010-01-01\"\n",
        )
        .unwrap();
        assert!(config.validate().is_err());
        config.start = NaiveDate::from_ymd_opt(2010, 1, 1).unwrap();
        config.end = NaiveDate::from_ymd_opt(2019, 4, 30).unwrap();
        config.label.lag = 0;
        assert!(config.validate().is_err());
        config.label.lag = 1;
        config.universe.include_star = false;
        assert_eq!(
            config.universe.active_prefixes(),
            DEFAULT_PREFIXES[..DEFAULT_PREFIXES.len() - 2]
        );
        assert!(config.validate().is_ok());
    }
}
