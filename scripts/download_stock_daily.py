#!/usr/bin/env python3
"""从cquote的日线表导出数据为parquet.

Usage:
    python download_stock_daily.py 2024-01 2024-03 [--out-dir data] [--overwrite]

start_month和end_month是左闭右闭的,格式为YYYY-MM或者YYYYMM.
Connection settings can be overridden with CK_HOST / CK_PORT / CK_USER /
CK_PASSWORD / CK_DATABASE / CK_TABLE / CK_BIN environment variables.
"""

import argparse
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

CH_HOST = os.environ.get("CK_HOST", "192.168.15.20")
CH_PORT = os.environ.get("CK_PORT", "19000")
CH_USER = os.environ.get("CK_USER", "ro_xuqishen")
CH_PASSWORD = os.environ.get("CK_PASSWORD", "QSFRMAtC6fh6QBfWchgv6cNBDphSJEGP")
CH_DATABASE = os.environ.get("CK_DATABASE", "cquote")
CH_TABLE = os.environ.get("CK_TABLE", "stock_daily_distributed")
CH_BIN = os.environ.get("CK_BIN", "clickhouse-client")

MONTH_RE = re.compile(r"^(\d{4})-?(\d{2})$")


def parse_month(value):
    match = MONTH_RE.match(value)
    if not match:
        raise argparse.ArgumentTypeError(f"invalid month {value!r}, expected YYYY-MM or YYYYMM")
    year, month = int(match.group(1)), int(match.group(2))
    if not 1 <= month <= 12:
        raise argparse.ArgumentTypeError(f"invalid month {value!r}, month must be 01-12")
    return year, month


def next_month(year, month):
    return (year + 1, 1) if month == 12 else (year, month + 1)


def iter_months(start, end):
    current = start
    while current <= end:
        yield current
        current = next_month(*current)


def download_month(year, month, out_dir, overwrite):
    out_path = out_dir / f"{CH_TABLE}_{year}{month:02d}.parquet"
    if out_path.exists() and not overwrite:
        print(f"skip {out_path.name} (already exists, use --overwrite to refresh)")
        return out_path

    next_year, next_m = next_month(year, month)
    query = (
        f"SELECT order_book_id AS symbol_id, "
        f"toDate32(`date`) AS date, "
        f"total_turnover AS turnover, "
        f"volume, prev_close, open, high, low, close, limit_up, limit_down, "
        f"num_trades AS trade_count "
        f"FROM {CH_TABLE} "
        f"WHERE `date` >= '{year}-{month:02d}-01' "
        f"AND `date` < '{next_year}-{next_m:02d}-01' "
        f"ORDER BY date, symbol_id "
        f"FORMAT Parquet"
    )
    cmd = [
        CH_BIN,
        "--host", CH_HOST,
        "--port", str(CH_PORT),
        "--user", CH_USER,
        "--database", CH_DATABASE,
        "--query", query,
    ]
    env = {**os.environ, "CLICKHOUSE_PASSWORD": CH_PASSWORD}
    tmp_path = out_path.with_name(out_path.name + ".tmp")

    print(f"downloading {year}-{month:02d} -> {out_path.name}")
    try:
        with tmp_path.open("wb") as fp:
            subprocess.run(cmd, stdout=fp, stderr=sys.stderr, env=env, check=True)
        tmp_path.replace(out_path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise

    size_mib = out_path.stat().st_size / 1024 / 1024
    print(f"  done {out_path.name} ({size_mib:.1f} MiB)")
    return out_path


def main():
    parser = argparse.ArgumentParser(
        description="Download stock_daily_distributed from ClickHouse as monthly parquet files."
    )
    parser.add_argument("start_month", type=parse_month, help="inclusive start month, e.g. 2024-01")
    parser.add_argument("end_month", type=parse_month, help="inclusive end month, e.g. 2024-03")
    parser.add_argument("-o", "--out-dir", default="data", help="output directory (default: data)")
    parser.add_argument("--overwrite", action="store_true", help="re-download months whose file exists")
    args = parser.parse_args()

    if args.start_month > args.end_month:
        parser.error(f"start_month {args.start_month} is after end_month {args.end_month}")
    if shutil.which(CH_BIN) is None:
        parser.error(f"clickhouse-client not found: {CH_BIN!r} (set CK_BIN to its path)")

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)

    months = list(iter_months(args.start_month, args.end_month))
    print(f"downloading {len(months)} month(s) from {CH_HOST}:{CH_PORT} {CH_DATABASE}.{CH_TABLE}")
    for year, month in months:
        download_month(year, month, out_dir, args.overwrite)
    print(f"finished, files in {out_dir.resolve()}")


if __name__ == "__main__":
    main()
