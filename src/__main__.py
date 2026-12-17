import argparse
import subprocess
import sys
from pathlib import Path

from .config import MakerConfig, read_config, read_toml
from .data import prepare, verify_dataset_snapshot


def redact_secrets(message: str, database_config: Path) -> str:
    """从错误消息中移除配置里的数据库口令。"""
    try:
        config = read_toml(database_config)
    except (OSError, ValueError):
        return message
    for section in config.values():
        if isinstance(section, dict) and section.get("pass"):
            message = message.replace(section["pass"], "<redacted>")
    return message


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
            command.add_argument("--rust-bin", type=Path, default=Path("../prismalpha/target/release/prismalpha"))
    args = parser.parse_args()
    config: MakerConfig | None = None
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
            dataset = config.dataset
            verify_dataset_snapshot(dataset)
            run_dir = config.training.output_dir
            subprocess.run([
                str(args.rust_bin.resolve()), "backtest-scores", "--data-dir", str(dataset.snapshot_dir),
                "--scores", str((args.scores or run_dir / "scores.csv").resolve()),
                "--output-dir", str((args.output_dir or run_dir / "backtest").resolve()),
                "--horizon", "5",
            ], check=True)
    except Exception as error:
        # 库异常、TOML 解析错误都不输出 traceback，避免连接配置出现在终端。
        message = str(error)
        if config is not None:
            message = redact_secrets(message, config.dataset.database_config)
        print(f"{type(error).__name__}: {message}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
