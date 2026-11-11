"""执行 python qdata/test_schema.py，验证真实 DuckDB 建表和约束。"""

from pathlib import Path

import duckdb


def check_schema() -> None:
    sql = Path(__file__).with_name("init.sql").read_text(encoding="utf-8")
    with duckdb.connect(":memory:") as db:
        db.execute(sql)
        db.execute(sql)
        assert {row[0] for row in db.execute("SHOW TABLES").fetchall()} == {
            "security", "trade_calendar", "daily_bar", "adjustment_factor",
            "security_status", "daily_market_cap", "industry_membership",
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
    print(f"通过：7 张表、重复初始化、映射读写、3 种限价状态、{len(invalid)} 项非法数据检查")


if __name__ == "__main__":
    check_schema()
