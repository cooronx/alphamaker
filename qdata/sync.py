"""按数据集同步；不在失败时静默切源或估算缺失数据。"""

from contextlib import closing
from datetime import date

from .akshare_source import AKShare
from .common import security
from .ftshare_source import FTShare
from .store import TABLES, write_batch


def sync(db, dataset, symbols, kind, start, end, industry_map=None):
    if dataset not in TABLES:
        raise ValueError(f"未知数据集：{dataset}")
    symbols = list(dict.fromkeys(security(s, kind)["symbol"] for s in symbols))
    if start > end or end >= date.max:
        raise ValueError("日期区间无效")
    if end > date.today():
        raise ValueError("同步结束日不能晚于今天")
    if dataset not in ("security", "calendar") and not symbols:
        raise ValueError("请指定 --symbols 或先同步 security 再使用 --all")
    with closing(AKShare() if dataset == "industry" else FTShare()) as client:
        # ponytail: 串行、单批事务；全市场长区间内存不足时改为按证券提交并报告各批结果。
        rows, metadata = client.fetch(dataset, symbols, kind, start, end, industry_map=industry_map)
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
