"""运行 qdata sync all --start 20220101 --end 20260926。"""

import argparse
from datetime import date
from pathlib import Path

import duckdb

from .common import DATA_DIR, day, security
from .download import download_all
from .store import TABLES, initialize, sources_for
from .hithink_source import HiThink
from .sync import sync, validate_range


def batches(symbols):
    for i in range(0, len(symbols), 10):
        yield symbols[i:i + 10]


def check_indices(db, symbols, start, end):
    """对照库内 FTShare 与同花顺日线，只读，按原始精度统计差异。"""
    validate_range(start, end)
    symbols = list(dict.fromkeys(security(s, "index")["symbol"] for s in symbols))
    fields = ("open", "high", "low", "close", "volume", "amount")
    labels = ("开盘", "最高", "最低", "收盘", "成交量", "成交额")
    hithink = HiThink()
    for batch in batches(symbols):
        remote = {}
        for row in hithink.batch(batch, "index", start, end):
            key = row["security_id"], row["trade_date"]
            if key in remote:
                raise ValueError(f"同花顺指数日线重复：{key}")
            remote[key] = tuple(row[f] for f in fields)
        for symbol in batch:
            sid = "index:" + symbol
            local = {d: values for d, *values in db.execute("""
                SELECT trade_date, open, high, low, close, volume, amount FROM daily_bar JOIN security USING(security_id)
                WHERE instrument_type='index' AND symbol=? AND daily_bar.source='ftshare' AND trade_date BETWEEN ? AND ?
            """, [symbol, start, end]).fetchall()}
            other = {d: values for (key, d), values in remote.items() if key == sid}
            common = local.keys() & other.keys()
            print(f"{symbol}：共同 {len(common)} 日，仅本地 FTShare {len(local)-len(common)} 日，"
                  f"仅同花顺 {len(other)-len(common)} 日")
            if not common:
                print("  无重叠数据，无法比较")
                continue
            for i, field in enumerate(labels):
                diff = [d for d in common if local[d][i] != other[d][i]]
                if diff:
                    d = min(diff)
                    print(f"  {field} 差异 {len(diff)} 日，首例 {d}：FTShare {local[d][i]}，同花顺 {other[d][i]}")


def main() -> None:
    parser = argparse.ArgumentParser(description="qdata 本地市场数据库")
    commands = parser.add_subparsers(dest="command", required=True)
    init = commands.add_parser("init", help="创建 DuckDB 文件及数据表")
    init.add_argument("--db", type=Path, default=DATA_DIR / "qdata.duckdb")
    pull = commands.add_parser("sync", help="采集指定数据集并幂等写入 DuckDB")
    pull.add_argument("dataset", choices=["all", "code_changes", *TABLES], help="all 自动同步全部数据表，只需日期范围")
    pull.add_argument("--db", type=Path, default=DATA_DIR / "qdata.duckdb")
    selection = pull.add_mutually_exclusive_group()
    selection.add_argument("--symbols", nargs="+", default=[])
    selection.add_argument("--all", action="store_true", help="使用本地证券主表中的全部同类型证券")
    pull.add_argument("--kind", choices=("stock", "index"), default="stock")
    pull.add_argument("--start", type=day)
    pull.add_argument("--end", type=day)
    check = commands.add_parser("check-index", help="只读对照本地 FTShare 指数与同花顺日线")
    check.add_argument("--db", type=Path, default=DATA_DIR / "qdata.duckdb")
    check.add_argument("--symbols", nargs="+", required=True)
    check.add_argument("--start", type=day, required=True)
    check.add_argument("--end", type=day, required=True)
    args = parser.parse_args()
    if args.command == "sync":
        if args.dataset not in ("security", "code_changes") and (args.start is None or args.end is None):
            parser.error("sync 除 security、code_changes 外必须提供 --start 和 --end")
        if args.dataset == "code_changes" and (args.symbols or args.all or args.kind != "stock" or args.start or args.end):
            parser.error("code_changes 同步完整股票时间线，只接受 --db")
        if args.start and args.end and args.start > args.end:
            parser.error("--start 不能晚于 --end")
    try:
        if args.command == "check-index":
            with duckdb.connect(str(args.db), read_only=True) as connection:
                check_indices(connection, args.symbols, args.start, args.end)
            return
        args.db.parent.mkdir(parents=True, exist_ok=True)
        with duckdb.connect(str(args.db)) as connection:
            initialize(connection)
            if args.command == "sync":
                if args.dataset == "all":
                    if args.symbols or args.all or args.kind != "stock":
                        parser.error("sync all 自动选择证券及来源，只需 --start、--end（可选 --db）")
                    download_all(connection, args.start, args.end, cache=args.db.parent / "qdata-cache",
                                 report=lambda message: print(message, flush=True))
                    return
                symbols = args.symbols
                if args.all:
                    symbols = [r[0] for r in connection.execute(
                        "SELECT symbol FROM security WHERE instrument_type = ? ORDER BY symbol", [args.kind]).fetchall()]
                    if not symbols:
                        raise ValueError("本地证券主表为空，请先同步 security")
                source = " + ".join(sources_for(args.dataset, args.kind))
                counts = sync(connection, args.dataset, symbols, args.kind,
                              args.start or date.today(), args.end or date.today(),
                              all_symbols=args.all)
                print(f"{args.dataset} / {source}：读取 {counts['fetched']}，写入 {counts['written']}；{args.db.resolve()}")
            else:
                print(f"已初始化：{args.db.resolve()}")
    except Exception as exc:
        parser.exit(1, f"qdata：{exc}\n")


if __name__ == "__main__":
    main()
