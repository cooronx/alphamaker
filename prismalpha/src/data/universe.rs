use serde::{Deserialize, Serialize};

/// 默认股票池前缀：沪深主板、创业板和科创板。
pub const DEFAULT_PREFIXES: &[&str] = &[
    "000", "001", "002", "003", "300", "301", "600", "601", "603", "605", "688", "689",
];

/// 历史股票池策略；决定加载哪些代码以及如何在信号日屏蔽样本。
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct UniversePolicy {
    /// 证券代码前缀白名单（不含市场后缀的代码或完整代码均可匹配）。
    pub prefixes: Vec<String>,
    /// 信号日 ST / *ST 屏蔽因子输入，但保留日历行与全部标签价格。
    pub exclude_st: bool,
    /// 退市整理期默认排除，与 ST 过滤独立。
    pub exclude_delisting: bool,
    /// 是否包含科创板（688/689 前缀）。
    pub include_star: bool,
}

impl Default for UniversePolicy {
    fn default() -> Self {
        Self {
            prefixes: DEFAULT_PREFIXES.iter().map(|s| (*s).to_owned()).collect(),
            exclude_st: true,
            exclude_delisting: true,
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
