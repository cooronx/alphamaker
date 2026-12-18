//! 日频单因子研究的数据契约，独立于因子算子及数据源。
//!
//! 信号在 signal_date 收盘后可用；收益标签从下一交易日开盘开始，
//! 持有 horizon 个交易日后在开盘退出。收益以小数表示，例如 0.01 表示 1%。
//! 数据准备方负责交易日、复权及历史股票池的时点正确性；本模块只能校验
//! 输入结构和日期先后，不能证明上游未使用未来信息。
//!
//! 三张输入表均以 (signal_date, symbol_id, market) 对齐，不要求行顺序一致。
//! 股票代码不含交易所后缀；market 使用一致的交易所标识，例如 XSHG、XSHE、BJ。
//! 仅支持股票，一次输入一个因子。允许额外列、带类型的空表和不完全匹配的键；
//! universe 表中出现的键表示该日入池，不能根据未来收益是否存在决定入池。
//! 因子值及收益的缺失使用 null 或缺行表示，不能填零；NaN/无穷大应先转为 null。
//!
//! 调用 run 计算 1、5、10 个交易日的 Rank IC、截面回归、分组收益及汇总指标。
//! Rank ICIR = Rank IC 均值 / 样本标准差（ddof=1），不年化；不输出 Pearson IC。
//! 每天做带截距的一元 OLS：return = intercept + beta * value，使用普通标准误检验 beta = 0。
//! regression_t_mean 是每日有效回归 t 值的有符号算术平均，不是 IC 均值的 t 检验。
//! 回归未加入行业、市值及权重；n <= 2、常数截面或数值精度内完全拟合时 t 为空。
//! Rank IC 同向比例为与其均值严格同号的有效期数占比，零值计入分母；均值为零时为空。
//! Rank IC 汇总提供均值及样本标准差（ddof=1）；不足两个有效日期时标准差为空。
//! Rank IC > 0 占比独立于同向比例，以有效 Rank IC 日期数为分母，零计入、空值不计入。
//! 缺少样本、常数截面、零标准差等未定义结果返回 null，不返回 NaN 或无穷大。
//!
//! 分组按当天入池且因子有效的股票计算平均秩：floor((rank-1)*组数/样本数)+1。
//! 并列因子不拆组，因此允许空组和不等大的组；分组不受未来收益缺失影响。
//! 组内收益按有效股票等权，各组跨日平均收益按有效日期等权，不年化、不复利。
//! 单调性为组号与各组跨日平均收益的 Spearman 相关，排除无有效收益的组。
//! 所有 Spearman 计算均先排除不完整数值对，再分别取平均秩。
//! 未提供某个期限的收益时仍输出该期限，收益/相关性为空，覆盖数量为零。

mod input;
pub mod labels;
mod metrics;
mod output;
pub mod portfolio;
mod validation;

pub use input::FactorBacktestInput;
use metrics::assign_quantiles;
pub use metrics::run;
pub use output::FactorBacktestOutput;

pub const PREDICTION_HORIZONS: [u32; 3] = [1, 5, 10];

/// 指标和组合共用一次输入校验及每日截面分组。horizons 只控制组合调仓周期。
pub fn evaluate(
    input: &FactorBacktestInput,
    context: &portfolio::PortfolioContext<'_>,
    horizons: &[u32],
) -> anyhow::Result<(FactorBacktestOutput, portfolio::PortfolioOutput)> {
    input.validate()?;
    let assigned = assign_quantiles(input)?;
    let metrics = metrics::run_with_assigned(input, assigned.clone())?;
    let portfolio = portfolio::run_with_assigned(context, input, horizons, assigned)?;
    Ok((metrics, portfolio))
}
