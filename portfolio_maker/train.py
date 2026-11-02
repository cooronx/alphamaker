"""按交易日期滚动训练；收益标签跨越下一段边界的样本必须剔除。"""

import json
import platform
from importlib.metadata import version
from pathlib import Path

import lightgbm as lgb
import numpy as np
import pandas as pd

from .data import KEYS, digest, load_dataset, read_manifest, verify_snapshot
from .evaluate import baseline_directions, baseline_scores, daily_ic, ic_summary


def write_json(path, value):
    Path(path).write_text(json.dumps(value, indent=2, ensure_ascii=False, allow_nan=False))


def purged_samples(frame, start, stop, features):
    # 先按有标签的完整截面排名，再排除全因子缺失样本，不用特征覆盖决定标签秩。
    sample = frame.loc[(frame.signal_date >= start) & (frame.signal_date < stop)
                       & (frame.exit_date < stop) & frame.future_return.notna()].copy()
    groups = sample.groupby("signal_date").future_return
    sample["target"] = groups.rank(method="average", pct=True) - 0.5
    enough = groups.transform("count") >= 2
    return sample.loc[enough & sample[features].notna().any(axis=1)]


def date_weights(frame):
    counts = frame.groupby("signal_date").signal_date.transform("size")
    return len(frame) / frame.signal_date.nunique() / counts


def train(config):
    options, dataset = config["training"], config["dataset"]
    output = Path(options["output_dir"])
    if output.exists():
        raise ValueError(f"run directory already exists: {output}")
    frame, manifest = load_dataset(dataset["cache_dir"])
    features = manifest["features"]
    if features != dataset["factors"]:
        raise ValueError("configured factors/order differ from prepared dataset")
    verify_snapshot(dataset["snapshot_dir"], manifest["snapshot_hashes"])
    start, end = pd.Timestamp(options["test_start"]), pd.Timestamp(options["test_end"])
    windows = [options.get(key, default) for key, default in
               [("train_months", 24), ("valid_months", 6), ("test_months", 3)]]
    if any(not isinstance(n, int) or isinstance(n, bool) or n <= 0 for n in windows):
        raise ValueError("window sizes must be positive integer months")
    if pd.isna(start) or pd.isna(end) or start > end or start > frame.signal_date.max():
        raise ValueError("invalid/empty test period")
    if end > pd.Timestamp(manifest["signal_end"]):
        raise ValueError("test period extends past the prepared data")
    rounds = options.get("num_boost_round", 1000)
    patience = options.get("early_stopping_rounds", 50)
    threads = options.get("num_threads", 8)
    if any(not isinstance(n, int) or n <= 0 for n in [rounds, patience, threads]):
        raise ValueError("boost rounds, early stopping rounds and threads must be positive integers")
    params = {
        "learning_rate": 0.03, "num_leaves": 31, "min_data_in_leaf": 200,
        "feature_fraction": 0.8, "bagging_fraction": 0.8, "bagging_freq": 1,
        "lambda_l2": 10.0, "max_bin": 63, "verbosity": -1, "seed": 42,
        "deterministic": True, "force_col_wise": True,
        **config.get("lightgbm", {}),
        "objective": "regression", "metric": "l2", "num_threads": threads,
    }
    output.mkdir(parents=True)
    folds, predictions, importances = [], [], []
    train_months, valid_months, test_months = windows
    while start <= end:
        stop = min(start + pd.DateOffset(months=test_months), end + pd.Timedelta(days=1))
        valid_start = start - pd.DateOffset(months=valid_months)
        train_start = valid_start - pd.DateOffset(months=train_months)
        if frame.signal_date.min().to_period("M") > train_start.to_period("M"):
            raise ValueError(f"insufficient history for fold {start.date()}; need data from {train_start.date()}")
        training = purged_samples(frame, train_start, valid_start, features)
        validation = purged_samples(frame, valid_start, start, features)
        test = frame.loc[(frame.signal_date >= start) & (frame.signal_date < stop)].copy()
        if training.signal_date.nunique() < 2 or validation.signal_date.nunique() < 2 or test.empty:
            raise ValueError(f"insufficient training/validation/test samples for {start.date()}")
        fold_id = start.strftime("%Y%m%d")
        print(f"[train] {fold_id}: train={len(training):,}, valid={len(validation):,}, predict={len(test):,}", flush=True)
        model = lgb.train(
            params,
            lgb.Dataset(training[features], label=training.target, weight=date_weights(training)),
            num_boost_round=rounds,
            valid_sets=[lgb.Dataset(validation[features], label=validation.target,
                                    weight=date_weights(validation))],
            callbacks=[lgb.early_stopping(patience, verbose=False)],
        )
        usable = test[features].notna().any(axis=1)
        if set(test.loc[usable, "signal_date"]) != set(test.signal_date):
            raise ValueError(f"an entire test date has no factor coverage: {fold_id}")
        test["score"] = np.nan
        test.loc[usable, "score"] = model.predict(test.loc[usable, features], num_threads=threads)
        directions = baseline_directions(training, features)
        test["baseline_score"] = baseline_scores(test, directions)
        test["model_id"] = fold_id
        predictions.append(test)
        model_file = f"model_{fold_id}.txt"
        model.save_model(output / model_file)
        importances.append(pd.DataFrame({"model_id": fold_id, "factor": features,
                                          "gain": model.feature_importance(importance_type="gain"),
                                          "split": model.feature_importance(importance_type="split")}))
        folds.append({
            "model_id": fold_id, "model_file": model_file,
            "model_sha256": digest(output / model_file),
            "train_start": str(train_start.date()), "validation_start": str(valid_start.date()),
            "prediction_start": str(start.date()), "prediction_stop_exclusive": str(stop.date()),
            "train_exit_max": str(training.exit_date.max().date()),
            "validation_exit_max": str(validation.exit_date.max().date()),
            "train_rows": len(training), "validation_rows": len(validation), "test_rows": len(test),
            "best_iteration": model.best_iteration, "baseline_directions": directions,
            "validation": ic_summary(daily_ic(validation.assign(score=model.predict(validation[features], num_threads=threads)))),
        })
        start = stop
    predicted = pd.concat(predictions, ignore_index=True).sort_values(KEYS)
    summaries = {}
    for score, name in [("score", "model"), ("baseline_score", "baseline")]:
        scored = predicted[KEYS + [score, "model_id"]].rename(columns={score: "score"}).dropna(subset="score")
        scored.to_csv(output / ("scores.csv" if name == "model" else "baseline_scores.csv"), index=False, date_format="%Y-%m-%d")
        daily = daily_ic(predicted, score)
        daily.to_csv(output / f"{name}_daily_ic.csv", index=False, date_format="%Y-%m-%d")
        summaries[name] = {"overall": ic_summary(daily), "yearly": {
            str(year): ic_summary(group) for year, group in daily.groupby(daily.signal_date.dt.year)
        }}
    pd.concat(importances, ignore_index=True).to_csv(output / "feature_importance.csv", index=False)
    predicted[KEYS + ["future_return", "score", "baseline_score", "model_id"]].to_parquet(output / "oos.parquet", index=False)
    write_json(output / "metrics.json", summaries)
    write_json(output / "manifest.json", {
        "format_version": 1, "horizon": 5, "features": features, "folds": folds,
        "factor_ids": {row[0]: row[1] for row in manifest["factor_metadata"]},
        "dataset_manifest_sha256": digest(Path(dataset["cache_dir"]) / "manifest.json"),
        "snapshot_hashes": manifest["snapshot_hashes"],
        "config": {"dataset": {k: v for k, v in dataset.items() if k != "database_config"},
                   "training": options, "lightgbm": params},
        "versions": {"python": platform.python_version(), **{name: version(name) for name in
                     ["lightgbm", "pandas", "numpy", "pyarrow", "clickhouse-connect"]}},
        "score_hashes": {name: digest(output / name) for name in ["scores.csv", "baseline_scores.csv"]},
    })
    print(json.dumps(summaries["model"]["overall"], ensure_ascii=False), flush=True)
    return summaries


def predict(config, output, date=None):
    run_dir = Path(config["training"]["output_dir"])
    run = read_manifest(run_dir)
    frame, dataset = load_dataset(config["dataset"]["cache_dir"])
    if run["format_version"] != 1 or run["horizon"] != 5:
        raise ValueError("unsupported saved training run")
    if run["features"] != dataset["features"]:
        raise ValueError("prediction features/order differ from model")
    if run["factor_ids"] != {row[0]: row[1] for row in dataset["factor_metadata"]}:
        raise ValueError("prediction factor IDs differ from training data")
    date = frame.signal_date.max() if date is None else pd.Timestamp(date)
    available = [fold for fold in run["folds"] if pd.Timestamp(fold["prediction_start"]) <= date]
    if not available:
        raise ValueError("no model was fitted before this signal date")
    fold = available[-1]
    sample = frame.loc[(frame.signal_date == date) & frame[run["features"]].notna().any(axis=1)].copy()
    if sample.empty:
        raise ValueError("no usable features for requested date")
    model_path = run_dir / fold["model_file"]
    if digest(model_path) != fold["model_sha256"]:
        raise ValueError("saved model changed since training")
    model = lgb.Booster(model_file=str(model_path))
    if model.feature_name() != run["features"]:
        raise ValueError("saved model feature order differs from manifest")
    sample["score"] = model.predict(sample[run["features"]], num_threads=config["training"].get("num_threads", 8))
    sample["model_id"] = fold["model_id"]
    output = Path(output)
    if output.exists():
        raise ValueError(f"prediction output already exists: {output}")
    output.parent.mkdir(parents=True, exist_ok=True)
    sample[KEYS + ["score", "model_id"]].to_csv(output, index=False, date_format="%Y-%m-%d")
    return len(sample)
