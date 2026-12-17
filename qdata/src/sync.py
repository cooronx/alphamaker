"""按数据集同步，股票日线只补真实缺口，不估算价格。"""

from collections import defaultdict
from contextlib import closing
from datetime import date
from itertools import groupby

from .akshare_source import AKShare
from .common import security
from .ftshare_source import FTShare, FTShareRateLimit
from .hithink_source import HiThink
from .store import TABLES, write_batch


def batches(symbols):
    for i in range(0, len(symbols), 10):
        yield symbols[i:i + 10]


def active(item, start, end):
    return ((not item.get("listed_date") or item["listed_date"] <= end)
            and (not item.get("delisted_date") or item["delisted_date"] > start))


def stock_days(ft, stocks, trading, primary, failures, report=print):
    """只补同花顺缺失的证券日。首次缺口取到年末，跨年释放缓存。"""
    for year, group in groupby(trading, key=lambda d: d.year):
        dates = list(group)
        cache = {}
        missing = {}
        filled = 0
        for d in dates:
            rows = next(primary, None)
            if rows is None:
                raise ValueError(f"{d} 同花顺行情流提前结束")
            seen = {r["security_id"] for r in rows}
            for item in stocks:
                sid = item["security_id"]
                if sid in seen or not active(item, d, d):
                    continue
                if sid not in cache:
                    cache[sid] = {}
                    try:
                        bars, _ = ft.fetch("bars", [item["symbol"]], "stock", d, dates[-1],
                                           metadata=[item], allow_empty=True)
                        for bar in bars:
                            day = bar["trade_date"]
                            if bar["security_id"] != sid or day in cache[sid]:
                                raise ValueError("FTShare 补采证券错误或日期重复")
                            cache[sid][day] = bar
                    except FTShareRateLimit:
                        raise
                    except Exception as exc:
                        cache[sid].clear()
                        failures.append(f"{item['symbol']} {d} 至 {dates[-1]} 补采失败：{exc}")
                        report(failures[-1])
                if d in cache[sid]:
                    rows.append(cache[sid][d])
                    filled += 1
                else:
                    missing.setdefault(sid, d)
            if d == dates[-1] and cache:
                report(f"{year} 年 FTShare 补回 {filled} 条日线，仍有 {len(missing)} 只股票存在缺口")
                for sid, first in missing.items():
                    report(f"{sid} 首个缺失交易日 {first}")
            yield rows


def index_bars(db, ft, indices, trading, *, failures, report=None):
    """逐指数、逐年提交。某一年为空时仍保留其他年份的真实日线。"""
    years = [set(group) for _, group in groupby(trading, key=lambda d: d.year)]
    total = 0
    for item in indices:
        symbol = item["symbol"]
        metadata = [item]
        for dates in years:
            start, end = min(dates), max(dates)
            try:
                rows, _ = ft.fetch("bars", [symbol], "index", start, end, metadata=[item], trading_days=dates)
                if not rows:
                    raise ValueError("指数日线为空")
                rows = [r for r in rows if r["trade_date"] in dates]
                if not rows:
                    raise ValueError("未返回交易日行情")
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


def sync(db, dataset, symbols, kind, start, end, *, all_symbols=False):
    if dataset not in TABLES:
        raise ValueError(f"未知数据集：{dataset}")
    symbols = list(dict.fromkeys(security(s, kind)["symbol"] for s in symbols))
    if start > end or end >= date.max:
        raise ValueError("日期区间无效")
    if end > date.today():
        raise ValueError("同步结束日不能晚于今天")
    if dataset not in ("security", "calendar") and not symbols:
        raise ValueError("请指定 --symbols 或先同步 security 再使用 --all")
    if dataset == "bars":
        with closing(FTShare()) as ft:
            trading = sorted({r["calendar_date"] for r in ft.calendar(start, end) if r["is_open"]})
            if not trading:
                return dict(fetched=0, written=0)
            if kind == "index":
                failures = []
                total = index_bars(db, ft, ft.securities(symbols, kind), trading, failures=failures)
                if failures:
                    raise RuntimeError(f"指数已写入 {total} 条，未完成：" + "；".join(failures))
                return dict(fetched=total, written=total)
            failures = []
            if all_symbols:
                stocks = [dict(symbol=s, security_id=sid, listed_date=left, delisted_date=right)
                          for s, sid, left, right in db.execute("""
                              SELECT symbol, security_id, listed_date, delisted_date FROM security
                              WHERE instrument_type='stock' AND symbol IN (SELECT unnest(?))
                              AND (listed_date IS NULL OR listed_date <= ?)
                              AND (delisted_date IS NULL OR delisted_date > ?)""", [symbols, end, start]).fetchall()]
                if not stocks:
                    return dict(fetched=0, written=0)
                symbols = [item["symbol"] for item in stocks]
                total = fetched = 0
                with closing(HiThink().stock_days(symbols, trading)) as primary:
                    days = stock_days(ft, stocks, trading, primary, failures)
                    for d, rows in zip(trading, days, strict=True):
                        if not rows:
                            raise ValueError(f"{d} 股票日线为空")
                        counts = save(db, "bars", rows, [], symbols, kind, d, d)
                        fetched += counts["fetched"]
                        total += counts["written"]
                if failures:
                    raise RuntimeError(f"补采未完成，已保留有效行情：{failures[0]}")
                return dict(fetched=fetched, written=total)
            metadata = ft.securities(symbols, kind)
            by_day = defaultdict(list)
            # 已退市代码会使同花顺整批请求失败，直接用 FTShare 补采。
            current = [r["symbol"] for r in metadata if not r.get("delisted_date")]
            hithink = HiThink() if current else None
            for batch in batches(current):
                for row in hithink.batch(batch, kind, start, end):
                    by_day[row["trade_date"]].append(row)
            primary = (by_day[d] for d in trading)
            rows = [row for day in stock_days(ft, metadata, trading, primary, failures) for row in day]
            if failures:
                raise RuntimeError(failures[0])
            seen = {r["security_id"] for r in rows}
            missing = [s for s in symbols if f"stock:{s}" not in seen]
            if missing:
                raise ValueError(f"股票日线为空：{','.join(missing)}")
            return save(db, dataset, rows, metadata, symbols, kind, start, end)
    with closing(AKShare() if dataset == "industry" else FTShare()) as client:
        # ponytail: 串行、单批事务；全市场长区间内存不足时改为按证券提交并报告各批结果。
        rows, metadata = client.fetch(dataset, symbols, kind, start, end)
    return save(db, dataset, rows, metadata, symbols, kind, start, end)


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
        if "effective_date" in row and not (start <= row["effective_date"] <= end):
            raise ValueError("历史状态生效日期超出同步区间")
        key = tuple(row[k] for k in keys)
        if key in unique and unique[key] != row:
            raise ValueError(f"同一主键返回冲突数据：{key}")
        unique[key] = row
    if not rows:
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
