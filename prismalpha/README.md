# PrismAlpha

在 `prismalpha/` 下运行 `cargo build --release --locked`。默认读取 `config.local.toml`，可用 `--config` 指定其他文件。DuckDB 相对路径以配置文件所在目录为准。

## 计算与回测

```bash
# 只生产原始值。按日期区间更新 DuckDB，也可以单独导出 Parquet。
./target/release/prismalpha compute --factor alpha001 --save
./target/release/prismalpha compute --factor alpha001,alpha003 --output-dir .data/signals
./target/release/prismalpha compute --group alpha101 --save

# 复用已有因子，改变费用或中性化方式
./target/release/prismalpha backtest --factor alpha001 --from-store --fee-rate 0.001
./target/release/prismalpha backtest --factor alpha001 --from-store --market-cap-neutralization true

# 直接计算并回测，追加 --save 可在回测成功后保存原始值
./target/release/prismalpha backtest --factor alpha001
```

- `--start` 和 `--end` 都包含当天。增量更新时显式指定要重算的区间。显式因子优先于组，未配置选择时运行全部注册因子。
- `compute` 只读取预热期到信号截止日的行情。整批按最长窗口检查预热期，当前 Alpha101 组至少需要 251 个预热交易日，需配置足够的 `warmup_months`。Parquet 每个因子一个文件，已有同名文件会报错。
- `backtest --from-store` 只读打开因子库，仍需行情源提供股票池、未来收益、执行价格和基准。可选中性化只影响评估。该选项与 `--save` 互斥。
- `export-training-data` 和 `backtest-scores` 供 [PortfolioMaker](../portfoliomaker/README.md) 使用。外部分数与内置因子共用指标和组合评估，外部模型的组合周期为 5 个交易日。

## 因子库与升级

在 TOML 中设置 `[duckdb_factor]` 的 `path`。它必须与行情库分开。每个因子独立使用事务，重算区间内的旧值会整体替换。DuckDB 只存有限值，`factor_day` 记录每天的有效值数量和构建版本，能区分全空截面和漏算日期。

本次升级更改了版本指纹。首次向旧库写入新版因子时，需覆盖该因子的整个已有区间，或改用新库。请先核对 `factor_meta` 的起止日期。公式、算子、行情处理、股票池、预热和数据源口径会影响兼容性。单独修改回测或报告源码不会触发全量重算。

读库回测可以评估历史公式版本，审计文件记录所用版本。股票池、预热和数据源配置需与生产时一致。没有版本记录的因子不能读入；没有逐日记录的旧库只能确认有有效值的交易日。

## 模块

- [factors](src/factors/) 计算和保存原始信号，输出 `signal_date, symbol_id, market, value`。
- [backtest](src/backtest/) 使用信号、股票池、标签与行情进行[指标计算](docs/factor_metrics.md)和[组合模拟](docs/portfolio.md)。
- [research](src/research/) 负责取数编排、可选中性化、快照和报告。
