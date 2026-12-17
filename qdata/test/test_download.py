"""python -m test.test_download：一键全表流程、批量写入和自动字典检查。"""

from contextlib import chdir
from datetime import date, timedelta
from decimal import Decimal
from tempfile import TemporaryDirectory
from unittest.mock import Mock, patch

import duckdb
import pandas as pd

from qdata.__main__ import main
from qdata.akshare_source import default_mapping, industry_rows
from qdata.common import security
from qdata.download import download_all
from qdata.ftshare_source import FTShareRateLimit
from qdata.store import initialize, write_batch


def check_bulk_decimal():
    """默认1000行抽样漏掉大值时，价格、限价、市值及因子仍须精确写入。"""
    stock = security("000001.XSHE", source="ftshare")
    with duckdb.connect(":memory:") as db:
        initialize(db)
        write_batch(db, "security", [stock])
        cases = [
            ("bars", "daily_bar", "close", "123.0000", "2055.0000"),
            ("limits", "daily_bar", "limit_up", "123.0000", "2055.0000"),
            ("market_cap", "daily_market_cap", "total_market_cap", "123456789012.34", "1325974630656"),
            ("factors", "adjustment_factor", "cumulative_factor", "1.000000000000000000",
             "12345678901234567890.123456789012345678"),
        ]
        for dataset, table, column, normal, large in cases:
            rows = []
            for i in range(4604):
                value = Decimal(large if i == 999 else normal)
                row = dict(security_id=stock["security_id"], source="ftshare")
                dt = date(2000, 1, 1) + timedelta(days=i)
                if dataset == "factors":
                    row.update(ex_date=dt, cumulative_factor=value)
                else:
                    row["trade_date"] = dt
                    if dataset == "bars":
                        row.update(source="hithink", open=value, high=value, low=value, close=value, amount=None)
                    elif dataset == "limits":
                        row.pop("source")
                        row.update(has_price_limit=True, limit_up=value, limit_down=Decimal("1.0000"),
                                   price_limit_source="ftshare")
                    else:
                        row.update(total_market_cap=value)
                rows.append(row)
            db.execute("SET pandas_analyze_sample=1000")
            assert write_batch(db, dataset, rows)["written"] == 4604
            assert db.execute(f"SELECT max({column}) FROM {table}").fetchall() == [(Decimal(large),)]
    print("通过：4604行批量价格、限价、万亿市值及38位因子不受默认抽样截断且保持精度")


def check_download():
    d = date(2026, 6, 23)
    stock = security("000001.SZ", source="ftshare") | dict(listed_date=date(1991, 4, 3), delisted_date=None)
    index = security("000300.SH", "index", "ftshare")
    future = security("001999.SZ", source="ftshare") | dict(listed_date=d + timedelta(days=1))
    retired = security("000002.SZ", source="ftshare") | dict(delisted_date=d)
    sid = stock["security_id"]
    bar = dict(security_id=sid, trade_date=d, open=Decimal(10), high=Decimal(12), low=Decimal(9),
               close=Decimal(11), volume=100, amount=Decimal(1100), source="ftshare")
    limit = dict(security_id=sid, trade_date=d, has_price_limit=True,
                 limit_up=Decimal(12), limit_down=Decimal(9), price_limit_source="ftshare")
    cap = dict(security_id=sid, trade_date=d, total_market_cap=Decimal(1000000), source="ftshare")
    factor = dict(security_id=sid, ex_date=d, cumulative_factor=Decimal("141.3837580918"), source="ftshare")
    state = dict(security_id=sid, effective_date=d, valid_to=d + timedelta(days=1), risk_status="normal",
                 name="平安银行", source="ftshare")
    industry = dict(security_id=sid, scheme="shenwan", scheme_version="2021", effective_date=d,
                    valid_to=d + timedelta(days=1), level1_code="480000", level2_code="480300", source="akshare")

    ft, ak = Mock(), Mock()
    ft.code_changes.return_value = [dict(old="000009.XSHE", new=stock["symbol"], start=date(1991,4,3),
                                         switch=date(2000,1,1), last_trade=None, first_trade=None)]
    ft.securities.side_effect = lambda symbols, kind: [stock, future, retired] if kind == "stock" else [index]
    def fetch_ft(dataset, symbols, kind, start, end, **options):
        if dataset == "calendar":
            return [dict(market=m, calendar_date=d, is_open=True, source="ftshare") for m in ("XSHG", "XSHE")], []
        if dataset == "bars" and kind == "index":
            return ([index_rows[0] | dict(trade_date=start + timedelta(days=i)) for i in range((end-start).days+1)]
                    if symbols == [index["symbol"]] else []), []
        raise AssertionError(dataset)
    index_rows = [dict(security_id=index["security_id"], trade_date=d, open=Decimal(3000),
                                   high=Decimal(3100), low=Decimal(2900), close=Decimal(3050),
                                   volume=200, amount=Decimal(610000), source="ftshare")]
    ft.fetch.side_effect = fetch_ft
    daily_rows = dict(bars=[bar], limits=[limit], market_cap=[cap], factors=[factor],
                      suspensions=[dict(security_id=sid, trade_date=d, is_suspended=False, suspension_source="ftshare")])
    ft.daily.side_effect = lambda dataset, metadata, day: daily_rows[dataset]
    ft.status.return_value = [state]
    ak.fetch.return_value = [industry], []
    clients = dict(FTShare=lambda: ft, AKShare=lambda: ak)

    with duckdb.connect(":memory:") as db, patch.multiple("qdata.download", **clients):
        initialize(db)
        summary = download_all(db, d, d, report=lambda message: None)
        assert dict(db.execute("SELECT instrument_type || ':' || symbol,daily_bar.source FROM daily_bar JOIN security USING(security_id)").fetchall()) == {
            sid: "ftshare", index["security_id"]: "ftshare"}
        assert summary["bars"] == 2 and summary["industry"] == 1
        assert summary["suspensions"] == 1 and summary["factors"] == 1
        assert db.execute("SELECT cumulative_factor,source FROM adjustment_factor").fetchone() == (
            Decimal("141.3837580918"), "ftshare")
        for table, count in dict(security=2, trade_calendar=2, daily_bar=2, adjustment_factor=1,
                                 security_status=1, daily_market_cap=1, industry_membership=1).items():
            assert db.execute(f"SELECT count(*) FROM {table}").fetchone() == (count,)
        assert db.execute("SELECT close,limit_up,is_suspended FROM daily_bar WHERE security_id=(SELECT security_id FROM security WHERE instrument_type || ':' || symbol=?)", [sid]).fetchone() == (
            Decimal(11), Decimal(12), False)
        download_all(db, d, d, report=lambda message: None)
        assert db.execute("SELECT count(*) FROM daily_bar").fetchone() == (2,)

        # 一个数据集失败，其他数据仍保存；最后必须非零失败，而非声称全部完成。
        def partial_failure(dataset, metadata, day):
            if dataset in ("limits", "market_cap"):
                raise RuntimeError("模拟额度不足")
            return daily_rows[dataset]
        ft.daily.side_effect = partial_failure
        messages = []
        try:
            download_all(db, d, d, report=messages.append)
        except RuntimeError as exc:
            assert "2 项失败" in str(exc)
        else:
            raise AssertionError("部分失败必须报告全表同步未完成")
        assert any("模拟额度不足" in m for m in messages)
        assert db.execute("SELECT count(*) FROM daily_bar").fetchone() == (2,)

        # 限额是整轮阻塞，停止后续请求，避免遍历千日反复撞限额。
        previous_industry_calls = ak.fetch.call_count
        ft.daily.reset_mock()
        ft.daily.side_effect = FTShareRateLimit("模拟FTShare限额")
        try:
            download_all(db, d, d, report=lambda message: None)
        except FTShareRateLimit:
            pass
        else:
            raise AssertionError("限额必须停止本轮同步")
        assert ft.daily.call_count == 1 and ak.fetch.call_count == previous_industry_calls

    # 日线重试耗尽时，跳过依赖日线的限价，独立的市值仍须入库。
    ft.daily.reset_mock()
    def bars_failure(dataset, metadata, day):
        if dataset == "bars":
            raise RuntimeError("日线失败")
        return daily_rows[dataset]
    ft.daily.side_effect = bars_failure
    with duckdb.connect(":memory:") as db, patch.multiple("qdata.download", **clients):
        initialize(db)
        messages = []
        try:
            download_all(db, d, d, report=messages.append)
        except RuntimeError as exc:
            assert "1 项失败" in str(exc), str(exc)
        else:
            raise AssertionError("日线失败必须汇总报错")
        assert [call.args[0] for call in ft.daily.call_args_list] == ["bars", "suspensions", "market_cap", "factors"]
        assert db.execute("SELECT is_suspended FROM daily_suspension").fetchone() == (False,)
        assert db.execute("SELECT count(*) FROM daily_bar WHERE security_id=(SELECT security_id FROM security WHERE instrument_type || ':' || symbol=?)", [sid]).fetchone() == (0,)
        write_batch(db, "bars", [bar])
        assert db.execute("SELECT is_suspended FROM daily_bar WHERE security_id=(SELECT security_id FROM security WHERE instrument_type || ':' || symbol=?)", [sid]).fetchone() == (False,)
        assert any("跳过" in m and "limits" in m and "日线" in m for m in messages)
        assert db.execute("SELECT count(*) FROM daily_market_cap").fetchone() == (1,)

    # 跨日批量因子保存全部观测，不能每天重设为1或漏掉新因子。
    trading = [d + timedelta(days=i) for i in range(3)]
    def fetch_three(dataset, *args, **options):
        if dataset == "calendar":
            return [dict(market=m, calendar_date=day, is_open=True, source="ftshare")
                    for day in trading for m in ("XSHG", "XSHE")], []
        return fetch_ft(dataset, *args, **options)
    ft.fetch.side_effect = fetch_three
    def daily_three(dataset, metadata, day):
        rows = daily_rows[dataset]
        if dataset == "bars":
            from qdata.rules import active
            return [bar | dict(trade_date=day, security_id=r["security_id"]) for r in metadata if active(r,day,day)]
        if dataset == "factors":
            return [factor | dict(ex_date=day, cumulative_factor=factor["cumulative_factor"] + int(day == trading[-1]))]
        return [r | dict(trade_date=day) for r in rows]
    ft.daily.side_effect = daily_three
    with duckdb.connect(":memory:") as db, patch.multiple("qdata.download", **clients):
        initialize(db)
        summary = download_all(db, d, trading[-1], report=lambda message: None)
        assert summary["factors"] == 3
        assert summary["bars"] == 8
        assert db.execute("SELECT count(*) FROM daily_bar WHERE security_id=(SELECT security_id FROM security WHERE instrument_type || ':' || symbol=?) AND source='ftshare'",
                          [future["security_id"]]).fetchone() == (2,)
        assert len(next(call.args[1] for call in reversed(ft.daily.call_args_list)
                        if call.args[0] == "limits")) == 2
        assert db.execute("SELECT ex_date,cumulative_factor FROM adjustment_factor ORDER BY ex_date").fetchall() == [
            (d, factor["cumulative_factor"]), (trading[1], factor["cumulative_factor"]), (trading[-1], factor["cumulative_factor"] + 1)]

    # 指数只应检查上市至退市前的交易日。
    from qdata.sync import index_bars
    with duckdb.connect(":memory:") as db:
        initialize(db)
        failures = []
        short = index | dict(listed_date=trading[1], delisted_date=trading[2])
        assert index_bars(db, ft, [short], trading, failures=failures) == 1
        assert not failures and ft.fetch.call_args.args[3:5] == (trading[1], trading[1])

    # FTShare 指数空响应必须报告未完成。
    extra = security("000985.SH", "index", "ftshare")
    ft.securities.side_effect = lambda symbols, kind: [stock] if kind == "stock" else [index, extra]
    with duckdb.connect(":memory:") as db, patch.multiple("qdata.download", **clients):
        initialize(db)
        try:
            download_all(db, d, trading[-1], report=lambda message: None)
        except RuntimeError as exc:
            assert "1 项失败" in str(exc) and "000985.XSHG" in str(exc) and "指数日线为空" in str(exc)
        else:
            raise AssertionError("指数历史空响应不能宣称全部完成")
        assert db.execute("SELECT DISTINCT instrument_type || ':' || symbol FROM daily_bar JOIN security USING(security_id) WHERE instrument_type='index'").fetchall() == [
            (index["security_id"],)]
        assert all(call.args[0] == "industry" for call in ak.fetch.call_args_list)

    dictionary = pd.DataFrame([
        {"行业代码": "480000", "一级行业名称": "银行", "二级行业名称": None, "三级行业名称": None},
        {"行业代码": "480300", "一级行业名称": "银行", "二级行业名称": "股份制银行Ⅱ", "三级行业名称": None},
        {"行业代码": "480301", "一级行业名称": "银行", "二级行业名称": "股份制银行Ⅱ", "三级行业名称": "股份制银行Ⅲ"},
    ])
    with TemporaryDirectory() as folder, patch("pandas.read_excel", return_value=dictionary), patch("requests.get") as get:
        get.return_value.content = b"test-excel"
        mapping = default_mapping(folder)
        again = default_mapping(folder)
        get.assert_called_once()
        assert mapping == again and mapping["480301"]["level1_code"] == "480000" and mapping["480301"]["level2_code"] == "480300"
        rows, _ = industry_rows([dict(symbol="000001", industry_code="480301", start_date="20210730")],
                                mapping, [stock["symbol"]], date(2022, 1, 1), d)
        assert rows[0]["scheme_version"] == "2021" and rows[0]["level1_code"] == "480000"
    with TemporaryDirectory() as folder, chdir(folder), patch("qdata.__main__.download_all") as all_tables:
        with patch("sys.argv", ["qdata", "sync", "all", "--db", ".data/qdata.duckdb", "--start", "20220101", "--end", "20260926"]):
            main()
        assert all_tables.call_args.args[1:] == (date(2022, 1, 1), date(2026, 9, 26))
        with patch("qdata.__main__.sync", return_value=dict(fetched=1, written=1)) as sync:
            with patch("sys.argv", ["qdata", "sync", "factors", "--db", ".data/qdata.duckdb", "--symbols", "000001.SZ",
                                    "--start", "20260623", "--end", "20260623"]):
                main()
            assert sync.call_args.args[1:4] == ("factors", ["000001.SZ"], "stock")
        with duckdb.connect(".data/qdata.duckdb") as db:
            assert len(db.execute("SELECT * FROM duckdb_tables()").fetchall()) == 9
    print("通过：日期范围一键同步9表、证券范围、重复运行、失败汇总、批量回滚与自动行业字典")


if __name__ == "__main__":
    check_bulk_decimal()
    check_download()
