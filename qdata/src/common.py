"""内部记录使用数据库列名及 Python date / Decimal，不泄漏 SDK 数据帧。"""

import csv
import re
from importlib.resources import files
from collections.abc import Iterator
from datetime import date, datetime, timedelta
from decimal import Decimal
from pathlib import Path
from zoneinfo import ZoneInfo
from typing import Any


# 可编辑安装从仓库根目录读取配置和数据，普通安装使用运行目录。
_src = Path(__file__).resolve().parent
ROOT = _src.parent if _src.name == "src" and (_src.parent / "pyproject.toml").is_file() else Path.cwd()
DATA_DIR = ROOT / ".data"


def day(value) -> date | None:
    if value is None or str(value).strip() in ("", "None", "NaT", "nan"):
        return None
    if isinstance(value, datetime):
        return value.date()
    if isinstance(value, date):
        return value
    text = str(value).strip()
    if re.fullmatch(r"\d{8}", text):
        return datetime.strptime(text, "%Y%m%d").date()
    return date.fromisoformat(text[:10])


def number(value) -> Decimal | None:
    if value is None or str(value).strip() in ("", "None", "nan", "NaN", "--"):
        return None
    result = Decimal(str(value))
    if not result.is_finite():
        raise ValueError(f"非有限数值：{value}")
    return result


def integer(value) -> int | None:
    result = number(value)
    if result is None:
        return None
    if result != result.to_integral_value():
        raise ValueError(f"成交量不是整数：{value}")
    return int(result)


def security(symbol: str, kind: str = "stock", source: str | None = None) -> dict[str, Any]:
    if kind not in ("stock", "index"):
        raise ValueError(f"未知证券类型：{kind}")
    aliases = {"SH": "XSHG", "SZ": "XSHE", "XSHG": "XSHG", "XSHE": "XSHE"}
    parts = str(symbol).upper().split(".")
    if len(parts) == 2 and parts[0] in ("SH", "SZ"):
        parts.reverse()
    if len(parts) != 2 or not re.fullmatch(r"\d{6}", parts[0]) or parts[1] not in aliases:
        raise ValueError(f"需要沪深完整证券代码，例如 000001.XSHE：{symbol}")
    code, suffix = parts
    market = aliases[suffix]
    if kind == "stock" and not (code.startswith("6") if market == "XSHG" else code.startswith(("0", "3"))):
        raise ValueError(f"首期股票仅支持沪深A股：{symbol}")
    canonical = f"{code}.{market}"
    result: dict[str, Any] = dict(security_id=f"{kind}:{canonical}", symbol=canonical, code=code,
                                 market=market, instrument_type=kind)
    if source:
        result.update(source=source, source_codes={source: {"symbol": str(symbol), "company_code": None}})
    return result


# 换码不等于退市。代码有效期与公司上市期分别记录，统一取交集。
HISTORICAL = {}
VALID_FROM = {}
VALID_TO = {}
with files("qdata").joinpath("code_changes.csv").open(encoding="utf-8") as changes:
    for change in csv.DictReader(changes):
        old = security(change["old_symbol"], source="manual")
        new = security(change["new_symbol"])
        old.update(listed_date=day(change["listed_date"]), board=change["board"])
        HISTORICAL[old["symbol"]] = (new["symbol"], old)
        VALID_FROM[new["security_id"]] = VALID_TO[old["security_id"]] = date.fromisoformat(change["effective_date"])


def lifetime(item):
    sid = item["security_id"]
    return (max(item.get("listed_date") or date.min, VALID_FROM.get(sid, date.min)),
            min(item.get("delisted_date") or date.max, VALID_TO.get(sid, date.max)))


def active(item, start, end):
    left, right = lifetime(item)
    return left <= end and start < right and left < right


def days(start: date, end: date) -> Iterator[date]:
    while start <= end:
        yield start
        start += timedelta(days=1)


def windows(start: date, end: date) -> Iterator[tuple[date, date]]:
    """按月请求，避开供应商的 12 自然月跨度限制。"""
    while start <= end:
        following = date(start.year + (start.month == 12), start.month % 12 + 1, 1)
        stop = min(end, following - timedelta(days=1))
        yield start, stop
        start = following


def millis(value: date) -> int:
    return int(datetime.combine(value, datetime.min.time(), ZoneInfo("Asia/Shanghai")).timestamp() * 1000)


def intervals(rows, fields):
    """合并相邻同值区间；调用者必须先按生效日排序、裁剪。"""
    result = []
    for row in rows:
        if (result and result[-1]["valid_to"] == row["effective_date"]
                and all(result[-1].get(k) == row.get(k) for k in fields)):
            result[-1]["valid_to"] = row["valid_to"]
        else:
            result.append(dict(row))
    return result
