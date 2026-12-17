"""python -m test.test_sync：离线验证转换、幂等写入、来源边界和事务。"""

from datetime import date, timedelta
from decimal import Decimal
from unittest.mock import Mock, patch

import duckdb

from qdata.akshare_source import AKShare, industry_rows
from qdata.common import day, integer, millis, number, security
from qdata.ftshare_source import FTShare
from qdata.hithink_source import HiThink
from qdata.rules import ipo_no_limit
from qdata.store import initialize, write_batch
from qdata.__main__ import batches, check_indices
from qdata.sync import save, sync


def rejects(call):
    try:
        call()
    except (ValueError, duckdb.ConstraintException):
        return
    raise AssertionError("应拒绝错误数据")


def check_sync():
    sid = "stock:000001.XSHE"
    d = date(2026, 6, 23)
    assert security("sz.000001")["security_id"] == sid
    assert day("20260623") == d and number("1.2300") == Decimal("1.2300")
    assert integer("100.0") == 100 and number("") is None
    for value in ("Infinity", "-Infinity"):
        rejects(lambda: number(value))
    assert number("NaN") is None
    rejects(lambda: integer("1.5"))
    rejects(lambda: security("000001"))
    rejects(lambda: security("900901.SH"))

    with duckdb.connect(":memory:") as db:
        initialize(db)
        ft = security("000001.SZ", source="ftshare")
        ft["name"] = "平安银行"
        ft["source_codes"]["ftshare"]["company_code"] = "10004085"
        ak = security("000001.XSHE", source="akshare") | {"name": "旧名称"}
        bar = dict(security_id=sid, trade_date=d, open=Decimal(10), high=Decimal(12),
                   low=Decimal(9), close=Decimal(11), volume=100, amount=Decimal(1100), source="hithink")
        write_batch(db, "bars", [bar], [ft])
        write_batch(db, "bars", [bar], [ft])
        assert db.execute("SELECT count(*) FROM daily_bar").fetchone() == (1,)
        write_batch(db, "security", [ak])
        row = db.execute("SELECT name, source_codes FROM security").fetchone()
        assert row is not None
        name, mapping = row
        assert name == "平安银行" and len(mapping) == 2
        assert mapping["ftshare"]["company_code"] == "10004085"
        # MAP 主表在事实数据已存在时仍能更新。
        write_batch(db, "security", [ft | {"name": "新名称"}])
        assert db.execute("SELECT name FROM security").fetchone() == ("新名称",)
        limits = dict(security_id=sid, trade_date=d, has_price_limit=True, limit_up=Decimal(12),
                      limit_down=Decimal(9), price_limit_source="ftshare")
        source = FTShare.__new__(FTShare)
        source._names = {sid: []}
        ref = source.limit_row(ft, dict(trade_date=d, pre_close="10.230000"))
        write_batch(db, "limits", [ref])
        assert db.execute("SELECT pre_close,has_price_limit,price_limit_source FROM daily_bar").fetchone() == (
            Decimal("10.23"), None, None)
        write_batch(db, "limits", [limits])
        write_batch(db, "limits", [ref])
        assert db.execute("SELECT pre_close,limit_up,price_limit_source FROM daily_bar").fetchone() == (
            Decimal("10.23"), Decimal(12), "ftshare")
        rejects(lambda: write_batch(db, "bars", [bar | {"source": "akshare", "close": Decimal(10)}]))
        write_batch(db, "suspensions", [dict(security_id=sid, trade_date=d, is_suspended=False,
                                             suspension_source="ftshare")])
        assert db.execute("SELECT close,limit_up,is_suspended FROM daily_bar").fetchone() == (Decimal(11), Decimal(12), False)
        write_batch(db, "bars", [bar | {"amount": None}])
        assert db.execute("SELECT amount,limit_down FROM daily_bar").fetchone() == (Decimal(1100), Decimal(9))
        write_batch(db, "limits", [limits | {"has_price_limit": False, "limit_up": None, "limit_down": None}])
        assert db.execute("SELECT has_price_limit,limit_up FROM daily_bar").fetchone() == (False, None)
        write_batch(db, "bars", [bar | dict(source="ftshare", volume=None, amount=None)])
        write_batch(db, "bars", [bar])
        assert db.execute("SELECT source,volume,amount FROM daily_bar").fetchone() == ("ftshare", None, None)
        # 第二行失败，第一行和伴随的证券元信息也必须回滚。
        bad = bar | {"trade_date": date(2026, 6, 25), "high": Decimal(1)}
        rejects(lambda: write_batch(db, "bars", [bar | {"trade_date": date(2026, 6, 24)}, bad], [ft | {"name": "不应留下"}]))
        assert db.execute("SELECT count(*) FROM daily_bar").fetchone() == (1,)
        assert db.execute("SELECT name FROM security").fetchone() == ("新名称",)
        rejects(lambda: write_batch(db, "bars", [bar | {"security_id": "stock:999999.XSHE"}]))
        factor = dict(security_id=sid, ex_date=d, cumulative_factor=Decimal(2), source="ftshare")
        write_batch(db, "factors", [factor])
        rejects(lambda: write_batch(db, "factors", [factor | {"source": "akshare"}]))
        state = dict(security_id=sid, effective_date=date(2026, 1, 1), valid_to=date(2026, 4, 1),
                     risk_status="st", name="原名", source="ftshare")
        write_batch(db, "status", [state])
        changed = state | {"effective_date": date(2026, 2, 1), "valid_to": date(2026, 3, 1), "risk_status": None, "name": "新名"}
        write_batch(db, "status", [changed])
        write_batch(db, "status", [changed])
        assert db.execute("SELECT risk_status,name FROM security_status ORDER BY effective_date").fetchall() == [
            ("st", "原名"), ("st", "新名"), ("st", "原名")]
        rejects(lambda: write_batch(db, "status", [changed, changed | {"name": "冲突"}]))
        rejects(lambda: write_batch(db, "status", [changed | {"valid_to": changed["effective_date"]}]))
        assert db.execute("SELECT count(*) FROM security_status").fetchone() == (3,)

    history = [dict(symbol="000001", industry_code="480101", start_date="20210730"),
               dict(symbol="000001", industry_code="480301", start_date="20220101")]
    mapping = {code: dict(level1_code="480000", level2_code=code[:4] + "00")
               for code in ("480101", "480301")}
    start, end = date(2021, 7, 30), date(2022, 1, 1)
    rows, metadata = industry_rows(history, mapping, ["000001.XSHE"], start, end)
    assert len(rows) == 2 and rows[0]["valid_to"] == rows[1]["effective_date"]
    assert all(r["scheme_version"] == "2021" for r in rows)
    rejects(lambda: industry_rows(history, {}, [], start, end))
    rejects(lambda: AKShare().fetch("industry", [], "stock", start - timedelta(days=1), end))

    # 单项命令与全量采集必须走同一写入路径，来源按数据集固定。
    ft_client = Mock()
    ft_client.code_changes.return_value = [dict(old="000009.XSHE", new="000010.XSHE", start=date(1991,4,3),
                                               switch=date(2000,1,1), last_trade=None, first_trade=None)]
    ft_client.calendar.return_value = [dict(calendar_date=d, is_open=True)]
    ft_client.securities.return_value = [ft]
    ak_client = Mock(fetch=Mock(return_value=(rows, metadata)))
    with duckdb.connect(":memory:") as db, patch("qdata.sync.FTShare", return_value=ft_client), patch(
            "qdata.sync.AKShare", return_value=ak_client), patch("qdata.sync.HiThink") as ths:
        initialize(db)
        primary = bar | dict(source="ftshare", close=Decimal(10))
        ft_client.fetch.return_value = ([primary], [])
        assert sync(db, "bars", ["sz.000001", "000001.SZ"], "stock", d, d)["written"] == 1
        ths.assert_not_called()
        ft_client.close.assert_called_once_with()
        # 首日已有 FTShare 数据，缺日补采不能覆盖它，也不能覆盖次日快照。
        middle, last = d + timedelta(days=1), d + timedelta(days=2)
        ft_client.calendar.return_value = [dict(calendar_date=day, is_open=True) for day in (d, middle, last)]
        ft_client.daily.side_effect = [[], [primary | dict(trade_date=middle)], []]
        ths.return_value.batch.return_value = [bar | dict(trade_date=day) for day in (d, middle, last)]
        sync(db, "bars", ["000001.SZ"], "stock", d, last, all_symbols=True)
        ths.return_value.batch.assert_called_once_with(["000001.XSHE"], "stock", d, last)
        assert db.execute("SELECT source, close FROM daily_bar ORDER BY trade_date").fetchall() == [
            ("ftshare", 10), ("ftshare", 10), ("hithink", 11)]
        ft_client.securities.return_value = [ft | dict(delisted_date=last + timedelta(days=1))]
        ft_client.fetch.return_value = ([primary | dict(trade_date=day) for day in (d, middle, last)], [])
        sync(db, "bars", ["000001.SZ"], "stock", d, last)
        assert ths.return_value.batch.call_count == 1
        assert db.execute("SELECT count(*) FROM daily_bar WHERE source='ftshare'").fetchone() == (3,)

        ft_client.fetch.return_value = ([primary], [])
        try:
            sync(db, "bars", ["000001.SZ"], "stock", d, last)
        except RuntimeError as exc:
            assert "共 2 项" in str(exc)
        else:
            raise AssertionError("部分缺日必须报告")
        rejects(lambda: save(db, "industry", [], [], [], "stock", start, end))
        rejects(lambda: save(db, "industry", rows, [], [], "stock", start, end - timedelta(days=2)))
        assert ths.return_value.batch.call_count == 1

        assert sync(db, "industry", ["000001.XSHE"], "stock", start, end)["written"] == 2
        ak_client.close.assert_called_once_with()
        assert db.execute("SELECT name,source FROM security WHERE symbol='000001.XSHE'").fetchone() == ("平安银行", "ftshare")
        # 删除旧因子适配逻辑后，范围外基准仍须拒绝，不能绕过统一日期检查。
        ft_client.fetch.return_value = ([factor | {"ex_date": date(2020, 1, 1)}], [ft])
        rejects(lambda: sync(db, "factors", ["000001.XSHE"], "stock", d, d))
        assert db.execute("SELECT count(*) FROM adjustment_factor").fetchone() == (0,)
        ft_client.calendar.return_value = [dict(calendar_date=d, is_open=True)]
        ft_client.daily.side_effect = [[factor]]
        assert sync(db, "factors", ["000001.SZ"], "stock", d, d, all_symbols=True)["written"] == 1
        assert ft_client.daily.call_args.args[0] == "factors"

    # FTShare 转换使用真实接口契约；fake 只替代网络，不替代适配器或数据库。
    source = FTShare.__new__(FTShare)
    source._names = {}
    source.securities = lambda symbols, kind: [ft]
    def rows_for(name, *args, **params):
        if name == "stock_candlesticks":
            return [dict(ts_millis=millis(d) + 15 * 3600 * 1000, open="10", high="12", low="9", close="11", volume=100, turnover="1100")]
        if name == "namechange":
            return [dict(trade_code="000001.SZ", name="历史名", start_date="20200101", end_date=None)]
        if name == "risk_warning_stocks":
            return [dict(stock_code="000001", risk_type="*ST", st_start_date=20260623, st_end_date=None)]
        raise AssertionError(name)
    source.rows = rows_for
    source.calendar = lambda start, end: [dict(market="XSHG", calendar_date=d, is_open=True)]
    ft["listed_date"] = date(1991, 4, 3)
    ft["delisted_date"] = None
    converted, _ = source.fetch("bars", ["000001.XSHE"], "stock", d, d)
    assert converted[0]["trade_date"] == d and converted[0]["amount"] == Decimal(1100)
    converted, _ = source.fetch("status", ["000001.XSHE"], "stock", d, d)
    assert converted[0]["risk_status"] == "star_st" and converted[0]["name"] == "历史名"
    with patch.object(source, "fetch_suspensions", return_value=([], [ft])) as fetch_suspensions:
        assert source.fetch("suspensions", ["000001.XSHE"], "stock", d, d) == ([], [ft])
        fetch_suspensions.assert_called_once_with(["000001.XSHE"], "stock", d, d, None)
    print("通过：规范化、幂等同步、来源保护、MAP 更新、限价三态、事务回滚、历史区间与FTShare／AKShare 格式转换")


def check_ftshare_env():
    import os
    from contextlib import chdir
    from pathlib import Path
    from tempfile import TemporaryDirectory
    with TemporaryDirectory() as folder:
        package = Path(folder) / "qdata"
        package.mkdir()
        config = package / ".env"
        config.write_text('# 测试配置\nFTSHARE_API_KEY="file-test-key" # 注释\n')
        with chdir(folder), patch("qdata.ftshare_source.ROOT", package):
            with patch.dict(os.environ, {}, clear=True):
                source = FTShare()
                try:
                    assert source.client.headers["FTSHARE_API_KEY"] == "file-test-key"
                finally:
                    source.close()
            with patch.dict(os.environ, {"FTSHARE_API_KEY": "terminal-test-key"}, clear=True):
                source = FTShare()
                try:
                    assert source.client.headers["FTSHARE_API_KEY"] == "terminal-test-key"
                finally:
                    source.close()
            config.unlink()
            with patch.dict(os.environ, {}, clear=True):
                source = FTShare()
                try:
                    assert not source.client.headers.get("FTSHARE_API_KEY")
                finally:
                    source.close()
    print("通过：根目录 .env 自动加载、工作目录无关、环境变量优先及配置缺省")


def check_hithink():
    d = date(2026, 6, 23)
    assert [len(b) for b in batches(list(range(21)))] == [10, 10, 1]
    with patch.dict("os.environ", HITHINK_FINANCE_API_KEY="local-test-key"):
        h = HiThink()
    candle = dict(date_ms=millis(d), open_price=10.65, high_price=10.91, low_price=10.63,
                  close_price=10.71, volume=119060407, turnover=1285360400)
    data = dict(interval="1d", adjust="none", item=[dict(thscode="000001.SZ", item=[candle])])
    with patch.object(h, "get", return_value=data) as get:
        rows = h.batch(["000001.XSHE"], "stock", d, d)
        assert get.call_args.kwargs["adjust"] == "none"
        assert rows[0]["source"] == "hithink" and rows[0]["trade_date"] == d
        assert rows[0]["close"] == Decimal("10.71") and rows[0]["amount"] == 1285360400
        data["adjust"] = "forward"
        rejects(lambda: h.batch(["000001.XSHE"], "stock", d, d))
        rejects(lambda: h.batch(["000300.XSHG"], "index", d, d))
        data["item"][0]["thscode"] = "000300.SH"
        data["adjust"] = None
        assert h.batch(["000300.XSHG"], "index", d, d)[0]["security_id"] == "index:000300.XSHG"
        assert "adjust" not in get.call_args.kwargs
        rejects(lambda: h.batch(["000300.XSHG"], "index", d + timedelta(days=1), d + timedelta(days=1)))
    print("通过：同花顺分批、股票不复权、指数代码和日期校验")


def check_ipo_limits():
    source = FTShare.__new__(FTShare)
    source.client = Mock()
    source._names = {}
    source.client.namechange.return_value = []
    source._open_days = {}
    stock = security("601091.SH") | dict(board="main", listed_date=date(2026, 9, 17))
    fifth = date(2026, 9, 23)
    source.client.trading_calendar.return_value = {"data": dict(
        market="cn", start_date=20260917, end_date=20260923,
        trade_dates=[20260917, 20260918, 20260921, 20260922, 20260923])}
    raw = dict(symbol="601091.SH", trade_date=20260923, up_limit=None, down_limit=None)
    source.client.stk_limit.return_value = [raw]
    rows = source.daily("limits", [stock], fifth)
    assert rows == [dict(security_id=stock["security_id"], trade_date=fifth, has_price_limit=False,
                         limit_up=None, limit_down=None, price_limit_source="derived:ftshare:ipo_first_five")]
    assert source.fetch("limits", [stock["symbol"]], "stock", fifth, fifth, metadata=[stock])[0] == rows
    source.client.trading_calendar.assert_called_once()
    source._open_days[date(2026, 9, 24)] = True
    assert source.limit_row(stock, raw | dict(trade_date=20260924)) is None
    assert source.limit_row(stock, raw | dict(trade_date=20260919)) is None
    with patch("qdata.ftshare_source.logger.warning") as warning:
        assert source.limit_row(stock, raw | dict(up_limit="33")) is None
        assert warning.call_args.args[1:] == (stock["security_id"], fifth, "33", None)
    rejects(lambda: source.limit_row(stock, raw | dict(up_limit="25", down_limit="27")))
    assert source.limit_row(stock, {"trade_date": fifth}) is None
    assert source.limit_row(stock, raw | dict(pre_close="5.89"))["pre_close"] == Decimal("5.89")
    assert source.limit_row(stock, raw | dict(up_limit="33", down_limit="27"))["has_price_limit"]
    assert source.limit_row(stock | dict(board=None), raw) is None
    assert source.limit_row(stock | dict(listed_date=None), raw) is None
    for board, first in [("main", date(2023, 4, 10)), ("chinext", date(2020, 8, 24)), ("star", date(2019, 7, 22))]:
        source._open_days[first] = True
        item = dict(board=board, listed_date=first)
        assert ipo_no_limit(item, first, source.is_open)
        assert not ipo_no_limit(item | dict(listed_date=first - timedelta(days=3)), first, source.is_open)


def check_delisting():
    first, second = date(2023, 6, 12), date(2023, 6, 13)
    source = FTShare.__new__(FTShare)
    source.client = Mock()
    source._names = {}
    source._open_days = {}
    source.client.trading_calendar.return_value = {"data": dict(
        market="cn", start_date=20230610, end_date=20230612, trade_dates=[20230612])}
    source.client.risk_warning_stocks.return_value = [dict(stock_code="000001", risk_type="ST")]
    with duckdb.connect(":memory:") as db:
        initialize(db)
        for code, name in [("688086.SH", "退市紫晶"), ("000038.SZ", "大通退")]:
            item = security(code, source="ftshare") | dict(listed_date=date(2010, 1, 1))
            source.client.namechange.return_value = [
                dict(trade_code=code, name=name, start_date="20230610", end_date=None),
                dict(trade_code=code, name="*ST旧名", start_date="20230101", end_date="20230609")]
            raw = dict(symbol=code, trade_date=second, up_limit=11, down_limit=9, pre_close=10)
            assert source.limit_row(item, raw)["has_price_limit"]
            assert source.limit_row(item, raw | dict(trade_date=date(2023, 6, 9)))["has_price_limit"]
            source.client.stk_limit.return_value = [raw | dict(trade_date=first)]
            candle = dict(ts_millis=millis(first), open=10, high=11, low=9, close=10, volume=100, turnover=1000)
            source.client.stock_candlesticks.return_value = [candle]
            assert source.daily("limits", [item], first)[0]["has_price_limit"] is True
            source.client.stock_candlesticks.return_value = [candle | dict(open=8, low=8)]
            rows = source.daily("limits", [item], first)
            assert rows[0]["has_price_limit"] is True and rows[0]["limit_down"] == 9
            source.client.stock_candlesticks.assert_not_called()
            source.client.stk_limit.return_value = [raw | dict(trade_date=first, up_limit=None, down_limit=None)]
            unlimited = source.fetch("limits", [item["symbol"]], "stock", first, first, metadata=[item])[0]
            assert unlimited[0]["has_price_limit"] is False and unlimited[0]["pre_close"] == 10
            assert unlimited[0]["price_limit_source"] == "derived:ftshare:delisting_first_day"
            write_batch(db, "bars", [source.bar_row(candle, item)], [item])
            write_batch(db, "limits", unlimited)
            assert db.execute("SELECT price_limit_source FROM daily_bar JOIN security USING(security_id) WHERE symbol=?",
                              [item["symbol"]]).fetchone() == ("derived:ftshare:delisting_first_day",)
            states = source.status([item], first, second, trading=[first, second])
            assert states[0]["risk_status"] == "normal" and states[0]["is_delisting"] is True
            unknown = source.status([item | dict(listed_date=None)], first, first, trading=[first])
            assert unknown[0]["risk_status"] is None and unknown[0]["is_delisting"] is True
            write_batch(db, "status", states, [item])
            write_batch(db, "status", source.status([item], second, second, trading=[second]))
        assert db.execute("SELECT count(*) FROM security_status WHERE is_delisting AND risk_status='normal'").fetchone() == (2,)
        assert source.client.namechange.call_count == 2
        source.client.trading_calendar.assert_called_once()


def check_month_boundary():
    source = FTShare.__new__(FTShare)
    item = security("000001.SZ") | dict(listed_date=date(2020, 1, 1))
    source._names = {item["security_id"]: []}
    friday, sunday, monday = date(2026, 1, 30), date(2026, 2, 1), date(2026, 2, 2)
    source._open_days = {friday: True, friday + timedelta(days=1): False, sunday: False}
    source.rows = lambda *args, date: [dict(stock_code="000001" if date == "20260130" else "000002", risk_type="ST")]
    rows = source.status([item], sunday, monday, [monday])
    assert [(r["effective_date"], r["risk_status"]) for r in rows] == [(sunday, "st"), (monday, "normal")]


def check_code_switch():
    before, after = date(2025, 2, 14), date(2025, 2, 17)
    source = FTShare.__new__(FTShare)
    source.client = Mock()
    source._names = {}
    source.client.namechange.return_value = []
    source.client.company_list.return_value = []
    source.client.stock_description.side_effect = lambda **kw: (
        [] if kw["symbol_id"] == "300114.XSHE" else [dict(symbol="302132.SZ", listing_date="20100827")])
    from qdata.identity import expand, apply_changes
    source.client.stk_code_change_timeline.return_value = [
        dict(old_code="300114",new_code="302132",market="SZ",old_code_start="20100827",
             old_code_end="20250216",new_code_start="20250217",old_last_trade_dt="20250214",new_first_trade_dt="20250217")]
    with duckdb.connect(":memory:") as db:
        initialize(db)
        apply_changes(db, source.code_changes())
        stocks = expand(db,source.securities([], "stock"))
    symbols = [item["symbol"] for item in stocks]
    assert sorted(symbols) == ["300114.XSHE", "302132.XSHE"]
    source.client.risk_warning_stocks.return_value = [dict(stock_code="000001", risk_type="ST")]
    old = stocks[:1]
    states = source.status(old, before, after, trading=[before, after])
    assert [(r["effective_date"], r["valid_to"], r["risk_status"]) for r in states] == [(before, after, "normal")]
    source.calendar = Mock(return_value=[dict(calendar_date=d, is_open=True) for d in (before, after)])
    raw = [dict(ts_millis=millis(d), open="10", high="12", low="9", close="11",
                volume=100, turnover="1100") for d in (before, after)]
    source.client.stock_candlesticks.side_effect = lambda **kw: [
        r for r in raw if kw["since_ts_millis"] <= r["ts_millis"] <= kw["until_ts_millis"]]
    assert old[0]["source"] == "ftshare"
    for dt, code in [(before, "300114"), (after, "302132")]:
        source.client.stock_adjust_factor.return_value = [
            dict(symbol=r["symbol"], trade_date=dt, ex_adj_factor="2") for r in stocks]
        assert [r["security_id"] for r in source.daily("factors", stocks, dt)] == [f"stock:{code}.XSHE"]
        assert [r["security_id"] for r in source.status(stocks, dt, dt, [dt])] == [f"stock:{code}.XSHE"]
    source.client.stock_candlesticks_daily.side_effect = [
        [row | dict(trade_code=s) for s in symbols] for row in raw]
    with duckdb.connect(":memory:") as db, patch("qdata.sync.FTShare", return_value=source), patch(
            "qdata.sync.HiThink") as ths:
        initialize(db)
        sync(db, "code_changes", [], "stock", before, after)
        write_batch(db, "security", source.securities([], "stock"))
        def factors(**params):
            dates = [day(params["trade_date"])] if "trade_date" in params else [before, after]
            return [dict(symbol=params.get("symbol", symbols[1]), trade_date=d, ex_adj_factor="2") for d in dates]

        source.client.stock_adjust_factor.side_effect = factors
        for all_symbols in (True, False):
            assert sync(db, "factors", [symbols[0]], "stock", before, after, all_symbols=all_symbols)["fetched"] == 2
            assert db.execute("SELECT count(*) FROM adjustment_factor").fetchone() == (2,)
            assert sync(db, "bars", [symbols[0]], "stock", before, after, all_symbols=all_symbols)["fetched"] == 2
            assert db.execute("SELECT instrument_type || ':' || symbol,trade_date FROM daily_bar JOIN security_symbol_history USING(security_id) WHERE trade_date>=valid_from AND (valid_to IS NULL OR trade_date<valid_to) ORDER BY trade_date").fetchall() == [
                ("stock:300114.XSHE", before), ("stock:302132.XSHE", after)]
            assert db.execute("SELECT count(DISTINCT security_id) FROM daily_bar").fetchone() == (1,)
        assert source.client.stock_adjust_factor.call_args.kwargs["symbol"] == symbols[1]
        ths.assert_not_called()
        sid = db.execute("SELECT security_id FROM security").fetchone()[0]
        assert db.execute("SELECT count(*) FROM security").fetchone() == (1,)
        event = source.code_changes()[0]
        later = dict(old=event["new"], new="302133.XSHE", start=after, switch=date(2026,1,1),
                     last_trade=None, first_trade=None)
        apply_changes(db, [later, event])
        assert apply_changes(db, [event, later])["written"] == 0
        assert db.execute("SELECT security_id,symbol FROM security").fetchall() == [(sid, later["new"])]
        rejects(lambda: apply_changes(db, [event, later, event]))
        rejects(lambda: apply_changes(db, [event]))
        assert db.execute("SELECT count(*) FROM security_symbol_history").fetchone() == (3,)
        assert db.execute("SELECT DISTINCT security_id FROM daily_bar").fetchall() == [(sid,)]
    # 历史库曾将两个代码分别建档，同一天存在两份事实时不能自动挑一份。
    with duckdb.connect(":memory:") as db:
        initialize(db)
        items = [security(symbol, source="ftshare") for symbol in symbols]
        write_batch(db, "security", items)
        write_batch(db, "factors", [
            dict(security_id=item["security_id"], ex_date=before, cumulative_factor=i, source="ftshare")
            for i, item in enumerate(items, 1)])
        rejects(lambda: apply_changes(db, [event]))
        assert db.execute("SELECT count(*) FROM security").fetchone() == (2,)
        assert db.execute("SELECT count(DISTINCT security_id) FROM adjustment_factor").fetchone() == (2,)
        db.execute("UPDATE adjustment_factor SET ex_date=? WHERE cumulative_factor=2", [after])
        assert apply_changes(db, [event])["written"] == 1
        assert db.execute("SELECT count(*), count(DISTINCT security_id) FROM adjustment_factor").fetchone() == (2, 1)



def check_ftshare_batches():
    """批量日线及因子使用真实字段，保留累计尺度并拒绝错误日期／空值。"""
    source = FTShare.__new__(FTShare)
    source.client = Mock()
    source._names = {}
    source.client.namechange.return_value = []
    stock = security("000001.SZ", source="ftshare")
    other = security("600000.SH", source="ftshare")
    source.client.index_description_all.return_value = [dict(symbol="h50009.SH"), dict(symbol="000300.SH", full_name="沪深300指数")]
    source.client.index_description_list.return_value = [
        dict(index_code="000300", index_name="沪深300指数", index_orig="中证指数")]
    assert [r["symbol"] for r in source.securities(["000300.XSHG"], "index")] == ["000300.XSHG"]
    assert len(source.securities([], "index")) == 1
    d, end = date(2026, 6, 11), date(2026, 6, 15)
    source.client.index_candlesticks.return_value = [
        dict(ts_millis=millis(d), open="10", high="12", low="9", close="11", volume=100, turnover="1100")]
    with duckdb.connect(":memory:") as db, patch("qdata.sync.FTShare", return_value=source), patch(
            "qdata.__main__.HiThink") as ths, patch.object(source, "calendar", return_value=[dict(calendar_date=d, is_open=True)]):
        initialize(db)
        sync(db, "bars", ["000300.SH"], "index", d, d)
        ths.assert_not_called()
        assert source.client.index_candlesticks.call_args.kwargs["symbol"] == "000300.CSI"
        assert db.execute("SELECT symbol, source_codes['ftshare'].symbol FROM security").fetchone() == (
            "000300.XSHG", "000300.CSI")
        index_bar = source.bar_row(source.client.index_candlesticks.return_value[0], {"security_id": "index:000300.XSHG"})
        ths.return_value.batch.return_value = [index_bar | dict(source="hithink", close=Decimal(12))]
        rejects(lambda: write_batch(db, "bars", ths.return_value.batch.return_value))
        with patch("builtins.print") as output:
            check_indices(db, ["000300.SH"], d, d)
            assert "收盘 差异 1 日" in str(output.call_args_list)
        assert db.execute("SELECT source, close FROM daily_bar").fetchone() == ("ftshare", Decimal(11))
    factor = dict(symbol="000001.SZ", trade_date="20260611", ex_adj_factor="169.9760751570", adj_factor="99")
    raw = [factor | dict(trade_date="20260615", ex_adj_factor="175.5693330106"),
           factor | dict(trade_date="20260612", ex_adj_factor="175.5693330106"), factor]
    source.client.stock_adjust_factor.return_value = raw
    rows, _ = source.fetch("factors", [stock["symbol"]], "stock", d, end, metadata=[stock])
    assert [(r["ex_date"], r["cumulative_factor"]) for r in rows] == [
        (d, Decimal("169.9760751570")), (date(2026, 6, 12), Decimal("175.5693330106")),
        (end, Decimal("175.5693330106"))]
    with duckdb.connect(":memory:") as db:
        initialize(db)
        write_batch(db, "factors", rows, [security("000001.SZ", source="ftshare")])
        corrected = source.factor_rows([r | dict(ex_adj_factor="2") for r in raw], d, end)
        write_batch(db, "factors", corrected)
        assert db.execute("SELECT count(*), max(cumulative_factor) FROM adjustment_factor").fetchone() == (3, 2)
    assert all(r["source"] == "ftshare" for r in rows)
    assert source.client.stock_adjust_factor.call_args.kwargs["page_size"] == 2000
    assert source.client.stock_adjust_factor.call_args.kwargs["all_pages"] is True
    for bad in ([factor | dict(ex_adj_factor=None)], [factor | dict(ex_adj_factor="0")],
                [factor | dict(trade_date="20260610")], [factor, factor | dict(ex_adj_factor="1")]):
        rejects(lambda: source.factor_rows(bad, d, end))
    source.client.stock_adjust_factor.return_value = [factor | dict(symbol="600000.SH")]
    rejects(lambda: source.fetch("factors", [stock["symbol"]], "stock", d, end, metadata=[stock]))

    candle = dict(trade_code="000001.SZ", ts_millis=millis(d) + 15 * 3600 * 1000,
                  open="11.32", high="11.39", low="11.25", close="11.30", volume=115622222, turnover="1308133972.1300")
    source.client.stock_candlesticks_daily.return_value = [candle, candle | dict(trade_code="920001.BJ")]
    bars = source.daily("bars", [stock], d)
    assert len(bars) == 1 and bars[0]["volume"] == 115622222 and bars[0]["amount"] == Decimal("1308133972.1300")
    assert bars[0]["trade_date"] == d and source.client.stock_candlesticks_daily.call_args.kwargs["page_size"] == 500
    def yearly(**params):
        return [candle | dict(ts_millis=params["since_ts_millis"] + 15 * 3600 * 1000)]
    source.client.stock_candlesticks.side_effect = yearly
    yearly_rows, _ = source.fetch("bars", [stock["symbol"]], "stock", date(2022, 1, 1), date(2023, 1, 1), metadata=[stock])
    assert len(yearly_rows) == 2 and source.client.stock_candlesticks.call_count == 2
    # 早年空段不能被后续年份的有效记录掩盖；纯休市窗口仍可合法为空。
    def partial_years(**params):
        return [] if params["since_ts_millis"] == millis(date(2022, 1, 1)) else yearly(**params)
    source.client.stock_candlesticks.side_effect = partial_years
    with patch.object(source, "calendar", return_value=[dict(is_open=True)]):
        rejects(lambda: source.fetch("bars", [stock["symbol"]], "stock", date(2022, 1, 1), date(2023, 1, 1), metadata=[stock]))
    with patch.object(source, "calendar", return_value=[dict(is_open=False)]):
        rows, _ = source.fetch("bars", [stock["symbol"]], "stock", date(2022, 1, 1), date(2022, 1, 2), metadata=[stock])
        assert not rows
    source.client.stock_candlesticks_daily.return_value = [candle | dict(ts_millis=millis(end))]
    rejects(lambda: source.daily("bars", [stock], d))
    for field in ("symbol", "ts_code"):
        source.client.stk_limit.return_value = [{field: "000001.SZ", "trade_date": 20260611,
                                                 "up_limit": "12", "down_limit": "10"}]
        limits = source.daily("limits", [stock], d)
        assert limits[0]["limit_up"] == Decimal(12)
        assert source.fetch("limits", [stock["symbol"]], "stock", d, d, metadata=[stock])[0] == limits
    source.client.suspension_list.return_value = [dict(symbol="000001.XSHE", suspension_type="full-day"),
                                                 dict(symbol="600000.SH", suspension_type="intra-day")]
    flags = source.daily("suspensions", [stock, other], d)
    assert [r["is_suspended"] for r in flags] == [True, False]
    source.client.suspension_list.return_value = []
    assert source.daily("suspensions", [stock], d)[0]["is_suspended"] is False
    source.client.suspension_list.return_value = [dict(symbol="000001.SZ", suspension_type="unknown")]
    rejects(lambda: source.daily("suspensions", [stock], d))
    print("通过：FTShare 批量日线、全天停牌、绝对累计因子、逐日更正、分页及错误数据校验")


def check_ftshare_rate_limit():
    """真实HTTP适配器遇到长Retry-After须立即报错，不能静默睡眠。"""
    from http.server import BaseHTTPRequestHandler, HTTPServer
    from threading import Thread
    requests = []
    class Handler(BaseHTTPRequestHandler):
        def do_GET(self):
            requests.append(self.path)
            self.send_response(429)
            self.send_header("Retry-After", "67821")
            self.end_headers()
            self.wfile.write(b'{"code":429,"msg":"anonymous_rate_limited"}')
        def log_message(self, format, *args):
            pass
    server = HTTPServer(("127.0.0.1", 0), Handler)
    thread = Thread(target=server.serve_forever, daemon=True)
    thread.start()
    with patch.dict("os.environ", FTSHARE_API_KEY="local-test-key"):
        source = FTShare()
    source.client.session.trust_env = False  # 本机模拟请求不经过环境代理。
    source.client.base_url = f"http://127.0.0.1:{server.server_port}/"
    source.client.session.mount("http://", source.client.session.get_adapter("https://"))
    try:
        with patch("urllib3.util.retry.time.sleep", side_effect=AssertionError("不能因限流静默等待数小时")):
            try:
                source.rows("eastmoney_stock_valuation", True, trade_date="20220104")
            except RuntimeError as exc:
                assert "429" in str(exc) and "67821" in str(exc)
            else:
                raise AssertionError("限流应明确报错")
        assert len(requests) == 1
    finally:
        source.close()
        server.shutdown()
        server.server_close()
        thread.join()
    print("通过：FTShare小时级限流立即报告，不睡眠、不重复请求")

if __name__ == "__main__":
    check_hithink()
    check_ipo_limits()
    check_delisting()
    check_month_boundary()
    check_code_switch()
    check_ftshare_batches()
    check_ftshare_env()
    check_ftshare_rate_limit()
    check_sync()
