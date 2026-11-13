# 多因子选股训练

LightGBM 将多个已入库因子合成为选股分数。默认预测未来 5 个交易日的收益排名，
每 5 个交易日调仓，季度重新训练。模型输出是排序分数，不是收益率或持仓权重。

## 安装与运行

下面命令均在仓库根目录执行，需要 Python 3.11+。数据库连接继续读取被 Git 忽略的
`config.local.toml`；训练参数在 `portfolio_maker/config.example.toml`，其中相对路径以
该配置文件所在目录为基准。

```sh
python3 -m venv .venv
.venv/bin/python -m pip install -e ./portfolio_maker
cargo build --release
```

先导出一份标签、股票池和回测行情快照。该步骤只读取 CQuote、Gildata，
不重新计算因子，也不写数据库。起止日期覆盖后面的训练、验证和测试区间。

```sh
target/release/prismalpha export-training-data \
  --config config.local.toml --start 2022-01-01 --end 2026-09-26 \
  --output-dir .data/portfolio_maker/snapshot
```

股票池和费用沿用 `config.local.toml`，要求 `label_lag=1`（默认值）。
从 `[duckdb_factor]` 指定的 DuckDB 文件读取所选因子，按历史股票池拼成月度 Parquet。
因子缺失保留为 NaN，零值仍是有效值。相对数据库路径以 `database_config` 所在目录为基准。

```sh
.venv/bin/python -m portfolio_maker prepare --config portfolio_maker/config.example.toml
.venv/bin/python -m portfolio_maker train --config portfolio_maker/config.example.toml
```

对模型和简单等权基线分别回测。两者使用同一快照、相同调仓起点与费用规则。

```sh
.venv/bin/python -m portfolio_maker backtest --config portfolio_maker/config.example.toml
.venv/bin/python -m portfolio_maker backtest --config portfolio_maker/config.example.toml \
  --scores .data/portfolio_maker/run_5d/baseline_scores.csv \
  --output-dir .data/portfolio_maker/run_5d/baseline_backtest
```

也可直接调用 Rust，完全不需要数据库：

```sh
target/release/prismalpha backtest-scores \
  --data-dir .data/portfolio_maker/snapshot \
  --scores .data/portfolio_maker/run_5d/scores.csv \
  --output-dir .data/portfolio_maker/run_5d/direct_backtest
```

对缓存中的最新交易日打分，不要求该日已经有未来收益标签；也可指定 `--date YYYY-MM-DD`。
使用该日期之前已训练的最近一个模型，不会自动重训。若要预测新数据，先导出新的快照，
使用新的 `cache_dir` 执行 prepare，然后保持原 `output_dir` 执行 predict。

```sh
.venv/bin/python -m portfolio_maker predict --config portfolio_maker/config.example.toml \
  --output .data/portfolio_maker/latest_scores.csv
```

所有输出目录/预测文件均拒绝覆盖；新实验修改配置中的目录。准备或训练中断后可能留下
部分文件，只有最终生成 `manifest.json` 的目录才算成功。Rust 快照以 `snapshot.toml`
作为完成标记。模型、因子缓存与回测数据不能混用不同版本。

## 训练口径

- 每行是信号日的一只历史入池股票；日期与证券代码只作对齐键，不进入模型。
- 因子使用库中的原始值，不做额外行业中性化或全区间标准化；不向前/向后填充。
- 标签来自 Rust 的复权开盘价：`open(t+6) / open(t+1) - 1`。
- 对每天有未来收益的完整截面取平均并列秩，百分位减 0.5，作为回归目标。
  全因子缺失的股票不参与训练和预测；部分缺失交给 LightGBM。
- 训练日期按过去 24 个月、验证 6 个月、预测 3 个月向前滚动。第一窗为
  2022～2023 年训练、2024 上半年验证、2024 第三季度样本外预测。
- 训练标签的退出日必须早于验证起点，验证标签的退出日必须早于预测起点。
  不随机拆分股票，也不用测试数据决定早停、因子方向或参数。
- 每个交易日的训练总权重相同；使用验证集的排名目标 L2 损失早停。
- 基线为因子截面百分位排名的等权平均，正负方向只看对应窗口训练期的每日 IC 均值。
- 默认十组等权，最高分组为 Q10；原引擎并列不拆组，因此可能有空组。
  每 5 个交易日调仓，次日开盘执行；费用、涨跌停、停牌和缺价估值沿用现有实现。
- Rank ICIR 不年化；5 日收益标签相互重叠。组合净值由真实持仓路径模拟，
  不由这些重叠标签复利拼接。

因子库按名称复用 ID，同时通过 `factor_version` 保存公式版本、计算配置和代码版本。
公式版本是因子实现、注册表与算子源码的 SHA-256；代码版本覆盖 Rust 源码、构建脚本和
Cargo 配置及锁文件，包含未提交修改；当前保守地将任意 Rust 源码改动视为代码版本变化。计算配置记录生效股票池前缀、ST 策略、预热月数和
数据源地址及库名，不包含账号口令。日期范围、费用和外部中性化不改变原始因子版本。

同一版本可以增量更新；版本改变时必须完整重算该因子的已有区间，或者使用新因子库。
`prepare` 在同一只读事务中读取元信息、版本和数值，并把版本写入缓存 manifest；训练模型
manifest 保留相同记录，预测会比较全部三个字段，因此同名、同 ID 也不能混用不同口径。
检查读取的是冻结缓存的版本，不要求原数据库仍然保持训练时的状态。

旧库的数据不会被自动赋予当前版本：先用当前 Rust 程序对所选因子的完整已有区间
执行 `backtest --save`，再导出/准备新的快照和缓存并重新训练；也可以将 `[duckdb_factor].path`
指向新文件保留旧实验。没有版本记录的旧缓存和旧模型会被拒绝，不能靠补填 manifest 迁移。
本项目仍保存实际读取值和文件哈希；版本记录不能补出供应商历史回填的可见时间。

## 输出

| 文件 | 内容 |
| --- | --- |
| `model_YYYYMMDD.txt` | 每个预测窗口的 LightGBM 模型 |
| `manifest.json` | 窗口、实际标签边界、特征顺序、参数、版本、输入与分数哈希 |
| `scores.csv` | 样本外 `signal_date,symbol,score,model_id` |
| `baseline_scores.csv` | 相同日期的简单因子等权基线 |
| `oos.parquet` | 样本外分数、基线和真实未来收益 |
| `model_daily_ic.csv`、`baseline_daily_ic.csv` | 每日 Rank IC、股票数与有效配对数 |
| `metrics.json` | 全期及逐年 IC 汇总 |
| `feature_importance.csv` | 每个窗口的 gain 和 split 重要性 |
| `backtest/`、`baseline_backtest/` | 扣费净值、回撤、换手、基准、覆盖率和分组指标 |

回测行情只覆盖快照截止日；最后不强制平仓、不虚构未来成交。快照中保留的未来价格只供
收益标签使用。现有画图脚本可继续使用：

```sh
python3 scripts/plot_backtest.py .data/portfolio_maker/run_5d/backtest --horizon 5
```

## 验证

```sh
cargo test --offline
cargo build --offline
.venv/bin/python -m portfolio_maker.test_pipeline --rust-bin target/debug/prismalpha
# 可选：连接真实因子库，同时核对 UUID 过滤结果与独立计数。
.venv/bin/python -m portfolio_maker.test_pipeline --database-config config.local.toml
```

检查包括旧库缺失版本的拒绝、同版本新缓存预测、公式/配置/代码版本不匹配的拒绝、旧缓存训练的拒绝、NaN/零值保留、按日期剔除跨界标签、完整训练/预测/模型重载、未来收益缺失时
仍可推理、篡改缓存检测，以及 Python 分数交给 Rust 的完整回测。
还会修改第一段测试期的未来收益，验证该段模型文件和选股分数完全不变。
Rust 检查快照导出、前导零、重复分数、非有限值和整日缺失的拒绝行为。

如果真实库报告文件不存在，先核对 `[duckdb_factor].path`；相对路径以该配置
文件所在目录为基准。DuckDB 是嵌入式数据库，写库期间不要从另一个进程并发准备训练数据。
命令行仍会隐藏配置中的其他数据库口令。

## 首次真实数据运行

本轮使用 `alpha001～alpha020`，覆盖 2022-01-04 至 2026-09-24，
共 5,589,820 个股票日。完成 9 个季度模型，样本外区间为
2024-07-01 至 2026-09-24，共 546 个信号日、约 272 万个股票日预测样本。

| 样本外指标 | LightGBM | 因子等权基线 |
| --- | ---: | ---: |
| Q10 扣费年化收益 | 37.87% | 38.32% |
| Q10 最大回撤 | 23.43% | 24.85% |
| Q10 夏普比率 | 1.395 | 1.320 |
| 全截面平均每日 Rank IC | 0.0915 | 0.0632 |

本轮模型提高了全截面排序指标，Q10 收益尚未超过等权基线。没有据样本外结果
修改训练参数；该结果用于建立首轮对照，不作为后续修改后的独立测试。

数据快照与缓存、9 个模型、分数、报告和图表均保存在被 Git 忽略的
`.data/portfolio_maker/`。本轮详细结果见
`.data/portfolio_maker/run_5d/training_report.md`，最新日期评分见同目录
`latest_scores.csv`。数据库口令、训练数据和模型文件不进入版本库。
