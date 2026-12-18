# AlphaMaker

四个模块在同一个 Git 仓库中维护。各项目保留自己的依赖、配置和运行目录。

| 目录 | 用途 | 入口 |
| --- | --- | --- |
| [qdata](qdata/README.md) | 采集行情并写入 DuckDB | `python -m qdata --help` |
| [prismalpha](prismalpha/) | 计算因子、导出训练快照和回测 | `./target/release/prismalpha --help` |
| [portfoliomaker](portfoliomaker/README.md) | 训练模型并输出股票排序分数 | `portfolio-maker --help` |
| [dashboard](dashboard/README.md) | 浏览回测方案、因子排行和交互图表 | `python -m uvicorn backend.main:app --host 0.0.0.0 --port 8000` |

## 本地数据

数据统一存放在仓库根目录的 `.data/`，Dashboard 只读访问回测库，Git 忽略整个目录。

| 目录 | 内容 |
| --- | --- |
| `.data/qdata/` | 行情库 `qdata.duckdb` 和下载缓存 |
| `.data/prismalpha/` | 因子库 `factordb.duckdb` 和回测库 `backtest.duckdb` |
| `.data/portfoliomaker/` | 训练快照、数据集、模型和组合回测结果，旧实验保留在 `history/` |

配置文件仍放在各模块目录。PrismAlpha 的数据库路径和默认回测目录、PortfolioMaker 的数据路径都相对于各自的配置文件解析。
