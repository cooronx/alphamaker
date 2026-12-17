"""执行 python -m test.test_schema，验证真实 DuckDB 建表和约束。"""

import duckdb

from qdata.store import initialize


def check_schema() -> None:
    with duckdb.connect(":memory:") as db:
        initialize(db)
        initialize(db)
        assert {row[0] for row in db.execute("SHOW TABLES").fetchall()} == {
            "security", "security_symbol_history", "trade_calendar", "daily_bar", "daily_suspension", "adjustment_factor",
            "security_status", "daily_market_cap", "industry_membership", "reference_adjustment",
        }
        for kind in ("stock", "index"):
            db.execute(
                "INSERT INTO security (security_id, symbol, code, market, instrument_type, source) "
                "VALUES (?, '000001.XSHE', '000001', 'XSHE', ?, 'ftshare')",
                [f"{kind}:000001.XSHE", kind],
            )
        db.execute("""
            UPDATE security SET source_codes = map(
                ['ftshare', 'akshare'],
                [{'symbol': '000001.SZ', 'company_code': '10004085'},
                 {'symbol': '000001.XSHE', 'company_code': NULL}])
            WHERE security_id = 'stock:000001.XSHE'
        """)
        assert db.execute("""
            SELECT source_codes['akshare'].symbol FROM security
            WHERE security_id = 'stock:000001.XSHE'
        """).fetchone() == ("000001.XSHE",)

        bar = """INSERT INTO daily_bar
            (security_id, trade_date, open, high, low, close, volume, amount, source)
            VALUES ('stock:000001.XSHE', '2026-06-23', 10, 12, 9, 11, 100, 1100, 'ftshare')"""
        db.execute(bar)
        # 未知、有限价、明确无限价三种状态均可表达。
        for assignment in (
            "has_price_limit = true, limit_up = 12.1, limit_down = 9.9, price_limit_source = 'ftshare'",
            "has_price_limit = false, limit_up = NULL, limit_down = NULL, price_limit_source = 'ftshare'",
            "has_price_limit = NULL, limit_up = NULL, limit_down = NULL, price_limit_source = NULL",
        ):
            db.execute(f"UPDATE daily_bar SET {assignment}")
        db.execute("""
            INSERT INTO security_status (security_id, effective_date, valid_to, risk_status, source)
            VALUES ('stock:000001.XSHE', '2026-01-01', '2026-02-01', 'star_st', 'ftshare')
        """)
        db.execute("""
            INSERT INTO industry_membership
                (security_id, scheme, scheme_version, effective_date, level1_code, source)
            VALUES ('stock:000001.XSHE', 'shenwan', '2021', '2026-01-01', '801780.SI', 'akshare')
        """)

        invalid = [
            bar,  # 重复主键
            "UPDATE daily_bar SET high = 8",  # 非法 OHLC
            "UPDATE daily_bar SET volume = -1",
            "UPDATE daily_bar SET has_price_limit = true",  # 有限价却缺价格
            "UPDATE daily_bar SET has_price_limit = false",  # 无限价却缺来源
            "UPDATE daily_bar SET limit_up = 12",  # 未知限价状态却带价格
            "UPDATE daily_bar SET has_price_limit = true, limit_up = 9, limit_down = 12, price_limit_source = 'ftshare'",
            "UPDATE daily_bar SET is_suspended = false",  # 已知停牌状态却缺来源
            "UPDATE daily_bar SET security_id = 'index:000001.XSHE', is_suspended = true, suspension_source = 'ftshare'",
            "UPDATE security SET symbol = '000002.XSHE' WHERE instrument_type = 'index'",
            "UPDATE security SET board = 'main' WHERE instrument_type = 'index'",
            "UPDATE security_status SET valid_to = effective_date",
            "UPDATE security_status SET risk_status = NULL",  # 无名称也无风险状态
            "UPDATE industry_membership SET scheme_version = ''",
            "UPDATE industry_membership SET level2_name = '银行'",  # 无二级代码
            "INSERT INTO adjustment_factor (security_id, ex_date, cumulative_factor, source) "
            "VALUES ('stock:000001.XSHE', '2026-01-01', 0, 'ftshare')",
            "INSERT INTO daily_market_cap (security_id, trade_date, total_market_cap, source) "
            "VALUES ('stock:000001.XSHE', '2026-01-01', -1, 'ftshare')",
        ]
        for statement in invalid:
            try:
                db.execute(statement)
            except duckdb.ConstraintException:
                pass
            else:
                raise AssertionError(f"应拒绝非法数据：{statement}")
        assert db.execute("SELECT count(*) FROM daily_bar").fetchone() == (1,)
        # 只在累计值变化时使用事件日参考价。缺口向后传播，补采后自动恢复。
        db.execute("""
            INSERT INTO daily_bar (security_id,trade_date,open,high,low,close,volume,pre_close,source)
            SELECT 'stock:000001.XSHE',d,10,10,10,10,100,p,'hithink'
            FROM (VALUES (DATE '2026-06-24',10), (DATE '2026-06-25',8),
                         (DATE '2026-06-26',NULL), (DATE '2026-06-29',5)) t(d,p);
            INSERT INTO adjustment_factor (security_id,ex_date,cumulative_factor,source)
            SELECT 'stock:000001.XSHE',d,f,'ftshare'
            FROM (VALUES (DATE '2026-06-23',2), (DATE '2026-06-24',2.1), (DATE '2026-06-25',2.1),
                         (DATE '2026-06-26',3), (DATE '2026-06-29',6)) t(d,f);
        """)
        query = "SELECT reference_factor FROM reference_adjustment ORDER BY ex_date"
        assert db.execute(query).fetchall() == [(2,), (2.2,), (2.2,), (None,), (None,)]
        db.execute("UPDATE daily_bar SET pre_close=5 WHERE trade_date='2026-06-26'")
        assert db.execute(query).fetchall() == [(2,), (2.2,), (2.2,), (4.4,), (8.8,)]
        assert db.execute("SELECT max(cumulative_factor) FROM adjustment_factor").fetchone() == (6,)
        db.execute("DROP TABLE security_symbol_history")
        initialize(db)
        stable = db.execute("SELECT security_id FROM security WHERE instrument_type='stock'").fetchone()[0]
        assert stable.startswith("stock:") and stable != "stock:000001.XSHE"
        assert db.execute("SELECT DISTINCT security_id FROM daily_bar").fetchall() == [(stable,)]
        initialize(db)
        assert db.execute("SELECT DISTINCT security_id FROM adjustment_factor").fetchall() == [(stable,)]
        assert db.execute(query).fetchall() == [(2,), (2.2,), (2.2,), (4.4,), (8.8,)]
    print(f"通过：9 张表、参考价复权视图、重复初始化、映射读写、3 种限价状态、{len(invalid)} 项非法数据检查")


if __name__ == "__main__":
    check_schema()
