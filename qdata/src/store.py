"""参数化写入、来源保护和事务；只接受内部统一记录。"""

from importlib.resources import files
from typing import Any
from uuid import uuid4

from .common import intervals
from .rules import DELISTING_LIMIT, IPO_LIMIT


TABLES = {
    "security": ("security", ("security_id",)),
    "calendar": ("trade_calendar", ("market", "calendar_date")),
    "bars": ("daily_bar", ("security_id", "trade_date")),
    "limits": ("daily_bar", ("security_id", "trade_date")),
    "suspensions": ("daily_suspension", ("security_id", "trade_date")),
    "factors": ("adjustment_factor", ("security_id", "ex_date")),
    "status": ("security_status", ("security_id", "effective_date")),
    "market_cap": ("daily_market_cap", ("security_id", "trade_date")),
    "industry": ("industry_membership", ("security_id", "scheme", "scheme_version", "effective_date")),
}


def sources_for(dataset, kind="stock"):
    if dataset == "bars" and kind == "stock":
        return ("ftshare", "hithink")
    return ("akshare",) if dataset == "industry" else ("ftshare",)


def initialize(db):
    sql = files("qdata").joinpath("init.sql").read_text(encoding="utf-8")
    tables = {name for name, in db.execute("SHOW TABLES").fetchall()}
    if "security" not in tables or "security_symbol_history" in tables:
        db.execute("BEGIN TRANSACTION;\n" + sql + "\nCOMMIT;")
        return
    # 旧库的主键约束绑定了代码，所有事实表在同一事务内更换主键。
    facts = sorted({table for table, _ in TABLES.values()} & tables - {"security", "trade_calendar"})
    db.execute("BEGIN")
    try:
        db.execute("DROP VIEW IF EXISTS reference_adjustment")
        for table in ["security", *facts]:
            db.execute(f"ALTER TABLE {table} RENAME TO legacy_{table}")
        db.execute(sql)
        db.execute("""
            CREATE TEMP TABLE id_map AS
            SELECT security_id AS old_id, instrument_type || ':' || uuid() AS new_id FROM legacy_security;
            INSERT INTO security BY NAME
            SELECT s.* REPLACE (m.new_id AS security_id) FROM legacy_security s JOIN id_map m ON s.security_id=m.old_id;
            INSERT INTO security_symbol_history(security_id,instrument_type,symbol,valid_from,valid_to,source)
            SELECT security_id,instrument_type,symbol,listed_date,delisted_date,source FROM security;
        """)
        for table in facts:
            db.execute(f"""INSERT INTO {table} BY NAME SELECT t.* REPLACE (m.new_id AS security_id)
                           FROM legacy_{table} t LEFT JOIN id_map m ON t.security_id=m.old_id""")
            db.execute(f"DROP TABLE legacy_{table}")
        db.execute("DROP TABLE legacy_security; DROP TABLE id_map")
        if "daily_suspension" not in tables:
            db.execute("""INSERT INTO daily_suspension SELECT security_id,trade_date,is_suspended,suspension_source,updated_at
                          FROM daily_bar WHERE is_suspended IS NOT NULL""")
        db.execute("COMMIT")
    except BaseException:
        db.execute("ROLLBACK")
        raise


def _resolve_ids(db, rows, dataset):
    """采集记录用类型和当时代码定位，只有数据库分配的稳定 ID 可进入事实表。"""
    # 同一证券的新旧代码可能有不同累计尺度，整段因子只用主表代码和上市区间。
    query = """
        SELECT instrument_type || ':' || symbol, security_id, valid_from, valid_to FROM security_symbol_history
    """
    if dataset == "factors":
        query = "SELECT instrument_type || ':' || symbol, security_id, listed_date, delisted_date FROM security"
    mapping = {key: (sid, left, right) for key, sid, left, right in db.execute(query).fetchall()}
    result = []
    for row in rows:
        key = row["security_id"]
        if key not in mapping:
            raise ValueError(f"证券主表不存在：{key}")
        sid, left, right = mapping[key]
        dt = row.get("trade_date") or row.get("ex_date") or row.get("effective_date")
        # 行业变更以证券为单位，可跨越代码切换。
        if "scheme" not in row and ((left and dt < left) or (right and (dt >= right or (row.get("valid_to") or dt) > right))):
            raise ValueError(f"{key} {dt} 超出代码有效期")
        result.append(row | {"security_id": sid})
    return result


def _existing(db, table, keys, row) -> dict[str, Any] | None:
    cursor = db.execute(f"SELECT * EXCLUDE (updated_at) FROM {table} WHERE " + " AND ".join(f"{k} = ?" for k in keys),
                        [row[k] for k in keys])
    values = cursor.fetchone()
    return dict(zip([c[0] for c in cursor.description], values)) if values else None


def _write(db, table, keys, row):
    columns = set(c[0] for c in db.execute(f"DESCRIBE {table}").fetchall())
    if not set(row) <= columns or "updated_at" in row:
        raise ValueError(f"{table} 存在未知字段或禁止外部传入 updated_at")
    old = _existing(db, table, keys, row)
    names = [k for k in row if not old or (k not in keys and row[k] != old[k])]

    def value(key):
        if key == "source_codes":
            return {"key": list(row[key]), "value": list(row[key].values())}
        return row[key]

    if old:
        # 不重写未变化的唯一键，避免 DuckDB 外键引用下的删除／重插行为。
        db.execute(f"UPDATE {table} SET " + ",".join([f"{k} = ?" for k in names] + ["updated_at = current_timestamp"])
                   + " WHERE " + " AND ".join(f"{k} = ?" for k in keys),
                   [value(k) for k in names] + [row[k] for k in keys])
    else:
        db.execute(f"INSERT INTO {table} ({','.join(names)}) VALUES ({','.join('?' for _ in names)})",
                   [value(k) for k in names])


def _overlay(old, incoming, fields):
    """以非空新值覆盖历史区间，保留同步范围外的数据和已知字段。"""
    # ponytail: 每只证券按边界扫描全部区间，O(n²)；单股变更达万条时换成双指针扫描。
    from datetime import date
    for row in old + incoming:
        if (not isinstance(row["effective_date"], date) or
                (row["valid_to"] is not None and row["valid_to"] <= row["effective_date"])):
            raise ValueError("历史有效区间必须右端晚于左端")
    boundary = sorted({r["effective_date"] for r in old + incoming}
                      | {r["valid_to"] or date.max for r in old + incoming})
    result = []
    for left, right in zip(boundary, boundary[1:]):
        before = [r for r in old if r["effective_date"] <= left < (r["valid_to"] or date.max)]
        after = [r for r in incoming if r["effective_date"] <= left < (r["valid_to"] or date.max)]
        if len(before) > 1 or len(after) > 1:
            raise ValueError("历史有效区间重叠")
        if not before and not after:
            continue
        row = dict((after or before)[0])
        if after and before:
            for field in fields:
                if row.get(field) is None:
                    row[field] = before[0].get(field)
        row.update(effective_date=left, valid_to=None if right == date.max else right)
        result.append(row)
    return intervals(result, fields)


def write_batch(db, dataset, rows, securities=()):
    """单项和全量共用事务；网络拉取在调用前完成，失败整批回滚。"""
    table, keys = TABLES[dataset]
    db.execute("BEGIN")
    try:
        written = len(rows)
        _upsert_securities(db, securities)
        if dataset not in ("security", "calendar"):
            rows = _resolve_ids(db, rows, dataset)
        source_field = {"limits": "price_limit_source", "suspensions": "suspension_source"}.get(dataset, "source")
        if dataset != "security":
            for row in rows:
                expected = sources_for(dataset, row.get("security_id", "").partition(":")[0])
                if dataset == "limits" and row.get("has_price_limit") is False:
                    expected = (*expected, IPO_LIMIT, DELISTING_LIMIT)
                if row.get(source_field) not in expected:
                    raise ValueError(f"{dataset} 来源必须为 {' / '.join(expected)}")
        if dataset == "security":
            _upsert_securities(db, rows)
        elif dataset in ("status", "industry"):
            groups = {}
            group_keys = keys[:-1]
            for row in rows:
                groups.setdefault(tuple(row[k] for k in group_keys), []).append(row)
            fields = ("risk_status", "name", "is_delisting") if dataset == "status" else (
                "level1_code", "level1_name", "level2_code", "level2_name")
            for group in groups.values():
                if not db.execute("SELECT 1 FROM security WHERE security_id = ?", [group[0]["security_id"]]).fetchone():
                    raise ValueError(f"证券主表不存在：{group[0]['security_id']}")
                cursor = db.execute(f"SELECT * EXCLUDE (updated_at) FROM {table} WHERE " + " AND ".join(f"{k} = ?" for k in group_keys),
                                    [group[0][k] for k in group_keys])
                columns = [c[0] for c in cursor.description]
                old = [dict(zip(columns, row)) for row in cursor.fetchall()]
                if any(r["source"] != group[0]["source"] for r in old + group):
                    raise ValueError("历史区间存在不同来源，禁止混用")
                merged = _overlay(old, group, fields)
                db.execute(f"DELETE FROM {table} WHERE " + " AND ".join(f"{k} = ?" for k in group_keys),
                           [group[0][k] for k in group_keys])
                for row in merged:
                    _write(db, table, keys, row)
        else:
            written = _bulk(db, dataset, rows)
        db.execute("COMMIT")
    except BaseException:
        db.execute("ROLLBACK")
        raise
    finally:
        db.unregister("_qdata_batch")
    return dict(written=written)


def _bulk(db, dataset, rows):
    import pandas as pd
    if not rows:
        return 0
    table, keys = TABLES[dataset]
    columns = list(dict.fromkeys(k for r in rows for k in r))
    allowed = {c[0] for c in db.execute(f"DESCRIBE {table}").fetchall()} - {"updated_at"}
    # 行情、限价、停牌各写自己的字段，不能跨组覆盖。
    if dataset == "bars":
        for field in ("volume", "amount"):
            if field not in columns:
                columns.append(field)
        allowed -= {"is_suspended", "suspension_source", "has_price_limit", "limit_up", "limit_down", "price_limit_source", "pre_close"}
    elif dataset in ("limits", "suspensions"):
        allowed = set(keys) | ({"has_price_limit", "limit_up", "limit_down", "price_limit_source", "pre_close"}
                              if dataset == "limits" else {"is_suspended", "suspension_source"})
    if not set(columns) <= allowed:
        raise ValueError("批量记录包含未知字段")
    # 按整批分析 Decimal，让高价股、大市值及不同小数位都参与精度推断。
    db.execute("SET pandas_analyze_sample = ?", [len(rows)])
    db.register("_qdata_batch", pd.DataFrame(rows, columns=columns))
    condition = " AND ".join(f"t.{k} = b.{k}" for k in keys)
    if "security_id" in columns and db.execute("""SELECT count(*) FROM _qdata_batch b
            LEFT JOIN security s ON s.security_id=b.security_id WHERE s.security_id IS NULL""").fetchone() != (0,):
        raise ValueError("批量数据包含不存在的证券")
    if dataset == "limits" and db.execute(
            f"SELECT count(*) FROM _qdata_batch b LEFT JOIN {table} t ON {condition} WHERE t.security_id IS NULL").fetchone() != (0,):
        raise ValueError("限价存在没有日线的记录")
    if dataset == "factors" and db.execute("""SELECT count(*) FROM adjustment_factor t
            JOIN (SELECT DISTINCT security_id, source FROM _qdata_batch) b USING (security_id) WHERE t.source<>b.source""").fetchone() != (0,):
        raise ValueError("一只股票的复权因子序列禁止混用来源")
    if db.execute("SELECT count(*) FROM (SELECT " + ",".join(keys)
                  + " FROM _qdata_batch GROUP BY " + ",".join(keys) + " HAVING count(*) > 1)").fetchone() != (0,):
        raise ValueError("批量主键重复")

    updates = []
    for c in columns:
        if c in keys:
            continue
        value = f"coalesce(excluded.{c}, {table}.{c})"
        if dataset == "bars" and c in ("volume", "amount"):
            value = f"CASE WHEN daily_bar.source = excluded.source THEN {value} ELSE excluded.{c} END"
        # 明确无限价时清除旧限价；其他空值保留已知数据，false / 0 照常更新。
        if dataset == "limits" and c in ("limit_up", "limit_down"):
            value = f"CASE WHEN excluded.has_price_limit IS FALSE THEN NULL ELSE {value} END"
        if dataset == "limits" and c == "price_limit_source":
            value = f"CASE WHEN excluded.has_price_limit IS NULL THEN {table}.{c} ELSE {value} END"
        updates.append(f"{c} = {value}")
    if dataset == "limits":
        patch = ",".join(updates + ["updated_at = now()"]).replace("excluded.", "b.")
        matched = " AND ".join(f"{table}.{k} = b.{k}" for k in keys)
        db.execute(f"UPDATE {table} SET {patch} FROM _qdata_batch b WHERE {matched}")
    else:
        protect = " WHERE daily_bar.source <> 'ftshare' OR excluded.source = 'ftshare'" if dataset == "bars" else ""
        db.execute(f"INSERT INTO {table} ({','.join(columns)}) SELECT {','.join(columns)} FROM _qdata_batch "
                   f"ON CONFLICT ({','.join(keys)}) DO UPDATE SET "
                   + ",".join(updates + ["updated_at = now()"]) + protect)
    written = db.fetchone()[0]
    if dataset in ("bars", "suspensions"):
        db.execute("""
            UPDATE daily_bar t SET is_suspended=s.is_suspended, suspension_source=s.suspension_source,
                updated_at=now()
            FROM daily_suspension s JOIN _qdata_batch b USING (security_id, trade_date)
            WHERE t.security_id=s.security_id AND t.trade_date=s.trade_date
              AND (t.is_suspended IS DISTINCT FROM s.is_suspended
                   OR t.suspension_source IS DISTINCT FROM s.suspension_source)
        """)
    return written


def _upsert_securities(db, rows):
    """合并代码映射；AKShare 行业附带的简表不能覆盖 FTShare 证券资料。"""
    for original in rows:
        if original.get("source") not in ("ftshare", "akshare"):
            raise ValueError("证券来源必须为 ftshare / akshare")
        row = dict(original)
        existing = db.execute("""SELECT security_id FROM security_symbol_history
                                WHERE instrument_type=? AND symbol=?""", [row["instrument_type"], row["symbol"]]).fetchone()
        row["security_id"] = existing[0] if existing else f"{row['instrument_type']}:{uuid4()}"
        old = _existing(db, "security", ("security_id",), row) if existing else None
        if old and old["symbol"] != row["symbol"]:
            continue  # 历史代码不得覆盖当前证券资料。
        if old:
            # 空值不清空已知资料；行业源只补自己的代码映射。
            row = {k: v for k, v in row.items() if v is not None}
            if original["source"] == "akshare" and old["source"] == "ftshare":
                row = {"security_id": old["security_id"]}
            merged = dict(old["source_codes"])
            for name, mapping in original.get("source_codes", {}).items():
                merged[name] = merged.get(name, {}) | {k: v for k, v in mapping.items() if v is not None}
                merged[name].setdefault("company_code", None)
            row = old | row | {"source_codes": merged}
        for name, mapping in (row.get("source_codes") or {}).items():
            if not mapping.get("symbol"):
                raise ValueError("供应商代码映射为空")
            duplicate = db.execute("""SELECT security_id FROM security
                WHERE instrument_type = ? AND source_codes[?].symbol = ? AND security_id <> ?""",
                [row["instrument_type"], name, mapping["symbol"], row["security_id"]]).fetchone()
            if duplicate:
                raise ValueError("同一供应商完整代码映射到了不同内部证券")
        _write(db, "security", ("security_id",), row)
        db.execute("""
            INSERT INTO security_symbol_history(security_id,instrument_type,symbol,valid_from,valid_to,source)
            VALUES (?,?,?,?,?,?)
            ON CONFLICT (instrument_type,symbol) DO UPDATE SET
                valid_from=coalesce(excluded.valid_from,security_symbol_history.valid_from),
                valid_to=coalesce(excluded.valid_to,security_symbol_history.valid_to),
                source=excluded.source, updated_at=now()
            WHERE security_symbol_history.source <> 'ftshare_timeline'
        """, [row["security_id"], row["instrument_type"], row["symbol"], row.get("listed_date"),
              row.get("delisted_date"), row["source"]])
