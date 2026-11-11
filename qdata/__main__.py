"""运行 qdata sync all --start 20220101 --end 20260926。"""

import argparse
from datetime import date
from pathlib import Path

import duckdb

from .common import day
from .download import download_all
from .store import TABLES, initialize
from .sync import sync


def main() -> None:
    parser = argparse.ArgumentParser(description="qdata 本地市场数据库")
    commands = parser.add_subparsers(dest="command", required=True)
    init = commands.add_parser("init", help="创建 DuckDB 文件及 7 张数据表")
    init.add_argument("--db", type=Path, default=Path(".data/qdata.duckdb"))
    pull = commands.add_parser("sync", help="采集指定数据集并幂等写入 DuckDB")
    pull.add_argument("dataset", choices=["all", *TABLES], help="all 自动同步全部7张表，只需日期范围")
    pull.add_argument("--db", type=Path, default=Path(".data/qdata.duckdb"))
    selection = pull.add_mutually_exclusive_group()
    selection.add_argument("--symbols", nargs="+", default=[])
    selection.add_argument("--all", action="store_true", help="使用本地证券主表中的全部同类型证券")
    pull.add_argument("--kind", choices=("stock", "index"), default="stock")
    pull.add_argument("--start", type=day)
    pull.add_argument("--end", type=day)
    pull.add_argument("--industry-map", type=Path, help="可选行业映射 CSV；默认自动下载官方字典")
    args = parser.parse_args()
    if args.command == "sync":
        if args.dataset != "security" and (args.start is None or args.end is None):
            parser.error("sync 除 security 外必须提供 --start 和 --end")
        if args.start and args.end and args.start > args.end:
            parser.error("--start 不能晚于 --end")
    args.db.parent.mkdir(parents=True, exist_ok=True)
    try:
        with duckdb.connect(str(args.db)) as connection:
            initialize(connection)
            if args.command == "sync":
                if args.dataset == "all":
                    if args.symbols or args.all or args.kind != "stock" or args.industry_map:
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
                source = "akshare" if args.dataset == "industry" else "ftshare"
                counts = sync(connection, args.dataset, symbols, args.kind,
                              args.start or date.today(), args.end or date.today(), args.industry_map)
                print(f"{args.dataset} / {source}：读取 {counts['fetched']}，写入 {counts['written']}；{args.db.resolve()}")
            else:
                print(f"已初始化：{args.db.resolve()}")
    except Exception as exc:
        parser.exit(1, f"qdata：{exc}\n")


if __name__ == "__main__":
    main()
