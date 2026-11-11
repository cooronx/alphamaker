"""python -m qdata.test_sync：离线验证转换、幂等写入、来源边界和事务。"""

from datetime import date
from decimal import Decimal
from unittest.mock import Mock, patch

import duckdb

from .akshare_source import industry_rows
from .common import day, integer, millis, number, security
from .ftshare_source import FTShare
from .store import initialize, write_batch
from .sync import sync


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
                   low=Decimal(9), close=Decimal(11), volume=100, amount=Decimal(1100), source="ftshare")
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
        write_batch(db, "limits", [limits])
        rejects(lambda: write_batch(db, "bars", [bar | {"source": "akshare", "close": Decimal(10)}]))
        write_batch(db, "suspensions", [dict(security_id=sid, trade_date=d, is_suspended=False,
                                             suspension_source="ftshare")])
        assert db.execute("SELECT close,limit_up,is_suspended FROM daily_bar").fetchone() == (Decimal(11), Decimal(12), False)
        write_batch(db, "bars", [bar | {"amount": None}])
        assert db.execute("SELECT amount,limit_down FROM daily_bar").fetchone() == (Decimal(1100), Decimal(9))
        write_batch(db, "limits", [limits | {"has_price_limit": False, "limit_up": None, "limit_down": None}])
        assert db.execute("SELECT has_price_limit,limit_up FROM daily_bar").fetchone() == (False, None)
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

    history = [dict(symbol="000001", industry_code="480101", start_date="20140101", update_time="20140101"),
               dict(symbol="000001", industry_code="480301", start_date="20210101", update_time="20210102")]
    mapping = [dict(industry_code=code, scheme_version=version, valid_from=date.min, valid_to=date.max,
                    level1_code="480000", level2_code=code[:4] + "00")
               for code, version in [("480101", "2014"), ("480301", "2021")]]
    rows, metadata = industry_rows(history, mapping, ["000001.XSHE"], date(2020, 1, 1), date(2022, 1, 1))
    assert len(rows) == 2 and rows[0]["valid_to"] == rows[1]["effective_date"]
    assert rows[0]["scheme_version"] == "2014" and rows[1]["scheme_version"] == "2021"
    rejects(lambda: industry_rows(history, mapping[:1], [], date(2020, 1, 1), date(2022, 1, 1)))

    # 单项命令与全量采集必须走同一写入路径，来源按数据集固定。
    ft_client = Mock(fetch=Mock(return_value=([bar], [ft])))
    ak_client = Mock(fetch=Mock(return_value=(rows, metadata)))
    with duckdb.connect(":memory:") as db, patch("qdata.sync.FTShare", return_value=ft_client), patch(
            "qdata.sync.AKShare", return_value=ak_client):
        initialize(db)
        assert sync(db, "bars", ["sz.000001", "000001.SZ"], "stock", d, d)["written"] == 1
        ft_client.fetch.assert_called_once_with("bars", ["000001.XSHE"], "stock", d, d, industry_map=None)
        ft_client.close.assert_called_once_with()
        assert sync(db, "industry", ["000001.XSHE"], "stock", date(2020, 1, 1), date(2022, 1, 1))["written"] == 2
        ak_client.close.assert_called_once_with()
        assert db.execute("SELECT name,source FROM security").fetchone() == ("平安银行", "ftshare")
        # 删除旧因子适配逻辑后，范围外基准仍须拒绝，不能绕过统一日期检查。
        ft_client.fetch.return_value = ([factor | {"ex_date": date(2020, 1, 1)}], [ft])
        rejects(lambda: sync(db, "factors", ["000001.XSHE"], "stock", d, d))
        assert db.execute("SELECT count(*) FROM adjustment_factor").fetchone() == (0,)

    # FTShare 转换使用真实接口契约；fake 只替代网络，不替代适配器或数据库。
    source = FTShare.__new__(FTShare)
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
        fetch_suspensions.assert_called_once_with(["000001.XSHE"], "stock", d, d)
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
        with chdir(folder), patch("qdata.ftshare_source.__file__", str(package / "ftshare_source.py")):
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
    print("通过：qdata/.env自动加载、工作目录无关、环境变量优先及配置缺省")


def check_ftshare_batches():
    """批量日线及因子使用真实字段，保留累计尺度并拒绝错误日期／空值。"""
    source = FTShare.__new__(FTShare)
    source.client = Mock()
    stock = security("000001.SZ", source="ftshare")
    other = security("600000.SH", source="ftshare")
    source.client.index_description_all.return_value = [dict(symbol="h50009.SH"), dict(symbol="000300.SH")]
    assert [r["symbol"] for r in source.securities(["000300.XSHG"], "index")] == ["000300.XSHG"]
    assert len(source.securities([], "index")) == 1
    d, end = date(2026, 6, 11), date(2026, 6, 15)
    factor = dict(symbol="000001.SZ", trade_date="20260611", ex_adj_factor="169.9760751570", adj_factor="99")
    raw = [factor | dict(trade_date="20260615", ex_adj_factor="175.5693330106"),
           factor | dict(trade_date="20260612", ex_adj_factor="175.5693330106"), factor]
    source.client.stock_adjust_factor.return_value = raw
    rows, _ = source.fetch("factors", [stock["symbol"]], "stock", d, end, metadata=[stock])
    assert [(r["ex_date"], r["cumulative_factor"]) for r in rows] == [
        (d, Decimal("169.9760751570")), (date(2026, 6, 12), Decimal("175.5693330106"))]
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
    source.client.suspension_list.return_value = [dict(symbol="000001.XSHE", suspension_type="full-day"),
                                                 dict(symbol="600000.SH", suspension_type="intra-day")]
    flags = source.daily("suspensions", [stock, other], d)
    assert [r["is_suspended"] for r in flags] == [True, False]
    source.client.suspension_list.return_value = []
    assert source.daily("suspensions", [stock], d)[0]["is_suspended"] is False
    source.client.suspension_list.return_value = [dict(symbol="000001.SZ", suspension_type="unknown")]
    rejects(lambda: source.daily("suspensions", [stock], d))
    print("通过：FTShare 批量日线、全天停牌、绝对累计因子、压缩变化日、分页及错误数据校验")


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
    source = FTShare()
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
    check_ftshare_batches()
    check_ftshare_env()
    check_ftshare_rate_limit()
    check_sync()
