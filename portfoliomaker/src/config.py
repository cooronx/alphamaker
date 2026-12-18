"""训练流程的配置结构；TOML 只在这里解析一次，其他模块使用类型化配置。"""

import re
import tomllib
from dataclasses import dataclass
from datetime import date, datetime
from pathlib import Path
from typing import Any

FORMAT_VERSION = 1
HORIZON = 5
LABEL_LAG = 1


@dataclass(frozen=True)
class DatasetConfig:
    snapshot_dir: Path
    cache_dir: Path
    database_config: Path
    factors: tuple[str, ...]

    def validate(self) -> None:
        if (
            not self.factors
            or len(set(self.factors)) != len(self.factors)
            or any(
                not isinstance(factor, str) or not re.fullmatch(r"[a-z0-9_]+[.][a-z0-9_]+", factor)
                for factor in self.factors
            )
        ):
            raise ValueError("factors must be a nonempty unique list of group.name identifiers")


@dataclass(frozen=True)
class TrainingConfig:
    output_dir: Path
    test_start: str
    test_end: str
    train_months: int = 24
    valid_months: int = 6
    test_months: int = 3
    num_boost_round: int = 1000
    early_stopping_rounds: int = 50
    num_threads: int = 8

    def validate(self) -> None:
        windows = (self.train_months, self.valid_months, self.test_months)
        if any(
            not isinstance(months, int) or isinstance(months, bool) or months <= 0
            for months in windows
        ):
            raise ValueError("window sizes must be positive integer months")

        rounds = (self.num_boost_round, self.early_stopping_rounds, self.num_threads)
        if any(not isinstance(value, int) or value <= 0 for value in rounds):
            raise ValueError(
                "boost rounds, early stopping rounds and threads must be positive integers"
            )


@dataclass(frozen=True)
class MakerConfig:
    dataset: DatasetConfig
    training: TrainingConfig
    lightgbm: dict[str, Any]


def read_toml(path: str | Path) -> dict[str, Any]:
    """读取 TOML；错误信息只保留文件身份，不附带可能含口令的源片段。"""
    path = Path(path)
    try:
        with path.open("rb") as handle:
            return tomllib.load(handle)
    except tomllib.TOMLDecodeError:
        raise ValueError(f"invalid TOML: {path.name}") from None


def read_config(path: str | Path) -> MakerConfig:
    """读取 TOML，并把其中的相对路径解析为相对配置文件的绝对路径。"""
    path = Path(path).resolve()
    raw = read_toml(path)
    dataset_raw = _section(raw, "dataset")
    training_raw = _section(raw, "training")

    factors = dataset_raw.get("factors")
    if not isinstance(factors, list):
        raise ValueError("dataset.factors must be a list of names")

    dataset = DatasetConfig(
        snapshot_dir=_resolve_path(path, dataset_raw, "snapshot_dir", "dataset"),
        cache_dir=_resolve_path(path, dataset_raw, "cache_dir", "dataset"),
        database_config=_resolve_path(path, dataset_raw, "database_config", "dataset"),
        factors=tuple(factors),
    )
    training = TrainingConfig(
        output_dir=_resolve_path(path, training_raw, "output_dir", "training"),
        test_start=_required_string(training_raw, "test_start", "training"),
        test_end=_required_string(training_raw, "test_end", "training"),
        train_months=_integer(training_raw, "train_months", 24),
        valid_months=_integer(training_raw, "valid_months", 6),
        test_months=_integer(training_raw, "test_months", 3),
        num_boost_round=_integer(training_raw, "num_boost_round", 1000),
        early_stopping_rounds=_integer(training_raw, "early_stopping_rounds", 50),
        num_threads=_integer(training_raw, "num_threads", 8),
    )
    lightgbm = raw.get("lightgbm", {})
    if not isinstance(lightgbm, dict):
        raise ValueError("lightgbm must be a TOML table")
    return MakerConfig(dataset=dataset, training=training, lightgbm=lightgbm)


def _section(raw: dict[str, Any], name: str) -> dict[str, Any]:
    value = raw.get(name)
    if not isinstance(value, dict):
        raise ValueError(f"missing [{name}] section")
    return value


def _required_string(section: dict[str, Any], name: str, section_name: str) -> str:
    value = section.get(name)
    if isinstance(value, (date, datetime)):
        return value.isoformat()
    if not isinstance(value, str) or not value.strip():
        raise ValueError(f"missing or invalid {section_name}.{name}")
    return value


def _resolve_path(
    config_path: Path,
    section: dict[str, Any],
    name: str,
    section_name: str,
) -> Path:
    value = _required_string(section, name, section_name)
    return (config_path.parent / value).resolve()


def _integer(section: dict[str, Any], name: str, default: int) -> int:
    return section.get(name, default)
