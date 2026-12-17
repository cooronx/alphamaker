"""同花顺未复权日线。签名下载地址仅在进程内使用。"""

import os
from datetime import datetime, timedelta
from decimal import Decimal
from pathlib import Path
from tempfile import TemporaryDirectory
from urllib.parse import urlsplit
from zoneinfo import ZoneInfo

import duckdb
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

    def download(self, name, path):
        data = self.get(f"dump/market-dumps/{name}/download-url")
        url = data["presigned_url"]
        if urlsplit(url).scheme != "https":
            raise ValueError("同花顺文件地址必须使用 HTTPS")
        try:
            # 独立请求，不能向文件服务器转发 API Key 或在异常中暴露签名。
            with requests.get(url, stream=True, timeout=(10, 120), allow_redirects=False) as response:
                if response.status_code != 200:
                    raise ValueError(f"同花顺文件下载失败，HTTP {response.status_code}")
                with path.open("wb") as output:
                    for block in response.iter_content(1024 * 1024):
                        output.write(block)
        except requests.RequestException:
            raise ValueError("同花顺文件下载中断，请重试") from None

    def stock_days(self, symbols, trading):
        """一次扫描文件，按交易日输出。只在内存中构建一天的 Python 记录。"""
        if not trading:
            return
        ids = {thscode(s): "stock:" + s for s in symbols}
        with TemporaryDirectory() as folder, duckdb.connect(":memory:") as db:
            path = Path(folder) / "bars.parquet"
            if (datetime.now(ZoneInfo("Asia/Shanghai")).date() - trading[0]).days < 14:
                self.download("daily-k-10d", path)
                first = db.execute("SELECT min(date_ms) FROM read_parquet(?)", [str(path)]).fetchone()[0]
                if first is None or first > millis(trading[0]):
                    self.download("daily-k", path)
            else:
                self.download("daily-k", path)
            cursor = db.execute("""
                SELECT date_ms, thscode, open_price, high_price, low_price, close_price, volume, turnover,
                       currency='CNY' AND "interval"='1d' AND adjusted='none' AS valid
                FROM read_parquet(?) WHERE date_ms BETWEEN ? AND ? ORDER BY date_ms
            """, [str(path), millis(trading[0]), millis(trading[-1])])
            stream = (row for chunk in iter(lambda: cursor.fetchmany(8192), []) for row in chunk)
            row = next(stream, None)
            for d in trading:
                stamp = millis(d)
                rows = []
                while row and row[0] <= stamp:
                    if row[0] != stamp or not row[-1]:
                        raise ValueError("同花顺日线文件日期、币种、周期或复权方式异常")
                    if row[1] in ids:
                        rows.append(bar(ids[row[1]], d, *row[2:-1]))
                    row = next(stream, None)
                yield rows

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
