"""训练产物的写入、加载和一致性检查。"""

import json
import platform
from importlib.metadata import version
from pathlib import Path
from typing import Any

from .config import FORMAT_VERSION, HORIZON, MakerConfig
from .data import (
    digest, factor_ids_by_name, factor_versions, read_manifest, verify_dataset_snapshot,
)


def write_json(path: str | Path, value: Any) -> None:
    Path(path).write_text(json.dumps(value, indent=2, ensure_ascii=False, allow_nan=False))


def _manifest_config(config: MakerConfig, params: dict[str, Any]) -> dict[str, Any]:
    dataset, training = config.dataset, config.training
    return {
        "dataset": {
            "snapshot_dir": str(dataset.snapshot_dir),
            "cache_dir": str(dataset.cache_dir),
            "factors": list(dataset.factors),
        },
        "training": {
            "output_dir": str(training.output_dir),
            "test_start": training.test_start,
            "test_end": training.test_end,
            "train_months": training.train_months,
            "valid_months": training.valid_months,
            "test_months": training.test_months,
            "num_boost_round": training.num_boost_round,
            "early_stopping_rounds": training.early_stopping_rounds,
            "num_threads": training.num_threads,
        },
        "lightgbm": params,
    }


def write_run_manifest(
    config: MakerConfig,
    dataset_manifest: dict[str, Any],
    folds: list[dict[str, Any]],
    params: dict[str, Any],
) -> None:
    output = config.training.output_dir
    manifest = {
        "format_version": FORMAT_VERSION,
        "horizon": HORIZON,
        "features": dataset_manifest["features"],
        "folds": folds,
        "factor_ids": factor_ids_by_name(dataset_manifest["factor_metadata"]),
        "factor_versions": factor_versions(dataset_manifest),
        "dataset_manifest_sha256": digest(config.dataset.cache_dir / "manifest.json"),
        "snapshot_hashes": dataset_manifest["snapshot_hashes"],
        "config": _manifest_config(config, params),
        "versions": {
            "python": platform.python_version(),
            **{
                name: version(name)
                for name in ["lightgbm", "pandas", "numpy", "pyarrow", "duckdb"]
            },
        },
        "score_hashes": {
            name: digest(output / name)
            for name in ["scores.csv", "baseline_scores.csv"]
        },
    }
    write_json(output / "manifest.json", manifest)


def load_run_manifest(directory: Path) -> dict[str, Any]:
    run = read_manifest(directory)
    if run["format_version"] != FORMAT_VERSION or run["horizon"] != HORIZON:
        raise ValueError("unsupported saved training run")
    return run


def backtest_scores_path(config: MakerConfig, scores: Path | None) -> Path:
    dataset = verify_dataset_snapshot(config.dataset)
    directory = config.training.output_dir
    path = (scores or directory / "scores.csv").resolve()
    for name in ("scores.csv", "baseline_scores.csv"):
        if path == (directory / name).resolve():
            run = load_run_manifest(directory)
            if run["snapshot_hashes"] != dataset["snapshot_hashes"]:
                raise ValueError("backtest snapshot differs from training snapshot")
            if digest(path) != run["score_hashes"][name]:
                raise ValueError(f"score file changed since training: {name}")
            break
    return path


def verify_prediction_inputs(run: dict, dataset: dict) -> None:
    if run["features"] != dataset["features"]:
        raise ValueError("prediction features/order differ from model")
    if run["factor_ids"] != factor_ids_by_name(dataset["factor_metadata"]):
        raise ValueError("prediction factor IDs differ from training data")

    if factor_versions(run) != factor_versions(dataset):
        raise ValueError("prediction factor versions differ from training data; use matching factors or retrain")


def save_model(model, directory: Path, fold_id: str) -> dict[str, str]:
    path = directory / f"model_{fold_id}.txt"
    model.save_model(path)
    return {"model_file": path.name, "model_sha256": digest(path)}


def load_model(run_dir: Path, fold: dict, features: list[str]):
    import lightgbm as lgb

    model_path = run_dir / fold["model_file"]
    if digest(model_path) != fold["model_sha256"]:
        raise ValueError("saved model changed since training")
    model = lgb.Booster(model_file=str(model_path))
    if model.feature_name() != features:
        raise ValueError("saved model feature order differs from manifest")
    return model
