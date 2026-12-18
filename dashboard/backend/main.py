"""Read the latest factor results for each backtest profile."""
import time
from pathlib import Path

import duckdb
from fastapi import FastAPI, HTTPException
from fastapi.middleware.gzip import GZipMiddleware
from fastapi.staticfiles import StaticFiles

ROOT = Path(__file__).resolve().parents[2]
DATA = ROOT / ".data/prismalpha/backtest.duckdb"
app = FastAPI(title="AlphaMaker")
app.add_middleware(GZipMiddleware, minimum_size=2048, compresslevel=4)


def connect():
    # PrismAlpha holds the exclusive lock only while committing a factor.
    for _ in range(40):
        try:
            return duckdb.connect(DATA, read_only=True)
        except duckdb.IOException as exc:
            if "lock" not in str(exc).lower():
                raise HTTPException(503, "无法打开回测库") from exc
            time.sleep(0.1)
    raise HTTPException(503, "回测结果正在写入，请稍后刷新")


@app.get("/api/runs")
def runs():
    if not DATA.is_file():
        return []
    with connect() as db:
        rows = db.execute("""
            SELECT profile_id, industry_neutralization, market_cap_neutralization, benchmark,
                   fee_rate, label_lag, factor_name, horizon, rank_ic_mean, rank_icir,
                   rank_ic_positive_ratio, rank_ic_count, start_date, end_date, updated_at
            FROM backtest_profile JOIN factor_summary USING (profile_id)
            ORDER BY updated_at DESC, factor_name, horizon
        """).fetchall()
    profiles = {}
    for pid, industry, cap, benchmark, fee, lag, factor, h, ic, icir, positive, days, start, end, updated in rows:
        profile = profiles.setdefault(pid, dict(id=str(pid), industry=industry, marketCap=cap,
                                                benchmark=benchmark, fee=fee, lag=lag, factors=[]))
        profile["factors"].append(dict(factor=factor, horizon=h, ic=ic, icir=icir, positive=positive,
                                       days=days, start=start, end=end, updated=updated))
    return list(profiles.values())


@app.get("/api/detail")
def detail(run: int, factor: str, horizon: int):
    with connect() as db:
        meta = db.execute("""
            SELECT factor_id, benchmark, label_lag FROM factor_summary JOIN backtest_profile USING (profile_id)
            WHERE profile_id=? AND factor_name=? AND horizon=?
        """, [run, factor, horizon]).fetchone()
        if not meta:
            raise HTTPException(404, "没有匹配的回测结果")
        factor_id, benchmark, lag = meta
        key = [run, factor_id, horizon]
        summaries = db.execute("""
            SELECT quantile, mean_return, total_return, annualized_return, max_drawdown, sharpe,
                   pow(1 + relative_return, 252.0 / trading_days) - 1,
                   pow(1 + benchmark_return, 252.0 / trading_days) - 1,
                   total_turnover / 2, trading_days
            FROM portfolio_summary WHERE profile_id=? AND factor_id=? AND horizon=? ORDER BY quantile
        """, key).fetchall()
        daily = db.execute("""
            SELECT dt::VARCHAR, rank_ic, nav, turnover, benchmark_nav FROM factor_daily
            WHERE profile_id=? AND factor_id=? AND horizon=? ORDER BY dt
        """, key).fetchall()

        curves = {benchmark: [r[4] for r in daily]}
        if daily and db.execute("SELECT count(*) FROM duckdb_tables() WHERE table_name='benchmark_daily'").fetchone()[0]:
            rows = db.execute("""
                SELECT b.benchmark, list(b.nav ORDER BY b.dt)
                FROM benchmark_daily b JOIN factor_daily f USING (profile_id, dt)
                WHERE profile_id=? AND f.factor_id=? AND f.horizon=? AND b.first_dt=?
                GROUP BY b.benchmark HAVING count(*)=?
            """, [*key, daily[0][0], len(daily)]).fetchall()
            curves.update(rows)

    # Match the engine schedule, including initial entry and zero-fill rebalances.
    rebalances = range(lag, len(daily), horizon)
    performance, returns, groups = {}, {}, {}
    benchmarks = {code: dict(nav=nav, excess={}) for code, nav in curves.items()}
    for q, mean, total, annual, drawdown, sharpe, relative, base, one_way, days in summaries:
        name = f"Q{q}"
        returns[name] = mean
        if q in (1, 10):
            performance[name] = dict(total_return=total, annualized_return=annual, max_drawdown=drawdown,
                                     sharpe=sharpe, relative_return_annualized=relative,
                                     benchmark_return_annualized=base,
                                     daily_turnover=one_way / days,
                                     rebalance_turnover=one_way / len(rebalances) if rebalances else None)
            for code, series in benchmarks.items():
                end = series["nav"][-1]
                series["annual"] = end ** (252 / days) - 1
                series["excess"][name] = ((1 + total) / end) ** (252 / days) - 1 if total is not None else None
        peak = 1.0
        series = []
        for i, (dt, _, nav, trades, _) in enumerate(daily):
            value = nav[q-1]
            peak = max(peak, value)
            series.append([dt, value, value / peak - 1, trades[q-1] / 2 if i in rebalances else None])
        groups[name] = series
    return dict(ic=[[r[0], r[1]] for r in daily], groups=groups, returns=returns,
                performance=performance, benchmarks=benchmarks, benchmark=benchmark, index=[[r[0], r[4]] for r in daily])


dist = ROOT / "dashboard/frontend/dist"
if dist.is_dir():
    app.mount("/", StaticFiles(directory=dist, html=True))
