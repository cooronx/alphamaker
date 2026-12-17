"""证券代码有效期、交易制度与风险区间。所有判断只依赖传入的历史资料。"""

from bisect import bisect_right
from datetime import date, timedelta

from .common import intervals


def lifetime(item):
    return (max(item.get("listed_date") or date.min, item.get("valid_from") or date.min),
            min(item.get("delisted_date") or date.max, item.get("valid_to") or date.max))


def active(item, start, end):
    left, right = lifetime(item)
    return left <= end and start < right and left < right


# 各板块首批注册制新股的上市日。
IPO_START = {"star": date(2019, 7, 22), "chinext": date(2020, 8, 24), "main": date(2023, 4, 10)}


def is_delisting(name):
    return name.startswith("退市") or name.endswith("退")


def first_sessions(start, d, count, is_open):
    """从观察日倒查，最多回看 count + 1 个交易日。"""
    if not is_open(d, start):
        return False
    while d > start:
        d -= timedelta(days=1)
        if is_open(d, start):
            count -= 1
            if not count:
                return False
    return True


def ipo_no_limit(item, d, is_open):
    listed = item.get("listed_date")
    first = IPO_START.get(item.get("board"))
    if not d or not listed or not first or not first <= listed <= d:
        return False
    return first_sessions(listed, d, 5, is_open) and is_open(listed, listed)


def delisting_first_day(ranges, d, is_open):
    start = None
    for left, right, name in reversed(ranges):
        if left > d:
            continue
        if not is_delisting(name) or (right <= d and right != start):
            break
        start = left
    return start is not None and first_sessions(start, d, 1, is_open)


IPO_LIMIT = "derived:ftshare:ipo_first_five"
DELISTING_LIMIT = "derived:ftshare:delisting_first_day"


def unlimited_source(item, d, names, is_open):
    if delisting_first_day(names, d, is_open):
        return DELISTING_LIMIT
    if ipo_no_limit(item, d, is_open):
        return IPO_LIMIT
    return None


def status_rows(item, start, end, trading, risk_by_day, name_ranges, source):
    first, until = lifetime(item)
    boundaries = sorted({start, end + timedelta(days=1)} | {d for d in trading if d >= start}
                        | {d for a, b, _ in name_ranges for d in (a, b) if start <= d <= end}
                        | {d for d in (first, until) if d and start <= d <= end})
    raw = []
    for left, right in zip(boundaries, boundaries[1:]):
        if not first <= left < until:
            continue
        name = next((n for a, b, n in name_ranges if a <= left < b), None)
        prior = bisect_right(trading, left) - 1
        state = None
        if prior >= 0 and trading[prior] >= first and item.get("listed_date"):
            state = risk_by_day[trading[prior]].get(item["code"], "normal")
        if state is not None or name:
            raw.append(dict(security_id=item["security_id"], effective_date=left, valid_to=right,
                            risk_status=state, name=name, source=source,
                            is_delisting=is_delisting(name) if name else False))
    return intervals(raw, ("risk_status", "name", "is_delisting"))
