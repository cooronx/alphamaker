# PrismAlpha

用 [qdata](../qdata/README.md) 的行情计算 A 股因子，保存到 DuckDB 并回测。

## 快速开始

在 `prismalpha/` 目录下编译。

```sh
cargo build --release --locked
```

在 `config.local.toml` 中设置日期和数据库路径。计算因子需要预热期行情。按默认设置回测时，还需准备结束日期之后至少 11 个交易日的行情。

```toml
start = "2025-01-01"
end = "2025-12-31"

[duckdb_qdata]
path = "../.data/qdata/qdata.duckdb"

[duckdb_factor]
path = "../.data/prismalpha/factordb.duckdb"
```

因子名统一使用 `group.name`，例如 `alpha101.alpha001`。组名和因子名只能包含小写字母、数字和下划线。使用 `--group alpha101` 选择整组，配置文件中的 `factor` 和 `factors` 也使用全名。

计算并保存因子，再用已保存的因子回测。

```sh
./target/release/prismalpha compute --factor alpha101.alpha001 --save
./target/release/prismalpha backtest --factor alpha101.alpha001 --from-store
```

`backtest` 默认直接写入配置文件所在目录下的 `../.data/prismalpha/backtest.duckdb`，可通过 `--backtest-db` 指定其他库。首次运行自动建表。相同方案下，每个因子的最新成功结果会覆盖原有区间，即使新日期区间更短。试跑短区间时可指定临时库。更改中性化方式、基准、股票池、费率、建仓延迟或复权来源会生成不同方案。

默认不写 CSV。指定 `--output-dir`、配置 `output_dir` 或开启逐年报告、逐笔调仓明细时会额外导出文件。`--save` 控制原始因子入库。详见[因子指标](docs/factor_metrics.md)和[组合回测](docs/portfolio.md)。

## 从旧版升级

首次更新旧因子库时，按 `factor_meta` 中的起止日期重算该因子的完整历史区间，或将 `[duckdb_factor]` 的 `path` 指向新文件。
