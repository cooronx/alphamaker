"""按交易日期滚动训练；收益标签跨越下一段边界的样本必须剔除。"""

import json
import platform
from dataclasses import dataclass
from importlib.metadata import version
from pathlib import Path
from typing import Any, Iterator, Sequence

import lightgbm as lgb
import numpy as np
import pandas as pd

from .config import FORMAT_VERSION, HORIZON, MakerConfig, TrainingConfig
from .data import (
    KEYS,
    digest,
    factor_ids_by_name,
    factor_versions,
    load_verified_dataset,
    read_manifest,
)
from .evaluate import baseline_directions, baseline_scores, daily_ic, ic_summary

DEFAULT_LGBM_PARAMS: dict[str, Any] = {
    "learning_rate": 0.03,
    "num_leaves": 31,
    "min_data_in_leaf": 200,
    "feature_fraction": 0.8,
    "bagging_fraction": 0.8,
    "bagging_freq": 1,
    "lambda_l2": 10.0,
    "max_bin": 63,
    "verbosity": -1,
    "seed": 42,
    "deterministic": True,
    "force_col_wise": True,
}


def write_json(path: str | Path, value: Any) -> None:
    Path(path).write_text(json.dumps(value, indent=2, ensure_ascii=False, allow_nan=False))


def purged_samples(
    frame: pd.DataFrame,
    start: pd.Timestamp,
    stop: pd.Timestamp,
    features: Sequence[str],
) -> pd.DataFrame:
    """取标签退出日早于 stop 的样本，并按信号日截面计算未来收益排名。"""
    # 先按有标签的完整截面排名，再排除全因子缺失样本，不用特征覆盖决定标签秩。
    sample = frame.loc[
        (frame.signal_date >= start)
        & (frame.signal_date < stop)
        & (frame.exit_date < stop)
        & frame.future_return.notna()
    ].copy()
    groups = sample.groupby("signal_date").future_return
    sample["target"] = groups.rank(method="average", pct=True) - 0.5
    enough = groups.transform("count") >= 2
    return sample.loc[enough & sample[list(features)].notna().any(axis=1)]


def date_weights(frame: pd.DataFrame) -> pd.Series:
    """每个信号日总权重相同，日内样本均分该日权重。"""
    counts = frame.groupby("signal_date").signal_date.transform("size")
    return len(frame) / frame.signal_date.nunique() / counts


def has_any_feature(frame: pd.DataFrame, features: Sequence[str]) -> pd.Series:
    """标记至少有一个有效因子值的样本。"""
    return frame[list(features)].notna().any(axis=1)


def build_lgbm_params(config: MakerConfig) -> dict[str, Any]:
    """合并默认参数、配置覆盖和运行期强制参数；后者优先级最高。"""
    return {
        **DEFAULT_LGBM_PARAMS,
        **config.lightgbm,
        "objective": "regression",
        "metric": "l2",
        "num_threads": config.training.num_threads,
    }


@dataclass(frozen=True)
class FoldBounds:
    train_start: pd.Timestamp
    validation_start: pd.Timestamp
    prediction_start: pd.Timestamp
    prediction_stop: pd.Timestamp

    @property
    def fold_id(self) -> str:
        return self.prediction_start.strftime("%Y%m%d")


@dataclass(frozen=True)
class FoldResult:
    predictions: pd.DataFrame
    importance: pd.DataFrame
    record: dict[str, Any]


def iter_fold_bounds(
    frame: pd.DataFrame,
    options: TrainingConfig,
    start: pd.Timestamp,
    end: pd.Timestamp,
) -> Iterator[FoldBounds]:
    """按测试窗口向前滚动，生成每折的训练、验证和预测区间。"""
    first_signal_date = frame.signal_date.min()
    current = start
    while current <= end:
        stop = min(
            current + pd.DateOffset(months=options.test_months),
            end + pd.Timedelta(days=1),
        )
        validation_start = current - pd.DateOffset(months=options.valid_months)
        train_start = validation_start - pd.DateOffset(months=options.train_months)
        if first_signal_date.to_period("M") > train_start.to_period("M"):
            raise ValueError(
                f"insufficient history for fold {current.date()}; "
                f"need data from {train_start.date()}"
            )
        yield FoldBounds(train_start, validation_start, current, stop)
        current = stop


def _train_fold(
    frame: pd.DataFrame,
    features: list[str],
    bounds: FoldBounds,
    params: dict[str, Any],
    output: Path,
    options: TrainingConfig,
) -> FoldResult:
    training = purged_samples(frame, bounds.train_start, bounds.validation_start, features)
    validation = purged_samples(frame, bounds.validation_start, bounds.prediction_start, features)
    prediction = frame.loc[
        (frame.signal_date >= bounds.prediction_start)
        & (frame.signal_date < bounds.prediction_stop)
    ].copy()
    if (
        training.signal_date.nunique() < 2
        or validation.signal_date.nunique() < 2
        or prediction.empty
    ):
        raise ValueError(
            f"insufficient training/validation/test samples for {bounds.prediction_start.date()}"
        )

    fold_id = bounds.fold_id
    print(
        f"[train] {fold_id}: train={len(training):,}, "
        f"valid={len(validation):,}, predict={len(prediction):,}",
        flush=True,
    )
    model = lgb.train(
        params,
        lgb.Dataset(
            training[features],
            label=training["target"],
            weight=date_weights(training),
        ),
        num_boost_round=options.num_boost_round,
        valid_sets=[
            lgb.Dataset(
                validation[features],
                label=validation["target"],
                weight=date_weights(validation),
            )
        ],
        callbacks=[lgb.early_stopping(options.early_stopping_rounds, verbose=False)],
    )

    usable = has_any_feature(prediction, features)
    if set(prediction.loc[usable, "signal_date"]) != set(prediction.signal_date):
        raise ValueError(f"an entire test date has no factor coverage: {fold_id}")
    prediction["score"] = np.nan
    prediction.loc[usable, "score"] = model.predict(
        prediction.loc[usable, features],
        num_threads=options.num_threads,
    )

    directions = baseline_directions(training, features)
    prediction["baseline_score"] = baseline_scores(prediction, directions)
    prediction["model_id"] = fold_id

    model_file = f"model_{fold_id}.txt"
    model.save_model(output / model_file)
    importance = pd.DataFrame(
        {
            "model_id": fold_id,
            "factor": features,
            "gain": model.feature_importance(importance_type="gain"),
            "split": model.feature_importance(importance_type="split"),
        }
    )
    validation_scores = model.predict(
        validation[features],
        num_threads=options.num_threads,
    )
    record = {
        "model_id": fold_id,
        "model_file": model_file,
        "model_sha256": digest(output / model_file),
        "train_start": str(bounds.train_start.date()),
        "validation_start": str(bounds.validation_start.date()),
        "prediction_start": str(bounds.prediction_start.date()),
        "prediction_stop_exclusive": str(bounds.prediction_stop.date()),
        "train_exit_max": str(training.exit_date.max().date()),
        "validation_exit_max": str(validation.exit_date.max().date()),
        "train_rows": len(training),
        "validation_rows": len(validation),
        "test_rows": len(prediction),
        "best_iteration": model.best_iteration,
        "baseline_directions": directions,
        "validation": ic_summary(
            daily_ic(validation.assign(score=validation_scores))
        ),
    }
    return FoldResult(prediction, importance, record)


def _write_score_outputs(
    predicted: pd.DataFrame,
    output: Path,
) -> dict[str, Any]:
    summaries = {}
    for score, name in [("score", "model"), ("baseline_score", "baseline")]:
        scored = (
            predicted[KEYS + [score, "model_id"]]
            .rename(columns={score: "score"})
            .dropna(subset="score")
        )
        scored.to_csv(
            output / ("scores.csv" if name == "model" else "baseline_scores.csv"),
            index=False,
            date_format="%Y-%m-%d",
        )
        daily = daily_ic(predicted, score)
        daily.to_csv(
            output / f"{name}_daily_ic.csv",
            index=False,
            date_format="%Y-%m-%d",
        )
        summaries[name] = {
            "overall": ic_summary(daily),
            "yearly": {
                str(year): ic_summary(group)
                for year, group in daily.groupby(daily.signal_date.dt.year)
            },
        }
    return summaries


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


def _build_run_manifest(
    config: MakerConfig,
    dataset_manifest: dict[str, Any],
    features: list[str],
    folds: list[dict[str, Any]],
    params: dict[str, Any],
    output: Path,
) -> dict[str, Any]:
    return {
        "format_version": FORMAT_VERSION,
        "horizon": HORIZON,
        "features": features,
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


def train(config: MakerConfig) -> dict[str, Any]:
    """滚动训练并写出模型、分数、指标和完整 manifest。"""
    config.dataset.validate()
    options = config.training
    options.validate()
    output = options.output_dir
    if output.exists():
        raise ValueError(f"run directory already exists: {output}")

    frame, manifest = load_verified_dataset(config.dataset)
    features = manifest["features"]
    if features != list(config.dataset.factors):
        raise ValueError("configured factors/order differ from prepared dataset")

    start = pd.Timestamp(options.test_start)
    end = pd.Timestamp(options.test_end)
    if pd.isna(start) or pd.isna(end) or start > end or start > frame.signal_date.max():
        raise ValueError("invalid/empty test period")
    if end > pd.Timestamp(manifest["signal_end"]):
        raise ValueError("test period extends past the prepared data")

    params = build_lgbm_params(config)
    output.mkdir(parents=True)
    predictions, importances, folds = [], [], []
    for bounds in iter_fold_bounds(frame, options, start, end):
        result = _train_fold(frame, features, bounds, params, output, options)
        predictions.append(result.predictions)
        importances.append(result.importance)
        folds.append(result.record)

    predicted = pd.concat(predictions, ignore_index=True).sort_values(KEYS)
    summaries = _write_score_outputs(predicted, output)
    pd.concat(importances, ignore_index=True).to_csv(
        output / "feature_importance.csv",
        index=False,
    )
    predicted[KEYS + ["future_return", "score", "baseline_score", "model_id"]].to_parquet(
        output / "oos.parquet",
        index=False,
    )
    write_json(output / "metrics.json", summaries)
    write_json(
        output / "manifest.json",
        _build_run_manifest(config, manifest, features, folds, params, output),
    )
    print(json.dumps(summaries["model"]["overall"], ensure_ascii=False), flush=True)
    return summaries


def predict(config: MakerConfig, output: str | Path, date=None) -> int:
    """用指定日期之前最近一折模型给缓存中的股票打分。"""
    config.dataset.validate()
    run_dir = config.training.output_dir
    run = read_manifest(run_dir)
    frame, dataset = load_verified_dataset(config.dataset)
    if run["format_version"] != FORMAT_VERSION or run["horizon"] != HORIZON:
        raise ValueError("unsupported saved training run")
    if run["features"] != dataset["features"]:
        raise ValueError("prediction features/order differ from model")
    if run["factor_ids"] != factor_ids_by_name(dataset["factor_metadata"]):
        raise ValueError("prediction factor IDs differ from training data")

    if factor_versions(run) != factor_versions(dataset):
        raise ValueError("prediction factor versions differ from training data; use matching factors or retrain")

    date = frame.signal_date.max() if date is None else pd.Timestamp(date)
    available = sorted(
        (
            fold
            for fold in run["folds"]
            if pd.Timestamp(fold["prediction_start"]) <= date
        ),
        key=lambda fold: fold["prediction_start"],
    )
    if not available:
        raise ValueError("no model was fitted before this signal date")
    fold = available[-1]

    sample = frame.loc[
        (frame.signal_date == date) & has_any_feature(frame, run["features"])
    ].copy()
    if sample.empty:
        raise ValueError("no usable features for requested date")

    model_path = run_dir / fold["model_file"]
    if digest(model_path) != fold["model_sha256"]:
        raise ValueError("saved model changed since training")
    model = lgb.Booster(model_file=str(model_path))
    if model.feature_name() != run["features"]:
        raise ValueError("saved model feature order differs from manifest")

    sample["score"] = model.predict(
        sample[run["features"]],
        num_threads=config.training.num_threads,
    )
    sample["model_id"] = fold["model_id"]

    output_path = Path(output)
    if output_path.exists():
        raise ValueError(f"prediction output already exists: {output_path}")
    output_path.parent.mkdir(parents=True, exist_ok=True)
    sample[KEYS + ["score", "model_id"]].to_csv(
        output_path,
        index=False,
        date_format="%Y-%m-%d",
    )
    return len(sample)
