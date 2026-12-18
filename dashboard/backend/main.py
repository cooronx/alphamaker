"""Read PrismAlpha's local CSV exports without opening the live databases."""
import csv
import math
from pathlib import Path

from fastapi import FastAPI, HTTPException
from fastapi.middleware.gzip import GZipMiddleware
from fastapi.staticfiles import StaticFiles

ROOT = Path(__file__).resolve().parents[2]
DATA = ROOT / ".data/prismalpha/backtests"
app = FastAPI(title="AlphaMaker")
app.add_middleware(GZipMiddleware, minimum_size=2048, compresslevel=4)


def number(value):
    if not value:
        return None
    n = float(value)
    return n if math.isfinite(n) else None


def rows(path, horizon=None):
    with path.open(encoding="utf-8-sig", newline="") as f:
        for row in csv.DictReader(f):
            if horizon is None or row["horizon"] == str(horizon):
                yield row


def folders(run):
    if (run / "summary.csv").is_file():
        yield run
    else:
        for file in sorted(run.glob("*/summary.csv")):
            if not file.parent.name.isdigit() and not file.parent.is_symlink():
                yield file.parent


def audit(folder):
    file = folder / "data_audit.txt"
    if not file.exists():
        return {}
    return dict(line.split("=", 1) for line in file.read_text().splitlines() if "=" in line)


def name(folder):
    return audit(folder).get("factor", folder.name.split("_")[0]) if folder.parent == DATA else folder.name


@app.get("/api/runs")
def runs():
    result = []
    for run in sorted(DATA.glob("*"), reverse=True):
        if not run.is_dir() or run.is_symlink():
            continue
        factors = []
        for folder in folders(run):
            if not (folder / "portfolio_daily.csv").is_file():
                continue
            factor = name(folder)
            for row in rows(folder / "summary.csv"):
                factors.append(dict(factor=factor, horizon=int(row["horizon"]),
                                    ic=number(row["rank_ic_mean"]), icir=number(row["rank_icir"]),
                                    positive=number(row["rank_ic_positive_ratio"]),
                                    days=int(row["rank_ic_count"])))
        if factors:
            result.append(dict(id=run.name, factors=factors))
    return result


def performance(folder, horizon):
    path = folder / "portfolio_summary.csv"
    result = {}
    if not path.is_file():
        return result
    for row in rows(path, horizon):
        if row["quantile"] not in ("1", "10"):
            continue
        days = int(row["trading_days"])
        values = {key: number(row[key]) for key in
                  ("total_return", "annualized_return", "max_drawdown", "sharpe")}
        for key in ("relative_return", "benchmark_return"):
            value = number(row[key])
            values[key + "_annualized"] = (
                (1 + value) ** (252 / days) - 1
                if days > 0 and value is not None and value >= -1 else None
            )
        turnover = number(row["total_turnover"])
        values["daily_turnover"] = turnover / days if days > 0 and turnover is not None else None
        result["Q" + row["quantile"]] = values
    return result


@app.get("/api/detail")
def detail(run: str, factor: str, horizon: int):
    if not run or Path(run).name != run or run == ".." or (DATA / run).is_symlink():
        raise HTTPException(404, "回测不存在")
    folder = next((p for p in folders(DATA / run) if name(p) == factor), None)
    if folder is None:
        raise HTTPException(404, "因子不存在")
    try:
        ic = [[r["signal_date"], number(r["rank_ic"])] for r in rows(folder / "ic.csv", horizon)]
        if not ic:
            raise HTTPException(404, "该周期没有数据")
        groups = {}
        for r in rows(folder / "portfolio_daily.csv", horizon):
            groups.setdefault("Q" + r["quantile"], []).append(
                [r["date"], number(r["nav"]), number(r["drawdown"]), number(r["turnover"])])
        benchmark = list(rows(folder / "benchmark_daily.csv"))
        returns = {"Q" + r["quantile"]: number(r["mean_return"])
                   for r in rows(folder / "quantile_summary.csv", horizon)}
        return dict(ic=ic, groups=groups, returns=returns, performance=performance(folder, horizon),
                    benchmark=benchmark[0]["benchmark"] if benchmark else "",
                    index=[[r["date"], number(r["nav"])] for r in benchmark])
    except (OSError, ValueError, KeyError, csv.Error) as exc:
        raise HTTPException(422, "回测文件缺失或格式有误") from exc


dist = ROOT / "dashboard/frontend/dist"
if dist.is_dir():
    app.mount("/", StaticFiles(directory=dist, html=True))
