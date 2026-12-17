# AlphaMaker

三个项目在同一个 Git 仓库中维护。各项目保留自己的依赖、配置和运行目录。

| 目录 | 用途 | 入口 |
| --- | --- | --- |
| [qdata](qdata/README.md) | 采集行情并写入 DuckDB | `python -m qdata --help` |
| [prismalpha](prismalpha/) | 计算因子、导出训练快照和回测 | `./target/release/prismalpha --help` |
| [portfoliomaker](portfoliomaker/README.md) | 训练模型并输出股票排序分数 | `portfolio-maker --help` |
