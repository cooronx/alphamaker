import argparse
import subprocess
import sys
from pathlib import Path

from .data import prepare, read_config, read_manifest, verify_snapshot


def main():
    parser = argparse.ArgumentParser(description="LightGBM 多因子选股分数，5 日预测/调仓")
    commands = parser.add_subparsers(dest="command", required=True)
    for name in ["prepare", "train", "predict", "backtest"]:
        command = commands.add_parser(name)
        command.add_argument("--config", required=True, type=Path)
        if name == "predict":
            command.add_argument("--date", help="信号日，默认缓存中的最新交易日")
            command.add_argument("--output", required=True, type=Path)
        if name == "backtest":
            command.add_argument("--scores", type=Path)
            command.add_argument("--output-dir", type=Path)
            command.add_argument("--rust-bin", type=Path, default=Path("target/release/prismalpha"))
    args = parser.parse_args()
    try:
        config = read_config(args.config)
        if args.command == "prepare":
            prepare(config)
        elif args.command == "train":
            from .train import train
            train(config)
        elif args.command == "predict":
            from .train import predict
            print(f"Predicted {predict(config, args.output, args.date)} stocks -> {args.output}")
        else:
            dataset = config["dataset"]
            manifest = read_manifest(dataset["cache_dir"])
            verify_snapshot(dataset["snapshot_dir"], manifest["snapshot_hashes"])
            run_dir = Path(config["training"]["output_dir"])
            subprocess.run([
                str(args.rust_bin.resolve()), "backtest-scores", "--data-dir", dataset["snapshot_dir"],
                "--scores", str((args.scores or run_dir / "scores.csv").resolve()),
                "--output-dir", str((args.output_dir or run_dir / "backtest").resolve()),
                "--horizon", "5",
            ], check=True)
    except Exception as error:
        # 库异常、TOML 解析错误都不输出 traceback，避免连接配置出现在终端。
        message = str(error)
        if "config" in locals():
            try:
                from .data import read_toml
                for section in read_toml(config["dataset"]["database_config"]).values():
                    if isinstance(section, dict) and section.get("pass"):
                        message = message.replace(section["pass"], "<redacted>")
            except (OSError, ValueError):
                pass
        print(f"{type(error).__name__}: {message}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
