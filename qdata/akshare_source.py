"""直接调用 AKShare 取得行业历史；分类字典可本地提供，不能猜历史版本。"""

import csv
import os
from contextlib import contextmanager
from datetime import date
from importlib.resources import files
from io import BytesIO
from pathlib import Path

from .common import day, intervals, security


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
    result = []
    for r in rows:
        result.append(dict(industry_code=r["行业代码"], scheme_version="2021",
                           valid_from=date(2021, 7, 30), valid_to=date.max,
                           level1_code=first[r["一级行业名称"]], level1_name=r["一级行业名称"],
                           level2_code=second.get((r["一级行业名称"], r["二级行业名称"])),
                           level2_name=r["二级行业名称"]))
    if not path.exists():
        path.write_bytes(payload)
    return result


def industry_rows(history, mapping, symbols, start, end):
    """mapping 为有版本及有效期的内部字典，避免旧行业套当前名称。"""
    from datetime import timedelta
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
            left, right = max(effective, start), min(stop, end + timedelta(days=1))
            if left >= right:
                continue
            code = latest[effective][0]
            # 分类版本变更本身也可形成边界，不把一版的字典用到另一版。
            candidates = [m for m in mapping if m["industry_code"] == code
                          and m["valid_from"] < right and m["valid_to"] > left]
            boundaries = sorted({left, right} | {d for m in candidates for d in (m["valid_from"], m["valid_to"])
                                               if left < d < right})
            for a, b in zip(boundaries, boundaries[1:]):
                matches = [m for m in candidates if m["valid_from"] <= a < m["valid_to"]]
                if len(matches) != 1:
                    raise ValueError(f"行业字典缺失或重叠：{symbol} 行业 {code}，{a}；需要对应版本映射")
                m = matches[0]
                raw.append(dict(security_id=item["security_id"], scheme="shenwan", scheme_version=m["scheme_version"],
                                effective_date=a, valid_to=b, level1_code=m["level1_code"], level1_name=m.get("level1_name") or None,
                                level2_code=m.get("level2_code") or None, level2_name=m.get("level2_name") or None, source="akshare"))
        result.extend(intervals(raw, ("scheme_version", "level1_code", "level1_name", "level2_code", "level2_name")))
    return result, metadata


class AKShare:
    datasets = {"industry"}

    def __init__(self):
        import akshare
        self.client = akshare

    def close(self):
        pass

    def fetch(self, dataset, symbols, kind, start, end, industry_map=None, cache=None, **options):
        if dataset not in self.datasets:
            raise ValueError(f"AKShare 适配器目前仅支持 industry")
        if kind != "stock":
            raise ValueError("行业归属仅支持股票")
        cache = cache or Path(".data/qdata-cache")
        with shenwan_tls(cache):
            if industry_map:
                with open(industry_map, encoding="utf-8-sig", newline="") as stream:
                    mapping = list(csv.DictReader(stream))
            else:
                mapping = default_mapping(cache)
            frame = self.client.stock_industry_clf_hist_sw()
        if not mapping:
            raise ValueError("行业字典为空")
        for m in mapping:
            for key in ("industry_code", "scheme_version", "level1_code"):
                if not m.get(key):
                    raise ValueError(f"行业字典缺少 {key}")
            m["valid_from"] = day(m.get("valid_from")) or date.min
            m["valid_to"] = day(m.get("valid_to")) or date.max
            if m["valid_from"] >= m["valid_to"]:
                raise ValueError("行业字典有效区间无效")
        history = frame.astype(object).where(frame.notna(), None).to_dict("records")
        return industry_rows(history, mapping, symbols, start, end)
