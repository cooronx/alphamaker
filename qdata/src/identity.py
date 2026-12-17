"""交易代码只在有效期内定位证券。一次换码不会产生新的持仓身份。"""

from collections import defaultdict
from uuid import uuid4

from .common import security


def chains(changes):
    """验证整个时间线后再写入。代码复用或分叉没有足够信息安全合并。"""
    following, previous = {}, {}
    for row in changes:
        old, new = row["old"], row["new"]
        if old in following or new in previous or old == new:
            raise ValueError(f"换码记录重复或分叉：{old} → {new}")
        following[old] = row
        previous[new] = row
    result = []
    for root in following.keys() - previous.keys():
        periods = []
        symbol = root
        while symbol in following:
            event = following[symbol]
            if periods and periods[-1][2] != event["start"]:
                raise ValueError(f"代码有效期不连续：{symbol}")
            first = previous[symbol]["first_trade"] if periods else None
            periods.append((symbol, event["start"], event["switch"], first, event["last_trade"]))
            symbol = event["new"]
        periods.append((symbol, event["switch"], None, event["first_trade"], None))
        result.append(periods)
    if sum(len(periods) - 1 for periods in result) != len(changes):
        raise ValueError("换码时间线存在循环")
    return result


def apply_changes(db, changes):
    """新旧代码已经分别入库时，保留最早的 ID。重复事实或区间重叠使整批回滚。"""
    groups = chains(changes)
    if not groups:
        raise ValueError("沪深换码时间线为空")
    db.execute("BEGIN")
    try:
        written = sum(_merge(db, periods) for periods in groups)
        db.execute("COMMIT")
    except BaseException:
        db.execute("ROLLBACK")
        raise
    return dict(fetched=len(changes), written=written)


def _merge(db, periods):
    symbols = [p[0] for p in periods]
    current = security(symbols[-1], source="ftshare")
    existing = dict(db.execute("""
        SELECT symbol,security_id FROM security_symbol_history
        WHERE instrument_type='stock' AND symbol IN (SELECT unnest(?))
    """, [symbols]).fetchall())
    ids = list(dict.fromkeys(existing[s] for s in symbols if s in existing))
    sid = ids[0] if ids else f"stock:{uuid4()}"
    if ids:
        known = db.execute("""
            SELECT symbol,valid_from,valid_to FROM security_symbol_history
            WHERE security_id IN (SELECT unnest(?)) AND source='ftshare_timeline'
        """, [ids]).fetchall()
        bounds = {s: (a,b) for s,a,b,_,_ in periods}
        for symbol, left, right in known:
            if symbol not in bounds or bounds[symbol][0] != left or (right and bounds[symbol][1] != right):
                raise ValueError(f"已入库换码区间与上游冲突：{symbol}")
        if len(known) == len(periods) and len(ids) == 1:
            actual = db.execute("""SELECT symbol,valid_from,valid_to,first_trade_date,last_trade_date
                                   FROM security_symbol_history WHERE security_id=? ORDER BY valid_from""", [sid]).fetchall()
            if actual == periods:
                return 0
        for other in ids[1:]:
            for table in ("daily_bar", "daily_suspension", "daily_market_cap", "adjustment_factor",
                          "security_status", "industry_membership"):
                db.execute(f"UPDATE {table} SET security_id=? WHERE security_id=?", [sid, other])
        if len(ids) > 1:
            for table, keys in (("security_status", "security_id"), ("industry_membership", "scheme,scheme_version")):
                if db.execute(f"""SELECT 1 FROM {table} WHERE security_id=?
                    QUALIFY lead(effective_date) OVER (PARTITION BY {keys} ORDER BY effective_date)
                    < coalesce(valid_to, DATE '9999-12-31') LIMIT 1""", [sid]).fetchone():
                    raise ValueError(f"{table} 换码前后区间冲突：{symbols}")
        # 优先采用当前代码的主表资料，保留原始上市日，不用换码日代替。
        keep = existing.get(symbols[-1], sid)
        db.execute("DELETE FROM security WHERE security_id IN (SELECT unnest(?)) AND security_id<>?", [ids, keep])
        db.execute("""UPDATE security SET security_id=?,symbol=?,code=?,updated_at=now(),
                          source_codes=CASE WHEN symbol=? THEN source_codes ELSE map() END,
                          source=CASE WHEN symbol=? THEN source ELSE 'ftshare' END
                      WHERE security_id=?""", [sid, current["symbol"], current["code"],
                                               current["symbol"], current["symbol"], keep])
        db.execute("DELETE FROM security_symbol_history WHERE security_id IN (SELECT unnest(?))", [ids])
    else:
        db.execute("""INSERT INTO security(security_id,symbol,code,market,instrument_type,source)
                      VALUES (?,?,?,?,'stock','ftshare')""", [sid,current["symbol"],current["code"],current["market"]])
    db.executemany("""INSERT INTO security_symbol_history
        (security_id,instrument_type,symbol,valid_from,valid_to,first_trade_date,last_trade_date,source)
        VALUES (?,'stock',?,?,?,?,?,'ftshare_timeline')""", [(sid,*p) for p in periods])
    return len(periods) - 1


def aliases(db):
    return dict(db.execute("""SELECT h.symbol,s.symbol FROM security_symbol_history h
        JOIN security s USING(security_id) WHERE h.symbol<>s.symbol""").fetchall())


def expand(db, stocks):
    """为上游请求展开历史代码，按日期裁剪。主表始终只保留一条证券记录。"""
    history = defaultdict(list)
    for current, symbol, left, right in db.execute("""
        SELECT s.symbol,h.symbol,h.valid_from,h.valid_to FROM security_symbol_history h
        JOIN security s USING(security_id) WHERE h.source='ftshare_timeline'
        ORDER BY h.valid_from
    """).fetchall():
        history[current].append((symbol,left,right))
    result = []
    for item in stocks:
        if item["symbol"] not in history:
            result.append(item)
            continue
        for symbol,left,right in history[item["symbol"]]:
            result.append(item | security(symbol) | dict(valid_from=left, valid_to=right))
    return result
