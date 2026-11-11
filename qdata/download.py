"""一条命令同步全部表；按交易日／证券提交，控制内存并报告未完成项。"""

from contextlib import ExitStack
from datetime import date
from pathlib import Path

from .akshare_source import AKShare
from .common import windows
from .ftshare_source import FTShare, FTShareRateLimit
from .sync import save


def active(item, start, end):
    return ((not item.get("listed_date") or item["listed_date"] <= end)
            and (not item.get("delisted_date") or item["delisted_date"] > start))


def download_all(db, start, end, cache=None, report=print):
    if not isinstance(start, date) or not isinstance(end, date) or start > end or end > date.today() or end == date.max:
        raise ValueError("需要有效的历史日期范围，且结束日不能在未来")
    totals = {dataset: 0 for dataset in ("security", "calendar", "bars", "limits", "suspensions", "market_cap", "factors", "status", "industry")}
    failures = []

    def run(label, dataset, action):
        try:
            counts = action()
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

    with ExitStack() as stack:
        ft = FTShare()
        stack.callback(ft.close)
        ak = AKShare()
        stack.callback(ak.close)

        report("[1/7] 自动读取沪深股票和指数列表（包括来源可返回的退市证券）")
        stocks = [r for r in ft.securities([], "stock") if active(r, start, end)]
        indices = [r for r in ft.securities([], "index") if active(r, start, end)]
        if not stocks:
            raise ValueError("请求区间内证券列表为空，不能继续全表同步")
        for kind, rows in (("stock", stocks), ("index", indices)):
            counts = save(db, "security", rows, [], [], kind, start, end)
            totals["security"] += counts["fetched"]
        symbols = [r["symbol"] for r in stocks]
        by_id = {r["security_id"]: r for r in stocks}

        report("[2/7] 自动同步交易日历")
        calendar, _ = ft.fetch("calendar", [], "stock", start, end)
        counts = save(db, "calendar", calendar, [], [], "stock", start, end)
        totals["calendar"] += counts["fetched"]
        trading = sorted({r["calendar_date"] for r in calendar if r["is_open"]})

        report("[3/7] 按交易日同步 FTShare 全市场日线、涨跌停价、停牌和历史总市值")
        for i, d in enumerate(trading, 1):
            daily_stocks = []
            def bars():
                rows = ft.daily("bars", stocks, d)
                if not rows:
                    raise ValueError("交易日全市场行情为空，不能确认历史覆盖")
                counts = save(db, "bars", rows, [], symbols, "stock", d, d)
                # 停牌状态只关联已提交的真实日线，不为缺行情的证券制造价格。
                daily_stocks.extend(by_id[r["security_id"]] for r in rows)
                return counts

            bars_ok = run(f"交易日 {i}/{len(trading)} {d} / 日线", "bars", bars)
            for dataset in ("limits", "suspensions", "market_cap"):
                if dataset in ("limits", "suspensions") and not bars_ok:
                    report(f"跳过 交易日 {i}/{len(trading)} {d} / {dataset}：当日日线同步失败，补采日线后重试")
                    continue
                def daily(dataset=dataset):
                    rows = ft.daily(dataset, daily_stocks if dataset == "suspensions" else stocks, d)
                    return save(db, dataset, rows, [], symbols, "stock", d, d)
                run(f"交易日 {i}/{len(trading)} {d} / {dataset}", dataset, daily)

        report(f"[4/7] 同步 {len(indices)} 个沪深指数的日线")
        for i, item in enumerate(indices, 1):
            def index_bars():
                rows, _ = ft.fetch("bars", [item["symbol"]], "index", start, end, metadata=[item])
                if not rows:
                    raise ValueError("指数日线为空，不能确认历史覆盖")
                return save(db, "bars", rows, [], [item["symbol"]], "index", start, end)
            run(f"指数 {i}/{len(indices)} {item['symbol']}", "bars", index_bars)

        report("[5/7] 按交易日批量同步 FTShare 累计因子，保存首个观测值与变化日")
        previous_factors = {}
        for i, d in enumerate(trading, 1):
            def factors():
                rows = ft.daily("factors", stocks, d)
                changed = [r for r in rows if previous_factors.get(r["security_id"]) != r["cumulative_factor"]]
                counts = save(db, "factors", changed, [], symbols, "stock", d, d)
                # 提交成功后才推进观测值，失败批次不能让后续变化被误判成已保存。
                previous_factors.update((r["security_id"], r["cumulative_factor"]) for r in rows)
                return counts
            run(f"累计因子 {i}/{len(trading)} {d}", "factors", factors)

        report("[6/7] 按月同步历史 ST／*ST 与简称，自动合并有效区间")
        for left, right in windows(start, end):
            def status():
                subset = [r for r in stocks if active(r, left, right)]
                rows = ft.status(subset, left, right, trading=[d for d in trading if left <= d <= right])
                return save(db, "status", rows, [], symbols, "stock", left, right)
            run(f"历史状态 {left} 至 {right}", "status", status)

        report("[7/7] 自动下载申万行业历史、分类字典并转换入库")
        def industry():
            rows, _ = ak.fetch("industry", symbols, "stock", start, end,
                               cache=cache or Path(".data/qdata-cache"))
            if not rows:
                raise ValueError("行业历史为空，不能确认历史覆盖")
            return save(db, "industry", rows, [], symbols, "stock", start, end)
        run("申万行业历史 / AKShare", "industry", industry)

    report("汇总：" + "，".join(f"{k}={v}" for k, v in totals.items()))
    if failures:
        report(f"未完成 {len(failures)} 项；已成功批次保留，重新执行相同命令可幂等补采。")
        raise RuntimeError(f"全表同步未全部完成，共 {len(failures)} 项失败；首项：{failures[0]}")
    report("全部 7 张表同步完成。")
    return totals
