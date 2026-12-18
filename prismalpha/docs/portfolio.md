# 分组净值与基准对比

数据库连接和回测参数统一放在 `config.local.toml`，默认直接读取：

```sh
cargo run --release -- backtest
```

也可以用 `--config /path/to/config.toml` 指定另一份完整配置。回测字段放在文件顶层，即第一个 `[db_gildata]` / `[ckdb_cquote]` 表之前：

```toml
factor = "alpha101.alpha003"
start = "2024-01-01"
end = "2024-12-31"
benchmark = "000300.XSHG"
fee_rate = 0.0001
# 可选：省略关闭；支持 industry_l1、industry_l2、industry_l3
industry_neutralization = "industry_l1"
# 可选：市值中性化，使用 log(总市值)；可与行业中性化同时启用
market_cap_neutralization = true
# 可选：输出逐笔调仓明细 rebalance.csv；默认 false
# write_trades = true

# 下方保留现有的 [db_gildata] 和 [ckdb_cquote] 数据库连接配置。
```

本地配置已设置 `fee_rate = 0.0001`，表示买卖各收万分之一；省略该字段时手续费默认为零，卖出印花税仍收取。所有回测日期统一按卖出成交金额另收万分之五（`0.0005`）印花税，不按历史日期切换，也无需新增 TOML 配置。当前配置下买入总费率为 `0.0001`，卖出为 `0.0006`。基准默认沪深 300 价格指数。命令行参数仍可覆盖文件中的回测参数，例如：

```sh
cargo run --release -- backtest --factor alpha101.alpha001 --fee-rate 0.0001 \
  --output-dir ../.data/prismalpha/backtests/alpha101.alpha001_2024
```

逐笔调仓明细默认不收集、不写盘。需要时用 `--write-trades true` 或 TOML 中
`write_trades = true` 开启；全市场长期回测的 `rebalance.csv` 可能有上千万行、
数 GB，通常只在排查成交和持仓时开启。

`backtest` 默认只把回测结果写进 `../.data/prismalpha/backtest.duckdb`。使用 `--backtest-db` 可指定其他文件。日期不参与方案匹配，同一方案下重跑因子会整体替换该因子相应周期的记录。各因子独立提交，失败时保留该因子原有结果。基准曲线只存方案指定的主基准。

指定 `--output-dir`、配置 `output_dir` 或开启逐年报告、逐笔明细时会额外输出下文所述的 CSV 报告。

如需同时保存原始因子值，使用以下命令。

```sh
cargo run --release -- backtest --save
```

`--save` 使用 `[duckdb_factor]` 指定的本地文件，写入 `factor_meta` 和
`factor_data` 和 `factor_version`；首次连接时自动执行 `init.sql` 建表。`factor_id` 为 DuckDB
`UUID`，新因子默认由 `uuid()` 生成，同名因子复用已有 id。`factor_data.symbol`
保存带市场后缀的完整代码（例如 `000001.XSHE`），只写入有限因子值，空值不写入。
每次保存会在同一事务内替换该因子 `start..=end` 的全部旧值，包括本次变空或已移出股票池的证券；区间外数据及其他因子不变。全空结果也会清除区间内旧值，写入失败则整次回滚。元信息日期范围表示已计算区间的并集，不保证区间内每天都有有效值。
入库的是中性化前的原始因子值，因此 `--industry-neutralization` 和 `--market-cap-neutralization` 不会改变写入内容。
未配置 `[duckdb_factor]` 时普通回测仍可运行，只有 `--save` 会报错。相对路径以配置文件所在目录为基准。

```toml
[duckdb_factor]
path = "../.data/prismalpha/factordb.duckdb"
```

`config.local.toml` 包含连接口令，继续由 Git 忽略。

中性化在原始因子计算及校验后、IC 和分组前执行。每个信号日，在有效股票池中只使用因子值有限且已启用控制变量完整的股票，做一次横截面 OLS：行业中性化加入申万行业哑变量，市值中性化加入 `log(总市值)`，回归含截距。行业和市值同时启用时两者在同一次回归中联合拟合，取同一个残差，而不是先行业去均值再单独做市值回归。只启用行业控制时，结果等价于行业内去均值；只启用市值控制时，等价于以 log 市值为解释变量的一元回归。

缺失行业、缺失或非正市值的因子值置空；股票池分母保持不变，覆盖率体现损失，`data_audit.txt` 记录 `industry_missing_factor_rows`、`market_cap_missing_factor_rows`、`neutralization_regression_dates` 和 `market_cap_singular_dates`。不额外缩尾或标准化，也不约束组合行业或市值权重。普通股票历史行业以公告日生效，科创板取生效日与公告日较晚者；不保证供应商历史回填数据的实际入库时间。

命令行可用 `--industry-neutralization industry_l1` 开启行业中性化、`--market-cap-neutralization true` 开启市值中性化；`--industry-neutralization none` 或 `--market-cap-neutralization false` 分别关闭。行业中性化启用时默认结果目录增加 `_industry_l1_neutral` 等后缀；只启用市值中性化时增加 `_market_cap_neutral`；同时启用时增加 `_industry_l1_market_cap_neutral`。显式 `output_dir` 仍按指定目录写入。省略配置时保留原行为。

## 批量因子与因子组

一次运行可以回测多个因子。因子组定义在代码中（当前为 `alpha101`），配置文件只负责选择：

```toml
# 可选：运行该组的全部因子
factor_group = "alpha101"

# 可选：显式列出因子；非空时覆盖 factor_group 的默认全选
factors = ["alpha101.alpha003", "alpha101.alpha005"]

start = "2022-01-01"
end = "2026-09-26"
```

解析规则：

- 不写 `factor_group`、也不写 `factors`：运行全部已注册因子。
- 只写 `factor_group`：运行该组全部因子。
- 写 `factors`：只运行列出的因子，`factor_group` 只作为默认集合，不限制列表成员。
- 旧字段 `factor = "alpha101.alpha003"` 仍可用，等价于单元素 `factors`；不能与 `factors` 同时出现。

命令行可覆盖配置：

```sh
# 运行 alpha101 组全部因子
cargo run --release -- backtest --group alpha101

# 只运行组内两个因子；--factor 可重复，也可用逗号分隔
cargo run --release -- backtest --group alpha101 \
  --factor alpha101.alpha003 --factor alpha101.alpha005
cargo run --release -- backtest --factor alpha101.alpha003,alpha101.alpha005
```

开启文件导出且未指定目录时，单因子默认目录例如
`../.data/prismalpha/backtests/alpha101.alpha003_20240101_20241231/`，原有画图命令可直接使用。组或
多因子运行把 `output_dir` 当作父目录，每个因子写入独立子目录：

```text
../.data/prismalpha/backtests/alpha101_20220101_20260926/
  batch_summary.csv
  batch_audit.txt
  batch_failures.csv        # 仅在有因子失败时生成
  alpha101.alpha001/
    summary.csv
    ic.csv
    quantile_returns.csv
    ...
  alpha101.alpha003/
    ...
```

`batch_summary.csv` 追加 `factor`、`factor_group` 两列，每个因子每个期限一行。
数据加载、标准面板、ST 屏蔽、股票池和 1/5/10 日收益标签只准备一次，各因子共享；
因子值、指标和组合模拟仍按因子分别计算。单个因子失败不会中断其余因子，失败原因打印在终端，开启文件导出时另写入
`batch_failures.csv`，命令最终返回非零状态。`--save` 在批量模式下逐因子写入
DuckDB 因子库，不会把所有因子值同时留在内存。

## 计算口径

- `exclude_st=true` 同时读取普通股票的 `lc_specialtrade` 与科创板的 `lc_stibspecialnotice`。科创板采用明确的简称变更、风险实施和撤销事件（`101011/101319/101320/101327/101328`），按变更后的简称恢复历史 ST／*ST 状态，不使用当前证券简称倒推历史。
- 公告日与生效日都不晚于信号日才应用事件；“可能被实施风险警示”等提示不改变状态。`NoticeEndDate` 不是 ST 状态结束日期，摘帽以之后的有效变更为准；更名为“退市XX”不会清除已有风险屏蔽。重复事件去重；所选状态事件缺少日期或文本无法解析时会报错，避免默认为正常股票。
- 沿用因子研究的十组平均秩分组。组号从低因子到高因子；并列不拆组，允许空组。分组只依赖信号日入池股票及因子，不依赖未来收益。
- 每个分组独立运行 1、5、10 交易日三个调仓周期，总计 30 个组合。以 `start..end` 内第一个交易日为首个信号日，各周期从这一天开始计数；第 `lag` 个交易日后的开盘执行，默认 `lag=1`。
- 首个信号日收盘净值为 1，执行前持有现金。每日按复权收盘价估值；持有期间复权份额不变、权重自然漂移。调仓仅交易目标差额，正常成交时按扣费后的净资产等权。
- 先卖后买。无法卖出的持仓继续保留；现金不足时按比例缩减买单。无法买入的份额留现金，不向其他股票重新分配；空组卖出可交易持仓后持有现金。未成交部分不会自动跨日重试，下一次计划调仓重新生成目标。
- 日线成交模型要求有效开盘价及正成交量；开盘涨停不买、开盘跌停不卖。使用日线成交量识别无交易日，未模拟集合竞价排队、盘中恢复成交或成交量容量约束。
- 缺失持仓收盘价时沿用最近已知的复权价（当天有效开盘价优先于上一日估值），记录 `stale_price_count`。长期缺价或退市不会自动核销，净值可能长期保留过时估值，需结合该字段审查。
- 基准在与组合相同的首次执行日按开盘价买入，此后按收盘价估值；此前净值为 1。基准使用价格指数、不扣费用；执行起点或后续收盘行情缺失时整个运行报错。
- 净值只计算到 `end` 内最后一个交易日，不强制清仓、不扣虚拟平仓费，也不延长到标签数据末尾。临近区间结束、尚未到执行日的信号不交易。
- 手续费按买卖实际成交金额双边收取，印花税仅在卖出成交时收取；未成交订单不收税费。费用求解、可用现金和目标仓位均计入印花税。
- 使用可分割的复权份额；不计整手限制、滑点和现金利息。股票复权沿用已有累计复权因子口径；价格指数不代表包含分红的全收益基准。
- `--yearly true` 仍输出逐年因子分析；组合净值在总目录连续运行，不在跨年时重置。Python 可按日期切分查看年份。

## 可选导出文件

原有因子分析文件继续输出，新增以下组合表（`rebalance.csv` 可选）：

| 文件 | 主键 | 其他字段 |
| --- | --- | --- |
| `portfolio_daily.csv` | `date, horizon, quantile` | `daily_return, nav, drawdown, holding_count, cash_weight, turnover, fee, stale_price_count` |
| `benchmark_daily.csv` | `date, benchmark` | `daily_return, nav` |
| `portfolio_summary.csv` | `horizon, quantile` | `trading_days, total_return, annualized_return, annualized_volatility, sharpe, max_drawdown, total_turnover, total_fees, benchmark_return, relative_return` |
| `rebalance.csv`（可选） | `date, horizon, quantile, symbol_id, market` | `signal_date, before_weight, target_weight, after_weight, quantity_delta, traded_value, fee, status` |

`rebalance.csv` 仅在 `write_trades=true` 时生成；默认关闭。

`horizon` 在组合文件中表示调仓周期。收益和权重均为小数。`drawdown = nav / 历史最高净值 - 1`，非正；汇总 `max_drawdown` 为对应最大跌幅，非负。

`turnover = (买入金额 + 卖出金额) / 调仓前开盘净资产`，初次满仓约为 1，全部换仓约为 2。`fee` 和 `traded_value` 以初始资本 1 为单位；`fee`、`total_fees` 均包含手续费与卖出印花税，后者为费用金额之和，不是费率之和。`quantity_delta` 为复权份额变化，不是实际股数。调仓前权重以扣费前净资产计，调仓后权重以扣费后净资产计；目标等权可能因交易受限而无法达到。

`status` 为 `filled`、`partial`、`blocked_buy`、`blocked_sell` 或 `unchanged`；`partial` 包括现金不足导致完全未买入。调仓表记录当前持仓与目标股票的并集；完全空仓且目标为空时无证券记录。

汇总按 252 个交易日年化，标准差使用 `ddof=1`，Sharpe 的无风险利率为零。首个初始净值行不计入收益样本，其后的现金等待日计入；样本不足或零波动时 Sharpe 为空。`relative_return = 组合期末净值 / 基准期末净值 - 1`。

## Python 画图

独立脚本只读取已有 CSV，不访问数据库，也不读取大型 `rebalance.csv`。依赖 NumPy 和 Matplotlib；环境中缺少时安装：

```sh
python3 -m pip install numpy matplotlib
```

对现有回测结果生成图片：

```sh
python3 scripts/plot_backtest.py ../.data/prismalpha/backtests/alpha101.alpha003_20100101_20190430
```

默认写入输入目录的 `plots/h1/`、`plots/h5/`、`plots/h10/`，每个周期各生成下面 7 类图片，共 21 张 **PNG**，默认 200 DPI。重复执行会覆盖同名图片，CSV 保持不变。图内标题、图例、坐标轴与说明均使用中文，基准显示中文名称：沪深300、中证500、中证1000。新回测默认额外加载中证500（`000905.XSHG`）、中证1000（`000852.XSHG`），与配置的主基准一起写入 `benchmark_daily.csv`；汇总指标仍以配置的主基准计算。旧 CSV 仅有一个基准时仍可绘图，补齐两条指数需重新运行回测。脚本自动选择已安装的中文字体（如思源黑体、微软雅黑、苹方或 Droid Sans Fallback）；未找到字体时会提示安装，避免生成乱码。

| 文件后缀 | 内容与口径 |
| --- | --- |
| `01_performance.png` | Q1、最高分组、基准净值与回撤；组合净值已扣模拟费用 |
| `02_quantile_nav.png` | 所有分组净值，突出两端分组，基准使用虚线 |
| `03_relative_nav.png` | 两端分组净值 ÷ 各基准净值；每个基准一个子图，以 1 为比较线 |
| `04_rank_ic.png` | 每日 Rank IC、20 个连续有效交易日滚动均值、均值、非年化 ICIR 和正值比例 |
| `05_forward_returns.png` | 各组平均未来持有期收益，未扣费；不可用于复利构造净值 |
| `06_annual_returns.png` | 所有分组及基准的年度复利收益热力图；保留每年首个交易日收益 |
| `07_diagnostics.png` | 有效因子／股票池、有效因子收益配对／股票池，以及各组现金比例和缺价持仓数量 |

文件夹 `h1`、`h5`、`h10` 表示周期。组合图中的周期是调仓周期，因子图中的周期是未来收益标签期限。年度收益只使用实际覆盖的日期，边界年份用 `*` 提示，不将不足一年的收益年化。回撤从每日净值计算；缺失 IC、缺失分组收益与零分母覆盖率均不会补成零。

图中因子名、手续费和印花税率来自同目录 `data_audit.txt`，基准和实际日期来自 CSV；未提供审计信息时标为未记录。旧版明确未计印花税的回测会标为“未计入（旧回测）”。新增税费不会自动修改已有 CSV 或图片，需重新运行回测和绘图脚本，才能得到扣税后的净值。脚本检查必需字段、日期对齐、重复组合日期，以及每日收益和净值的一致性。

只画五日周期、使用对数净值坐标，或指定输出目录：

```sh
python3 scripts/plot_backtest.py ../.data/prismalpha/backtests/alpha101.alpha003_20100101_20190430 \
  --horizon 5 --log-nav --output-dir ../.data/prismalpha/plots/alpha101.alpha003 --dpi 200
```

运行轻量计算检查（跨年复利、缺失值、滚动窗口和 CSV 读取）：

```sh
python3 scripts/test_plot_backtest.py
```

## 运行进度与性能回归

终端会显示数据加载批次，以及面板、因子、标签、指标、持仓模拟和 CSV 写出的阶段耗时。开启逐笔明细时，长期全市场回测的 `rebalance.csv` 可能很大，写出时会显示行数。

调仓费用求解先把手续费写成关于目标净资产的分段线性函数，再直接解一元一次方程；只有解越过分界点、买卖方向变化时才重解。手动运行其 release 性能回归：

```sh
cargo test --release rebalance_large_universe --lib -- --ignored --nocapture
```

该检查同时验证费用守恒；因耗时阈值依赖运行环境，默认测试不执行它。

风控查询的数据库回归可使用现有 `config.local.toml` 执行，只读数据库：

```sh
cargo test --release sources::gildata::risk::tests --lib -- --ignored --nocapture
```

检查普通股票风控，以及科创板 ST 实施、摘帽、状态升级、两种查询入口一致性和回测面板屏蔽。旧回测结果仍使用旧风控口径，需要重新回测后再评价因子表现。

### 因子预热检查

`warmup_months` 默认仍为 2，但运行前会按实际交易日历检查所选因子的窗口需求。
不足时直接报错并提示调大配置，在数据库行情批量加载前停止；批量运行按最长需求检查。
例如 `alpha101.alpha019`、`alpha101.alpha039` 需要信号日前 250 个交易日，`alpha101.alpha024` 需要 199 个，
`alpha101.alpha032` 需要 234 个，`alpha101.alpha048` 需要 251 个。需求包含嵌套窗口、滞后及首日收益为空的影响。
新股和停牌造成的个股历史不足仍保留为空值；预热检查只保证市场日历长度，不填补缺失行情。

### 因子计算版本

`factor_version` 为每个因子 ID 保存公式源码哈希、计算配置和代码哈希。
构建时自动生成 SHA-256，覆盖未提交源码；计算配置只保存股票池、ST、预热和数据源身份，
不包含连接账号口令。版本相同才能增量保存。版本不同或旧值没有版本时，必须覆盖
元信息中的完整已有区间（含空值日期），否则整次入库回滚；也可切换到新数据库保留旧结果。
首次给旧库建版本表不会为旧值猜测版本。

完整重算会更新当前版本；数据库不并存同名因子的多个版本。历史实验通过独立库、
冻结的训练缓存和模型 manifest 保留。Python 训练与预测的版本核对及旧数据升级流程
见独立仓库 Portfolio Maker 的 README。平级部署时，路径为 `../portfoliomaker/README.md`（相对于 PrismAlpha 仓库根目录）。
