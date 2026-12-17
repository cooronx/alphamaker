"""按数据集同步，股票日线只补真实缺口，不估算价格。"""

from collections import defaultdict
from contextlib import closing
from datetime import date, timedelta
from itertools import groupby

from .akshare_source import AKShare
from .common import security
from .rules import HISTORICAL, active
from .ftshare_source import FTShare, FTShareRateLimit
from .hithink_source import HiThink
from .store import TABLES, write_batch


def validate_range(start, end):
    if not isinstance(start, date) or not isinstance(end, date) or not start <= end <= date.today():
        raise ValueError("需要有效的历史日期范围，且结束日不能在未来")


def batches(symbols):
    for i in range(0, len(symbols), 10):
        yield symbols[i:i + 10]


def stock_day(stocks, d, rows, end, cache, failures, report=print):
    """FTShare 优先，同花顺仅在首次缺日时按证券补采至年末。"""
    eligible = {r["security_id"] for r in stocks if active(r, d, d)}
    if any(r["trade_date"] != d or r["security_id"] not in eligible for r in rows):
        raise ValueError(f"{d} 股票日线含错误日期或非有效证券")
    seen = {r["security_id"] for r in rows}
    for item in stocks:
        sid = item["security_id"]
        if sid in seen or sid not in eligible:
            continue
        # 同花顺历史批量接口不接受已退市证券（业务码 3001）。
        if item["symbol"] in HISTORICAL or item.get("delisted_date"):
            failures.append(f"{sid} {d} FTShare 无日线，同花顺不支持已退市或失效代码")
            report(failures[-1])
            continue
        if sid not in cache or cache[sid][0] != d.year:
            last = min(end, date(d.year, 12, 31))
            bars = {}
            cache[sid] = d.year, bars
            try:
                for row in HiThink().batch([item["symbol"]], "stock", d, last):
                    day = row["trade_date"]
                    if row["security_id"] != sid or day in bars:
                        raise ValueError("同花顺补采证券错误或日期重复")
                    bars[day] = row
            except Exception as exc:
                bars.clear()
                failures.append(f"{item['symbol']} {d} 至 {last} 同花顺补采失败：{exc}")
                report(failures[-1])
        bar = cache[sid][1].get(d)
        if bar:
            rows.append(bar)
        else:
            failures.append(f"{sid} {d} 两个来源均无日线")
            report(failures[-1])
    return rows


def index_bars(db, ft, indices, trading, *, failures, report=None):
    """逐指数、逐年提交。某一年为空时仍保留其他年份的真实日线。"""
    years = [set(group) for _, group in groupby(trading, key=lambda d: d.year)]
    total = 0
    for item in indices:
        symbol = item["symbol"]
        metadata = [item]
        for year in years:
            dates = {d for d in year if active(item, d, d)}
            if not dates:
                continue
            start, end = min(dates), max(dates)
            try:
                rows, _ = ft.fetch("bars", [symbol], "index", start, end, metadata=[item], trading_days=dates)
                if not rows:
                    raise ValueError("指数日线为空")
                if any(r["trade_date"] not in dates for r in rows):
                    raise ValueError("指数日线含未请求的交易日")
                counts = save(db, "bars", rows, metadata, [symbol], "index", start, end)
                metadata = []
                total += counts["written"]
                missing = dates.difference(r["trade_date"] for r in rows)
                if missing:
                    raise ValueError(f"已保留 {counts['written']} 条，缺少 {len(missing)} 个交易日，首日 {min(missing)}")
                if report:
                    report(f"FTShare 指数 {symbol} {start} 至 {end}：写入 {counts['written']} 条")
            except FTShareRateLimit:
                raise
            except Exception as exc:
                failures.append(f"{symbol} {start} 至 {end}：{exc}")
                if report:
                    report(f"失败 {failures[-1]}")
    return total


SNAPSHOTS = ("limits", "suspensions", "market_cap", "factors")


def market_bars(db, ft, stocks, d, end, cache, failures, report=print):
    rows = stock_day(stocks, d, ft.daily("bars", stocks, d), end, cache, failures, report)
    if not rows:
        raise ValueError(f"{d} 股票日线为空，不能确认历史覆盖")
    counts = save(db, "bars", rows, [], [r["symbol"] for r in stocks], "stock", d, d)
    seen = {r["security_id"] for r in rows}
    return counts, [r for r in stocks if r["security_id"] in seen]


def snapshot(db, ft, dataset, stocks, d):
    rows = ft.daily(dataset, stocks, d)
    return save(db, dataset, rows, [], [r["symbol"] for r in stocks], "stock", d, d)


def market_sync(db, ft, dataset, symbols, trading, end):
    """单项 --all 与全表同步复用逐日采集和提交。"""
    cursor = db.execute("""
        SELECT symbol, security_id, code, board, listed_date, delisted_date FROM security
        WHERE instrument_type='stock' AND symbol IN (SELECT unnest(?))
    """, [symbols])
    columns = [c[0] for c in cursor.description]
    stocks = [dict(zip(columns, row)) for row in cursor.fetchall()]
    totals = dict(fetched=0, written=0)
    failures, cache = [], {}
    for d in trading:
        eligible = [r for r in stocks if active(r, d, d)]
        if not eligible:
            continue
        if dataset == "bars":
            counts, _ = market_bars(db, ft, eligible, d, end, cache, failures)
        else:
            counts = snapshot(db, ft, dataset, eligible, d)
        for key in totals:
            totals[key] += counts[key]
    if failures:
        raise RuntimeError(f"补采未完成，共 {len(failures)} 项，已保留有效行情：{failures[0]}")
    return totals


def sync(db, dataset, symbols, kind, start, end, *, all_symbols=False):
    validate_range(start, end)
    if dataset not in TABLES:
        raise ValueError(f"未知数据集：{dataset}")
    symbols = list(dict.fromkeys(security(s, kind)["symbol"] for s in symbols))
    if dataset not in ("security", "calendar") and not symbols:
        raise ValueError("请指定 --symbols 或先同步 security 再使用 --all")
    with closing(AKShare() if dataset == "industry" else FTShare()) as client:
        if dataset != "bars" and not (kind == "stock" and all_symbols and dataset in SNAPSHOTS):
            rows, metadata = client.fetch(dataset, symbols, kind, start, end)
            return save(db, dataset, rows, metadata, symbols, kind, start, end)

        trading = sorted({r["calendar_date"] for r in client.calendar(start, end) if r["is_open"]})
        if not trading:
            return dict(fetched=0, written=0)
        if kind == "stock" and all_symbols:
            return market_sync(db, client, dataset, symbols, trading, end)

        metadata = client.securities(symbols, kind)
        failures = []
        if kind == "index":
            total = index_bars(db, client, metadata, trading, failures=failures)
            if failures:
                raise RuntimeError(f"指数已写入 {total} 条，未完成：" + "；".join(failures))
            return dict(fetched=total, written=total)

        by_day = defaultdict(list)
        primary, _ = client.fetch("bars", symbols, kind, start, end, metadata=metadata, allow_empty=True)
        for row in primary:
            by_day[row["trade_date"]].append(row)
        if by_day.keys() - set(trading):
            raise ValueError("股票日线含未请求的交易日")
        cache = {}
        rows = [row for d in trading for row in stock_day(metadata, d, by_day[d], end, cache, failures)]
        counts = save(db, dataset, rows, metadata, symbols, kind, start, end)
        if failures:
            raise RuntimeError(f"补采未完成，共 {len(failures)} 项，已保留有效行情：{failures[0]}")
        return counts


def save(db, dataset, rows, metadata, symbols, kind, start, end):
    """单项及全部同步共用校验和幂等写入入口。"""
    table, keys = TABLES[dataset]
    unique = {}
    wanted = {security(s, kind)["security_id"] for s in symbols}
    for row in rows:
        if wanted and "security_id" in row and row["security_id"] not in wanted:
            raise ValueError("数据源返回未请求的证券")
        dt = row.get("trade_date", row.get("calendar_date", row.get("ex_date")))
        if dt is not None and not start <= dt <= end:
            raise ValueError(f"{table} 返回范围外日期：{dt}")
        if "effective_date" in row and not (
                start <= row["effective_date"] <= end and row.get("valid_to")
                and row["effective_date"] < row["valid_to"] <= end + timedelta(days=1)):
            raise ValueError("历史状态生效日期超出同步区间")
        key = tuple(row[k] for k in keys)
        if key in unique and unique[key] != row:
            raise ValueError(f"同一主键返回冲突数据：{key}")
        unique[key] = row
    if not rows:
        if dataset in ("industry", "calendar", "security"):
            raise ValueError(f"{dataset} 为空，无法确认覆盖范围")
        return dict(fetched=0, written=0)
    counts = write_batch(db, dataset, list(unique.values()), metadata)
    return dict(fetched=len(unique), **counts)


def check_indices(db, symbols, start, end):
    """对照库内 FTShare 与同花顺日线，只读，按原始精度统计差异。"""
    if not start or not end or not start <= end <= date.today():
        raise ValueError("请提供有效的历史日期范围")
    symbols = list(dict.fromkeys(security(s, "index")["symbol"] for s in symbols))
    fields = ("open", "high", "low", "close", "volume", "amount")
    labels = ("开盘", "最高", "最低", "收盘", "成交量", "成交额")
    hithink = HiThink()
    for batch in batches(symbols):
        remote = {}
        for row in hithink.batch(batch, "index", start, end):
            key = row["security_id"], row["trade_date"]
            if key in remote:
                raise ValueError(f"同花顺指数日线重复：{key}")
            remote[key] = tuple(row[f] for f in fields)
        for symbol in batch:
            sid = "index:" + symbol
            local = {d: values for d, *values in db.execute("""
                SELECT trade_date, open, high, low, close, volume, amount FROM daily_bar
                WHERE security_id=? AND source='ftshare' AND trade_date BETWEEN ? AND ?
            """, [sid, start, end]).fetchall()}
            other = {d: values for (key, d), values in remote.items() if key == sid}
            common = local.keys() & other.keys()
            print(f"{symbol}：共同 {len(common)} 日，仅本地 FTShare {len(local)-len(common)} 日，"
                  f"仅同花顺 {len(other)-len(common)} 日")
            if not common:
                print("  无重叠数据，无法比较")
                continue
            for i, field in enumerate(labels):
                diff = [d for d in common if local[d][i] != other[d][i]]
                if diff:
                    d = min(diff)
                    print(f"  {field} 差异 {len(diff)} 日，首例 {d}：FTShare {local[d][i]}，同花顺 {other[d][i]}")
