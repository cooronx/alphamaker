# 多因子选股训练

LightGBM 将多个已入库因子合成为选股分数。默认预测未来 5 个交易日的收益排名，
每 5 个交易日调仓，季度重新训练。模型输出是排序分数，不是收益率或持仓权重。

## 安装与运行

使用 Python 3.11+，在本仓库根目录执行以下命令。

```sh
python3 -m venv .venv
source .venv/bin/activate
python -m pip install -e .
portfolio-maker --help
```

[训练配置](config.example.toml)默认与 PrismAlpha 平级部署。配置内的相对路径以配置文件所在目录为准。可复制为 `config.local.toml` 并在下列命令中替换配置文件名。

- `prepare` 读取快照和因子库。`database_config` 默认指向 `../prismalpha/config.local.toml`，也可指定只含 `[duckdb_factor]` 和 `path` 的 TOML。因子库路径相对于该 TOML 解析，程序只读打开数据库。
- `train` 和 `predict` 使用本地快照和缓存，无需安装 Rust。
- 导出快照和执行回测需要 PrismAlpha。默认使用 `../prismalpha/target/release/prismalpha`，回测时可用 `--rust-bin` 指定其他路径。

### 准备快照

已有匹配的快照时可跳过。首次运行先编译 PrismAlpha，再导出标签、股票池和回测行情。起止日期需覆盖训练、验证和测试区间。股票池和费用沿用 PrismAlpha 的配置，要求 `label_lag=1`。

```sh
cargo build --release --manifest-path ../prismalpha/Cargo.toml
mkdir -p .data
../prismalpha/target/release/prismalpha export-training-data \
  --config ../prismalpha/config.local.toml --start 2022-01-01 --end 2026-09-26 \
  --output-dir .data/snapshot
```

### 训练与回测

准备阶段按历史股票池生成月度 Parquet。因子缺失保留为 NaN，零值仍是有效值。

```sh
portfolio-maker prepare --config config.example.toml
portfolio-maker train --config config.example.toml
portfolio-maker backtest --config config.example.toml
portfolio-maker backtest --config config.example.toml \
  --scores .data/run_5d/baseline_scores.csv \
  --output-dir .data/run_5d/baseline_backtest
```

回测当前 `output_dir` 中的 `scores.csv` 或 `baseline_scores.csv` 时，会核对训练清单中的快照和分数哈希。
通过 `--scores` 指定其他路径时，仍校验快照与缓存的一致性，外部分数的来源由调用方确认。

对缓存中的最新交易日打分，不要求该日已经有未来收益标签；也可指定 `--date YYYY-MM-DD`。
预测仍核对全部缓存文件和快照的哈希，只加载目标月份的日期、证券代码和因子列。
使用该日期之前已训练的最近一个模型，不会自动重训。若要预测新数据，先导出新的快照，
使用新的 `cache_dir` 执行 prepare，然后保持原 `output_dir` 执行 predict。

```sh
portfolio-maker predict --config config.example.toml \
  --output .data/latest_scores.csv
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
公式版本覆盖公式、算子、注册表与计算逻辑。代码版本还覆盖行情数据处理、领域类型、
数据源及 Cargo 配置和锁文件。单独修改回测或报告代码不会改变原始因子版本。
计算配置记录生效股票池前缀、ST 策略、预热月数和
数据源地址及库名，不包含账号口令。日期范围、费用和外部中性化不改变原始因子版本。

同一版本可以增量更新；版本改变时必须完整重算该因子的已有区间，或者使用新因子库。
`prepare` 在同一只读事务中读取元信息、版本和数值，并把版本写入缓存 manifest；训练模型
manifest 保留相同记录，预测会比较全部三个字段，因此同名、同 ID 也不能混用不同口径。
检查读取的是冻结缓存的版本，不要求原数据库仍然保持训练时的状态。

旧库的数据不会被自动赋予当前版本：先用当前 Rust 程序对所选因子的完整已有区间
执行 [PrismAlpha](../prismalpha/README.md) 的 `compute --save`，再导出/准备新的快照和缓存并重新训练；也可以将 `[duckdb_factor].path`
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
python3 ../prismalpha/scripts/plot_backtest.py .data/run_5d/backtest --horizon 5
```

## 验证

```sh
# 独立运行合成数据测试
python -m test.test_pipeline
# 可选，验证真实因子库读取和 Rust 回测
python -m test.test_pipeline --database-config ../prismalpha/config.local.toml \
  --rust-bin ../prismalpha/target/release/prismalpha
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

上述历史实验文件保存在 PrismAlpha 的 `.data/portfolio_maker/`，本机可通过 `.data/history/` 访问。新实验写入本仓库的 `.data/`。数据、模型和本地配置不进入 Git。
