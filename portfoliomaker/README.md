# PortfolioMaker

用 LightGBM 将 A 股因子合成选股分数，预测未来 5 个交易日的收益排名。默认每季度重训，每 5 个交易日调仓。分数越高，排名越靠前。

## 首次运行

在 `portfoliomaker/` 目录下使用 Python 3.11+。先用 [PrismAlpha](../prismalpha/README.md) 将所选因子写入 DuckDB。

```sh
python3 -m venv .venv
source .venv/bin/activate
python -m pip install -e .
cp -n config.example.toml config.local.toml
```

打开 `config.local.toml`，按实际数据调整[示例配置](config.example.toml)中的因子、日期和路径。默认使用 `alpha101.alpha001` 至 `alpha101.alpha020`，因子库位置由 `../prismalpha/config.local.toml` 指定。

<details>
<summary>还没有 ../.data/portfoliomaker/snapshot？先导出训练快照</summary>

快照需覆盖训练、验证和预测期。以下日期与示例配置配套，要求 PrismAlpha 使用 `label_lag=1`。

```sh
cargo build --release --manifest-path ../prismalpha/Cargo.toml
mkdir -p ../.data/portfoliomaker
../prismalpha/target/release/prismalpha export-training-data \
  --config ../prismalpha/config.local.toml --start 2022-01-01 --end 2026-09-26 \
  --output-dir ../.data/portfoliomaker/snapshot
```

</details>

## 训练与回测

```sh
portfolio-maker prepare --config config.local.toml
portfolio-maker train --config config.local.toml
portfolio-maker backtest --config config.local.toml
```

默认结果在 `../.data/portfoliomaker/run_5d/`。用 `scores.csv` 查看样本外分数，`metrics.json` 查看 Rank IC，`backtest/` 查看扣费净值、回撤和换手。

**已有结果不会被覆盖。** 重训时换一个 `output_dir`，重新准备数据时换一个 `cache_dir`。

## 预测最新交易日

```sh
portfolio-maker predict --config config.local.toml --output ../.data/portfoliomaker/latest_scores.csv
```

默认给缓存中的最新交易日打分，可加 `--date YYYY-MM-DD`。预测使用当时可用的最近模型，无需未来收益标签，也不会自动重训。

更新行情后，导出新快照，修改 `snapshot_dir` 和 `cache_dir`，重新执行 `prepare`。保留原 `output_dir`，为 `--output` 指定新文件。

<details>
<summary>对比等权基线与绘制净值图</summary>

```sh
portfolio-maker backtest --config config.local.toml \
  --scores ../.data/portfoliomaker/run_5d/baseline_scores.csv --output-dir ../.data/portfoliomaker/run_5d/baseline_backtest
python3 ../prismalpha/scripts/plot_backtest.py ../.data/portfoliomaker/run_5d/backtest --horizon 5
```

回测沿用快照的股票池和费用。可用 `--rust-bin` 指定 PrismAlpha 路径。

</details>

<details>
<summary>训练与回测口径</summary>

- 按训练 24 个月、验证 6 个月、预测 3 个月滚动。训练和验证样本的标签退出日必须早于下一段起点。
- 用复权开盘价计算 `open(t+6) / open(t+1) - 1`，在每日有标签的截面上取平均并列秩，转为百分位后减 0.5。每天总权重相同，按验证集 L2 损失早停。
- 原始因子不填充，零值有效。全因子缺失的股票不参与训练和打分。基线按训练期日均 IC 确定方向，再等权平均因子百分位排名。
- 默认分十组，Q10 分数最高，并列不拆组。信号次日开盘执行，截止日不强制平仓。Rank ICIR 不年化，净值按实际模拟持仓计算。

</details>

<details>
<summary>数据校验与旧库升级</summary>

- 相对路径以各自的 TOML 所在目录为准。`prepare` 只读访问因子库，避免同时写库。快照以 `snapshot.toml`、缓存和训练结果以 `manifest.json` 标记完成。
- 预测校验快照和全部缓存文件的哈希，只加载目标月份的日期、证券代码和因子列。因子顺序、ID、公式版本、计算配置和代码版本须与模型匹配。
- 回测当前实验的模型或基线分数时，核对训练清单中的快照和分数哈希。通过 `--scores` 指定其他路径时，只核对缓存与快照，外部分数来源需自行确认。
- 旧库缺版本或因子版本变化时，用 PrismAlpha 的 `compute --save` 重算该因子的完整历史，或改用新库。重新准备缓存并训练，不能手工补填版本。

</details>

<details>
<summary>运行测试</summary>

```sh
# 合成数据测试
python -m test.test_pipeline
# 额外验证真实因子库与 Rust 回测
python -m test.test_pipeline --database-config ../prismalpha/config.local.toml \
  --rust-bin ../prismalpha/target/release/prismalpha
```

</details>

<details>
<summary>首次历史实验结果</summary>

使用 `alpha001` 至 `alpha020` 训练 9 个季度模型。样本外区间为 2024-07-01 至 2026-09-24，共 546 个信号日。

| 样本外指标 | LightGBM | 因子等权基线 |
| --- | ---: | ---: |
| Q10 扣费年化收益 | 37.87% | 38.32% |
| Q10 最大回撤 | 23.43% | 24.85% |
| Q10 夏普比率 | 1.395 | 1.320 |
| 全截面平均每日 Rank IC | 0.0915 | 0.0632 |

模型的平均 Rank IC 更高，Q10 扣费年化收益略低于等权基线。这段数据已用于比较，后续实验应另留独立测试期。

</details>
