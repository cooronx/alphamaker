# AlphaMaker

三个项目在同一个 Git 仓库中维护。各项目保留自己的依赖、配置和运行目录。

| 目录 | 用途 | 入口 |
| --- | --- | --- |
| [qdata](qdata/README.md) | 采集行情并写入 DuckDB | `python -m qdata --help` |
| [prismalpha](prismalpha/) | 计算因子、导出训练快照和回测 | `./target/release/prismalpha --help` |
| [portfoliomaker](portfoliomaker/README.md) | 训练模型并输出股票排序分数 | `portfolio-maker --help` |

在各 Python 项目目录中按对应 README 创建并激活独立的虚拟环境。
从仓库根目录执行 `cargo build --release --manifest-path prismalpha/Cargo.toml` 构建 PrismAlpha。
训练和回测所需的相对路径见 [训练配置](portfoliomaker/config.example.toml)。

跨项目改动可以一起提交。迁移前的提交保留原路径，可用 `git log --graph --oneline` 查看合并历史。
