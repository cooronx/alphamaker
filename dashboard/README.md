# AlphaMaker Dashboard

在 `dashboard/` 下运行。需要 Python 3.11+ 和 Node.js 22.12+。

```sh
python3 -m venv .venv
.venv/bin/python -m pip install -r requirements.txt
npm --prefix frontend ci
npm --prefix frontend run build
.venv/bin/python -m uvicorn backend.main:app --host 0.0.0.0 --port 8000
```

本机打开 [因子看板](http://127.0.0.1:8000)。局域网内其他电脑访问 `http://服务器局域网IP:8000`。面板没有登录验证，仅在可信网络使用。

构建后只需运行最后一条命令。开发时可另开终端执行 `npm --prefix frontend run dev`，通过 Vite 显示的地址预览，API 请求代理到本机 8000 端口。

## 查看回测

面板只读访问仓库根目录的 `.data/prismalpha/backtest.duckdb`。在顶部选择回测方案，因子详情显示当前因子的日期范围和更新时间。新回测完成后点击右上角刷新。

- 排行默认按有符号 ICIR 降序排列。Rank IC 均值、ICIR、IC 正向率和有效交易日来自`factor_summary`。
- 分组按因子值从低到高排列。净值、换手率来自 `factor_daily`，回撤按净值与历史最高净值的比值计算。点击图例可隐藏曲线，拖动下方滑块可缩放时间范围。缩放只影响该图，汇总指标仍覆盖整个回测期。
- 对比基准默认选中回测主基准。可勾选沪深300、中证500、中证1000、中证全指中的一条或多条，在累计净值图叠加虚线，并逐项查看 Q1、Q10 的超额年化收益。可选项来自 `benchmark_daily` 中完整覆盖回测交易日的序列，旧库仅显示原主基准。
- Q1 和 Q10 的全期组合指标取自 `portfolio_summary`。超额年化收益按组合与基准的期末净值比年化，基准年化收益按基准期末净值年化，均使用 252 个交易日。最大回撤显示损失幅度。
- 单边换手率为买卖成交额之和除以调仓前总资产再除以 2。日均值按回测收益交易日数计算，调仓日均值只按计划调仓次数计算，含首次建仓与零成交调仓。换手率图只显示调仓日，默认显示 Q1、Q10 及各自最近 20 次调仓的均值。
- 每日 Rank IC 来自 `factor_daily`。20 日均值要求窗口内每天都有有效值，累计 IC 为有效值的累加。分层平均收益来自 `portfolio_summary`，按持有期统计，未扣交易费用。

运行 `.venv/bin/python -m unittest backend.test_main` 检查方案隔离和曲线读取。前端构建会执行 TypeScript 类型检查。
