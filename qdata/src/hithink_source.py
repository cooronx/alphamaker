"""同花顺未复权日线。"""

import os
from datetime import datetime, timedelta
from decimal import Decimal
from zoneinfo import ZoneInfo

import requests
from dotenv import load_dotenv

from .common import ROOT, integer, millis, number


def thscode(symbol):
    return symbol.replace(".XSHG", ".SH").replace(".XSHE", ".SZ")


def bar(sid, trade_date, opening, high, low, close, volume, amount):
    return dict(security_id=sid, trade_date=trade_date, open=number(opening), high=number(high),
                low=number(low), close=number(close), volume=integer(volume), amount=number(amount),
                source="hithink")


class HiThink:
    def __init__(self):
        load_dotenv(ROOT / ".env", override=False)
        self.key = os.getenv("HITHINK_FINANCE_API_KEY", "").strip()
        if not self.key:
            raise ValueError("请在 仓库根目录的 .env 或环境变量中设置 HITHINK_FINANCE_API_KEY")

    def get(self, path, **params):
        with requests.get("https://fuyao.aicubes.cn/api/" + path, params=params,
                          headers={"X-api-key": self.key}, timeout=(10, 60), allow_redirects=False) as response:
            response.raise_for_status()
            payload = response.json(parse_float=Decimal)
        if payload.get("code") != 0 or not isinstance(payload.get("data"), dict):
            raise ValueError(f"同花顺 {path} 请求失败，业务码 {payload.get('code')}")
        return payload["data"]

    def batch(self, symbols, kind, start, end):
        domain = "a-share-index" if kind == "index" else "a-share"
        ids = {thscode(s): f"{kind}:{s}" for s in symbols}
        params = {"adjust": "none"} if kind == "stock" else {}
        data = self.get(f"{domain}/prices/historical-batch", thscodes=",".join(ids), interval="1d",
                        start=millis(start), end=millis(end + timedelta(days=1)) - 1, **params)
        if data.get("interval") != "1d" or (kind == "stock" and data.get("adjust") != "none"):
            raise ValueError("同花顺日线周期或复权方式不符")
        rows = []
        for group in data["item"] or []:
            code = group["thscode"]
            if code not in ids:
                raise ValueError(f"同花顺返回未请求或重复的证券 {code}")
            sid = ids.pop(code)
            for r in group["item"] or []:
                d = datetime.fromtimestamp(r["date_ms"] / 1000, ZoneInfo("Asia/Shanghai")).date()
                if not start <= d <= end:
                    raise ValueError("同花顺日线日期超出请求区间")
                rows.append(bar(sid, d, r["open_price"], r["high_price"], r["low_price"],
                                r["close_price"], r["volume"], r["turnover"]))
        return rows
