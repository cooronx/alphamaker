"""用申万官方 2021 版字典解析 AKShare 行业历史。"""

import os
from contextlib import contextmanager
from datetime import date, timedelta
from importlib.resources import files
from io import BytesIO
from pathlib import Path

from .common import DATA_DIR, day, intervals, security
from .rules import lifetime


@contextmanager
def shenwan_tls(cache):
    """为串行 AKShare 调用补齐已验证的 DigiCert 中间证书，不关闭校验。"""
    if os.environ.get("REQUESTS_CA_BUNDLE"):
        yield
        return
    import certifi
    cache = Path(cache)
    cache.mkdir(parents=True, exist_ok=True)
    bundle = cache / "shenwan-ca.pem"
    bundle.write_bytes(Path(certifi.where()).read_bytes() + files("qdata").joinpath("geotrust-intermediate.pem").read_bytes())
    # ponytail: 串行流程临时修改进程环境；并发采集时改用独立请求会话。
    os.environ["REQUESTS_CA_BUNDLE"] = str(bundle.resolve())
    try:
        yield
    finally:
        os.environ.pop("REQUESTS_CA_BUNDLE", None)


def default_mapping(cache):
    """下载官方2021分类字典；不把它应用到该版本推出前的历史。"""
    import pandas as pd
    import requests
    from akshare.utils.cons import headers
    url = "https://www.swsresearch.com/swindex/pdf/SwClass2021/SwClassCode_2021.xls"
    path = Path(cache) / "SwClassCode_2021.xls"
    if path.exists():
        payload = path.read_bytes()
    else:
        response = requests.get(url, headers=headers, timeout=30)
        response.raise_for_status()
        payload = response.content
    frame = pd.read_excel(BytesIO(payload), dtype=str)
    required = {"行业代码", "一级行业名称", "二级行业名称", "三级行业名称"}
    if not required <= set(frame.columns):
        raise ValueError("申万官方分类字典字段变化")
    rows = frame.astype(object).where(frame.notna(), None).to_dict("records")
    first = {r["一级行业名称"]: r["行业代码"] for r in rows if not r["二级行业名称"]}
    second = {(r["一级行业名称"], r["二级行业名称"]): r["行业代码"]
              for r in rows if r["二级行业名称"] and not r["三级行业名称"]}
    result = {}
    for r in rows:
        code = r["行业代码"]
        level1 = first.get(r["一级行业名称"])
        if not code or not level1 or code in result:
            raise ValueError(f"申万行业代码缺失、重复或无一级分类：{code}")
        result[code] = dict(level1_code=level1, level1_name=r["一级行业名称"],
                            level2_code=second.get((r["一级行业名称"], r["二级行业名称"])),
                            level2_name=r["二级行业名称"])
    if not result:
        raise ValueError("申万行业字典为空")
    if not path.exists():
        path.write_bytes(payload)
    return result


def industry_rows(history, mapping, symbols, start, end, aliases=None):
    wanted = set(symbols)
    by_stock = {}
    for r in history:
        code = str(r["symbol"]).zfill(6)
        if code.startswith("6"):
            symbol = code + ".XSHG"
        elif code.startswith(("0", "3")):
            symbol = code + ".XSHE"
        else:
            continue  # 首期仅沪深A股，不混入北交所。
        if aliases:
            symbol = aliases.get(symbol, symbol)
        if wanted and symbol not in wanted:
            continue
        effective = day(r["start_date"])
        if effective is None:
            raise ValueError(f"{symbol} 缺少行业生效日")
        if effective > end:
            continue
        by_stock.setdefault(symbol, []).append((effective, str(r["industry_code"]), day(r.get("update_time"))))
    result, metadata = [], []
    for symbol, changes in sorted(by_stock.items()):
        item = security(symbol, "stock", "akshare")
        first, until = lifetime(item)
        metadata.append(item)
        # 同日更正只取最新更新；若同更新时间对应多个行业，拒绝猜测。
        latest = {}
        for effective, code, updated in sorted(changes, key=lambda r: (r[0], r[2] or date.min)):
            if effective in latest and latest[effective][1] == updated and latest[effective][0] != code:
                raise ValueError(f"{symbol} 同日行业记录冲突")
            latest[effective] = (code, updated)
        ordered = sorted(latest)
        raw = []
        for i, effective in enumerate(ordered):
            stop = ordered[i + 1] if i + 1 < len(ordered) else end + timedelta(days=1)
            left, right = max(effective, start, first), min(stop, end + timedelta(days=1), until)
            if left >= right:
                continue
            code = latest[effective][0]
            if code not in mapping:
                raise ValueError(f"申万 2021 版字典缺少行业代码：{symbol} {code}，{left}")
            raw.append(dict(security_id=item["security_id"], scheme="shenwan", scheme_version="2021",
                            effective_date=left, valid_to=right, source="akshare", **mapping[code]))
        result.extend(intervals(raw, ("scheme_version", "level1_code", "level1_name", "level2_code", "level2_name")))
    return result, metadata


class AKShare:
    datasets = {"industry"}

    def __init__(self):
        import akshare
        self.client = akshare

    def close(self):
        pass

    def fetch(self, dataset, symbols, kind, start, end, *, cache=None, aliases=None):
        if dataset not in self.datasets:
            raise ValueError(f"AKShare 适配器目前仅支持 industry")
        if kind != "stock":
            raise ValueError("行业归属仅支持股票")
        if start < date(2021, 7, 30):
            raise ValueError("申万行业历史仅支持 2021-07-30 起的日期")
        cache = cache or DATA_DIR / "qdata-cache"
        with shenwan_tls(cache):
            mapping = default_mapping(cache)
            frame = self.client.stock_industry_clf_hist_sw()
        history = frame.astype(object).where(frame.notna(), None).to_dict("records")
        return industry_rows(history, mapping, symbols, start, end, aliases)
