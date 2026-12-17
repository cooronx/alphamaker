"""一条命令同步全部表；按交易日／证券提交，控制内存并报告未完成项。"""

from contextlib import closing

from .akshare_source import AKShare
from .common import DATA_DIR, windows
from .rules import active
from .identity import aliases, apply_changes, expand
from .ftshare_source import FTShare, FTShareRateLimit
from .store import TABLES
from .sync import index_bars, market_bars, save, snapshot, validate_range


def download_all(db, start, end, cache=None, report=print):
    validate_range(start, end)
    totals = dict.fromkeys(TABLES, 0)
    failures = []

    def run(label, dataset, action, *args):
        try:
            counts = action(*args)
            totals[dataset] += counts["fetched"]
            report(f"{label}：读取 {counts['fetched']}，写入 {counts['written']}")
            return True
        except FTShareRateLimit:
            # 账号限额影响整轮请求，立即停止，不能遍历千日反复撞限额。
            raise
        except Exception as exc:
            message = f"{label}：{exc}"
            failures.append(message)
            report(f"失败 {message}")
            return False

    with closing(FTShare()) as ft, closing(AKShare()) as ak:
        report("[1/7] 自动读取沪深股票和指数列表（包括来源可返回的退市证券）")
        totals["code_changes"] = apply_changes(db, ft.code_changes())["fetched"]
        stocks = [r for r in ft.securities([], "stock") if active(r, start, end)]
        indices = [r for r in ft.securities([], "index") if active(r, start, end)]
        if not stocks:
            raise ValueError("请求区间内证券列表为空，不能继续全表同步")
        for kind, rows in (("stock", stocks), ("index", indices)):
            if not rows:
                continue
            counts = save(db, "security", rows, [], [], kind, start, end)
            totals["security"] += counts["fetched"]
        current = [r["symbol"] for r in stocks]
        factor_stocks = stocks
        stocks = expand(db, stocks)
        symbols = [r["symbol"] for r in stocks]

        report("[2/7] 自动同步交易日历")
        calendar, _ = ft.fetch("calendar", [], "stock", start, end)
        counts = save(db, "calendar", calendar, [], [], "stock", start, end)
        totals["calendar"] += counts["fetched"]
        trading = sorted({r["calendar_date"] for r in calendar if r["is_open"]})

        report("[3/7] 按日同步 FTShare 日线、涨跌停价、停牌和历史总市值，同花顺补缺")
        bar_cache = {}
        for i, d in enumerate(trading, 1):
            daily_stocks = []

            def bars():
                counts, matched = market_bars(db, ft, stocks, d, end, bar_cache, failures, report)
                daily_stocks.extend(matched)
                return counts

            bars_ok = run(f"交易日 {i}/{len(trading)} {d} / 日线", "bars", bars)
            for dataset in ("limits", "suspensions", "market_cap"):
                if dataset == "limits" and not bars_ok:
                    report(f"跳过 交易日 {i}/{len(trading)} {d} / {dataset}：当日日线同步失败，补采日线后重试")
                    continue
                subset = daily_stocks if dataset == "limits" else stocks
                run(f"交易日 {i}/{len(trading)} {d} / {dataset}", dataset, snapshot, db, ft, dataset, subset, d)

        report(f"[4/7] 同步 {len(indices)} 个沪深指数的日线")
        totals["bars"] += index_bars(db, ft, indices, trading, failures=failures, report=report)

        report("[5/7] 按交易日批量同步 FTShare 累计因子")
        for i, d in enumerate(trading, 1):
            run(f"累计因子 {i}/{len(trading)} {d}", "factors", snapshot, db, ft, "factors", factor_stocks, d)

        report("[6/7] 按月同步历史 ST／*ST 与简称，自动合并有效区间")
        for left, right in windows(start, end):
            def status():
                subset = [r for r in stocks if active(r, left, right)]
                rows = ft.status(subset, left, right, trading=[d for d in trading if left <= d <= right])
                return save(db, "status", rows, [], symbols, "stock", left, right)
            run(f"历史状态 {left} 至 {right}", "status", status)

        report("[7/7] 自动下载申万行业历史、分类字典并转换入库")
        def industry():
            rows, _ = ak.fetch("industry", current, "stock", start, end, aliases=aliases(db),
                               cache=cache or DATA_DIR / "qdata-cache")
            return save(db, "industry", rows, [], current, "stock", start, end)
        run("申万行业历史 / AKShare", "industry", industry)

    report("汇总：" + "，".join(f"{k}={v}" for k, v in totals.items()))
    if failures:
        report(f"未完成 {len(failures)} 项；已成功批次保留，重新执行相同命令可幂等补采。")
        raise RuntimeError(f"全表同步未全部完成，共 {len(failures)} 项失败；首项：{failures[0]}")
    report("全部数据集同步完成。")
    return totals
