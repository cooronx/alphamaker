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

面板只读扫描仓库根目录的 `.data/prismalpha/backtests/`。支持单因子目录和按因子名称分子目录的批量结果。新回测完成后点击右上角刷新。

- 排行默认按有符号 ICIR 降序排列。Rank IC 均值、ICIR、IC 正向率和有效交易日来自各因子的 `summary.csv`。
- 分组按因子值从低到高排列。净值、回撤和换手率取自 `portfolio_daily.csv`，基准取自 `benchmark_daily.csv`。点击图例可隐藏曲线，拖动下方滑块可缩放时间范围。缩放只影响该图，汇总指标仍覆盖整个回测期。
- Q1 和 Q10 的全期组合指标取自 `portfolio_summary.csv`。超额年化收益按组合与基准的期末净值比年化，基准年化收益按基准期末净值年化，均使用 252 个交易日。日均双边换手率为累计双边换手率除以交易日数，包含未调仓日。最大回撤显示损失幅度。
- 每日 Rank IC 来自 `ic.csv`。20 日均值要求窗口内每天都有有效值，累计 IC 为有效值的累加。分层平均收益来自 `quantile_summary.csv`，按持有期统计，未扣交易费用。

运行 `.venv/bin/python -m unittest backend.test_main` 检查单因子和批量结果读取。前端构建会执行 TypeScript 类型检查。
