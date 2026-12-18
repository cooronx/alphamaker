"""Run: python -m test.test_pipeline [--rust-bin ../prismalpha/target/debug/prismalpha]."""

import argparse
from dataclasses import replace
from datetime import timedelta
import json
import subprocess
from unittest import TestCase
from unittest.mock import patch
from pathlib import Path
from tempfile import TemporaryDirectory
import duckdb
import numpy as np
import pandas as pd
import pyarrow as pa
import pyarrow.parquet as pq

from portfolio_maker.artifacts import backtest_scores_path, load_model
from portfolio_maker.config import DatasetConfig, MakerConfig, TrainingConfig
from portfolio_maker.data import digest, factor_client, load_dataset, prepare, read_factor_values, read_manifest
from portfolio_maker.evaluate import daily_ic
from portfolio_maker.model import score_model
from portfolio_maker.train import predict, purged_samples, train


def synthetic_snapshot(root):
    snapshot = root / "snapshot"
    snapshot.mkdir()
    days = pd.bdate_range("2024-01-02", "2024-06-28")
    calendar = pd.bdate_range("2024-01-02", periods=len(days) + 6)
    rng = np.random.default_rng(42)
    ids = ["00000000-0000-0000-0000-000000000001", "00000000-0000-0000-0000-000000000002"]
    securities = [f"{i + 1:06d}" for i in range(12)]
    quotes, universe, labels, factors = [], [], [], []
    for j, symbol in enumerate(securities):
        opens = 100 * np.exp(0.03 * np.sin(np.arange(len(calendar)) / 9 + j))
        for i, day in enumerate(days):
            key = {"signal_date": day.date(), "symbol_id": symbol, "market": "XSHE"}
            universe.append(key)
            labels.append({**key, "horizon": np.uint32(5), "entry_date": calendar[i + 1].date(),
                           "exit_date": calendar[i + 6].date(),
                           "return": opens[i + 6] / opens[i + 1] - 1 if i + 6 < len(days) else None})
            quotes.append({"date": day.date(), "symbol_id": symbol, "market": "XSHE",
                           "execution_open": opens[i], "adjusted_close": opens[i],
                           "can_buy": True, "can_sell": True})
            value = np.cos(i / 9 + j)
            factors.append({"signal_date": day, "symbol": symbol + ".XSHE", "factor_id": ids[0], "value": value})
            if (i + j) % 11:
                factors.append({"signal_date": day, "symbol": symbol + ".XSHE", "factor_id": ids[1], "value": rng.normal()})
    factors[0]["value"] = 0.0
    pd.DataFrame(universe).to_parquet(snapshot / "universe.parquet", index=False)
    # 与 Rust 导出一致：StringView 字符串，以及需要按 horizon 过滤的多期限标签。
    label_table = pa.Table.from_pandas(pd.DataFrame([*labels, {**labels[0], "horizon": np.uint32(1)}]))
    for name in ["symbol_id", "market"]:
        index = label_table.schema.get_field_index(name)
        label_table = label_table.set_column(index, name, label_table[name].cast(pa.string_view()))
    pq.write_table(label_table, snapshot / "forward_returns.parquet")
    pd.DataFrame(quotes).to_parquet(snapshot / "prices.parquet", index=False)
    pd.DataFrame({"date": days.date, "symbol": "000300.XSHG", "open": 100.0, "close": 100.0}).to_parquet(snapshot / "benchmark.parquet", index=False)
    (snapshot / "snapshot.toml").write_text(
        'format_version=1\ncreated_at="synthetic"\n[research]\n'
        'start="2024-01-02"\nend="2024-06-28"\nlabel_lag=1\nfee_rate=0.0001\nwrite_trades=true\n'
    )
    values = pd.DataFrame(factors)

    source = duckdb.connect(":memory:")
    source.execute((Path(__file__).resolve().parents[2] / "prismalpha/init.sql").read_text())
    source.executemany(
        "INSERT INTO factor_meta (factor_name, factor_id, start_date, end_date) VALUES (?, ?, ?, ?)",
        [("alpha101.alpha001", ids[0], days[0].date(), days[-1].date()),
         ("alpha101.alpha002", ids[1], days[0].date(), days[-1].date())],
    )
    source.executemany(
        "INSERT INTO factor_data (factor_id, dt, symbol, value) VALUES (?, ?, ?, ?)",
        [(row.factor_id, row.signal_date.date(), row.symbol, row.value)
         for row in values.itertuples(index=False)],
    )

    source.executemany(
        "INSERT INTO factor_version VALUES (?, ?, ?, ?)",
        [(factor_id, "formula-v1", "policy=1", "code-v1") for factor_id in ids],
    )

    config = MakerConfig(
        dataset=DatasetConfig(
            snapshot_dir=snapshot,
            cache_dir=root / "cache",
            database_config=root / "unused.toml",
            factors=("alpha101.alpha001", "alpha101.alpha002"),
        ),
        training=TrainingConfig(
            output_dir=root / "run",
            test_start="2024-04-01",
            test_end="2024-06-28",
            train_months=2,
            valid_months=1,
            test_months=1,
            num_boost_round=30,
            early_stopping_rounds=5,
            num_threads=1,
        ),
        lightgbm={"num_leaves": 7, "min_data_in_leaf": 5, "lambda_l2": 0.1},
    )
    return config, source


def check(rust_bin=None):
    pair = pd.DataFrame({"signal_date": pd.to_datetime(["2024-01-02"] * 4),
                         "score": [1.0, 1.0, 3.0, 100.0], "future_return": [2.0, 2.0, 1.0, np.nan]})
    ic = daily_ic(pair)
    assert ic.pair_count.iloc[0] == 3 and np.isclose(ic.rank_ic.iloc[0], -1)
    assert pd.isna(daily_ic(pair.assign(score=1.0)).rank_ic.iloc[0])
    with TemporaryDirectory(prefix="portfolio-maker-") as directory:
        root = Path(directory)
        config, source = synthetic_snapshot(root)
        source.execute("ALTER TABLE factor_version RENAME TO legacy_versions")
        try:
            prepare(config, client=source)
        except ValueError as error:
            assert "unversioned factor database" in str(error)
        else:
            raise AssertionError("legacy schema must reject prepare")
        source.execute("ALTER TABLE legacy_versions RENAME TO factor_version")
        # 旧库中缺少版本，prepare 必须拒绝，不能为已有数值猜测版本。
        source.execute("DELETE FROM factor_version WHERE factor_id=(SELECT factor_id FROM factor_meta WHERE factor_name='alpha101.alpha001')")
        try:
            prepare(config, client=source)
        except ValueError as error:
            assert "factor versions" in str(error)
        else:
            raise AssertionError("unversioned factor data must be rejected")
        assert not config.dataset.cache_dir.exists()
        source.execute("INSERT INTO factor_version SELECT factor_id, 'formula-v1', 'policy=1', 'code-v1' FROM factor_meta WHERE factor_name='alpha101.alpha001'")
        prepare(config, client=source)
        frame, manifest = load_dataset(config.dataset.cache_dir)
        assert len(frame) == manifest["rows"]
        assert frame["alpha101.alpha002"].isna().any() and (frame["alpha101.alpha001"] == 0).any()
        assert frame.loc[frame.signal_date == frame.signal_date.max(), "future_return"].isna().all()
        boundary = pd.Timestamp("2024-03-01")
        purged = purged_samples(frame, pd.Timestamp("2024-01-01"), boundary, manifest["features"])
        assert (purged.exit_date < boundary).all()
        assert frame.loc[(frame.signal_date < boundary) & (frame.exit_date >= boundary)].shape[0] > 0
        train(config)
        run = read_manifest(config.training.output_dir)
        for fold in run["folds"]:
            assert fold["train_exit_max"] < fold["validation_start"]
            assert fold["validation_exit_max"] < fold["prediction_start"]
        model = load_model(config.training.output_dir, run["folds"][-1], run["features"])
        day = frame.tail(12).copy()
        day.loc[day.index[0], run["features"]] = np.nan
        scored = score_model(model, day, run["features"], 1)
        assert scored.index.equals(day.index) and scored.isna().sum() == 1 and pd.isna(scored.iloc[0])
        with TestCase().assertRaisesRegex(ValueError, "no usable features"):
            score_model(model, day.head(1), run["features"], 1)
        prediction = root / "latest.csv"
        assert predict(config, prediction) == 12
        mismatched = replace(config, dataset=replace(config.dataset, factors=("alpha101.alpha002", "alpha101.alpha001")),
                             training=replace(config.training, output_dir=root / "wrong_run"))
        with TestCase().assertRaisesRegex(ValueError, "configured factors/order"):
            train(mismatched)
        with TestCase().assertRaisesRegex(ValueError, "configured factors/order"):
            predict(replace(mismatched, training=config.training), root / "wrong.csv")
        assert not mismatched.training.output_dir.exists() and not (root / "wrong.csv").exists()
        # 新快照与同名、同 ID 因子允许使用原模型，但三个版本字段必须全部一致。
        alternate = replace(config, dataset=replace(config.dataset, cache_dir=root / "new_cache"))
        prepare(alternate, client=source)
        assert predict(alternate, root / "new_snapshot.csv") == 12
        alternate_manifest = read_manifest(alternate.dataset.cache_dir)
        for field in ["formula_version", "calculation_config", "code_version"]:
            changed = json.loads(json.dumps(alternate_manifest))
            changed["factor_versions"]["alpha101.alpha001"][field] += "-changed"
            (alternate.dataset.cache_dir / "manifest.json").write_text(json.dumps(changed))
            rejected = root / f"wrong_{field}.csv"
            try:
                predict(alternate, rejected)
            except ValueError as error:
                assert "factor versions differ" in str(error)
            else:
                raise AssertionError(f"changed {field} must reject prediction")
            assert not rejected.exists()
        model_manifest_path = config.training.output_dir / "manifest.json"
        saved_model_manifest = model_manifest_path.read_text()
        model_manifest_path.unlink()
        with TestCase().assertRaises(FileNotFoundError):
            backtest_scores_path(config, None)
        assert backtest_scores_path(config, prediction) == prediction.resolve()
        model_manifest_path.write_text(json.dumps({**run, "snapshot_hashes": {}}))
        with TestCase().assertRaisesRegex(ValueError, "backtest snapshot"):
            backtest_scores_path(config, None)
        model_manifest_path.write_text(saved_model_manifest)
        for name in ("scores.csv", "baseline_scores.csv"):
            path = config.training.output_dir / name
            requested = None if name == "scores.csv" else path
            assert backtest_scores_path(config, requested) == path.resolve()
            original = path.read_bytes()
            path.write_bytes(original + b"\n")
            with TestCase().assertRaisesRegex(ValueError, "score file changed"):
                backtest_scores_path(config, requested)
            path.write_bytes(original)
        legacy_model = json.loads(saved_model_manifest)
        legacy_model.pop("factor_versions")
        model_manifest_path.write_text(json.dumps(legacy_model))
        try:
            predict(config, root / "legacy_model.csv")
        except ValueError as error:
            assert "factor versions" in str(error)
        else:
            raise AssertionError("legacy model must reject prediction")
        model_manifest_path.write_text(saved_model_manifest)
        # 缺版本的旧缓存不能被新训练流程静默接受。
        changed.pop("factor_versions")
        (alternate.dataset.cache_dir / "manifest.json").write_text(json.dumps(changed))
        try:
            train(replace(alternate, training=replace(alternate.training, output_dir=root / "legacy_run")))
        except ValueError as error:
            assert "factor versions" in str(error)
        else:
            raise AssertionError("legacy cache must reject training")
        assert not (root / "legacy_run").exists()
        scores = pd.read_csv(root / "run" / "scores.csv")
        historical = root / "historical.csv"
        with patch.object(pd, "read_parquet", wraps=pd.read_parquet) as read:
            assert predict(config, historical, "2024-04-15") == 12
            read.assert_called_once_with(config.dataset.cache_dir / "2024-04.parquet",
                                         columns=["signal_date", "symbol", *run["features"]])
        expected = scores.loc[scores.signal_date == "2024-04-15"].reset_index(drop=True)
        pd.testing.assert_frame_equal(pd.read_csv(historical), expected)
        for missing in ("2024-04-14", "2024-07-01"):
            with TestCase().assertRaisesRegex(ValueError, "missing from dataset"):
                predict(config, root / "missing.csv", missing)
        latest = pd.read_csv(prediction)
        np.testing.assert_allclose(latest.score, scores.loc[scores.signal_date == latest.signal_date.iloc[0], "score"])
        assert latest.symbol.iloc[0] == "000001.XSHE"
        if rust_bin:
            for name in ["scores", "baseline_scores"]:
                subprocess.run([str(Path(rust_bin).resolve()), "backtest-scores", "--data-dir", str(config.dataset.snapshot_dir),
                                "--scores", str(root / "run" / f"{name}.csv"),
                                "--output-dir", str(root / name)], check=True)
                summary = pd.read_csv(root / name / "portfolio_summary.csv")
                assert set(summary.horizon) == {5} and len(summary) == 10
                assert (summary.total_fees >= 0).all()
        # 改变第一段测试期的未来收益，不得改变该段模型与预测。
        altered = replace(
            config,
            training=replace(
                config.training,
                output_dir=root / "altered",
                test_end="2024-04-30",
            ),
        )
        cache = config.dataset.cache_dir
        batch = manifest["batches"][3]
        path = cache / batch["file"]
        future = pd.read_parquet(path)
        future["future_return"] = -100 * future.future_return
        future.to_parquet(path, index=False)
        batch["sha256"] = digest(path)
        (cache / "manifest.json").write_text(json.dumps(manifest))
        train(altered)
        assert (root / "run" / "model_20240401.txt").read_bytes() == (root / "altered" / "model_20240401.txt").read_bytes()
        april = pd.read_csv(root / "altered" / "scores.csv")
        pd.testing.assert_frame_equal(scores.loc[scores.model_id == 20240401].reset_index(drop=True), april)
        try:
            predict(config, root / "too_early.csv", "2024-03-01")
        except ValueError:
            pass
        else:
            raise AssertionError("historical prediction must not use a later model")
        broken = pd.read_parquet(path)
        broken["alpha101.alpha001"] = 0.0
        broken.to_parquet(path, index=False)
        with TestCase().assertRaisesRegex(ValueError, "dataset changed"):
            predict(config, root / "broken.csv")
        try:
            load_dataset(cache)
        except ValueError:
            pass
        else:
            raise AssertionError("modified cache must be rejected")
    print("Portfolio pipeline checks passed")


def check_database(path):
    client = factor_client(path)
    try:
        factor_id, day = client.execute(
            "SELECT factor_id, start_date FROM factor_meta ORDER BY factor_name LIMIT 1"
        ).fetchone()
        factor_id = str(factor_id)
        expected = client.execute(
            "SELECT count(*) FROM factor_data WHERE factor_id = ? AND dt = ?",
            [factor_id, day],
        ).fetchone()[0]
        values = read_factor_values(client, [factor_id], day, day + timedelta(days=1))
        assert expected > 0 and len(values) == expected, f"factor reader returned {len(values)} of {expected} rows"
        assert set(values.factor_id.astype(str)) == {factor_id}
        assert set(pd.to_datetime(values.signal_date).dt.date) == {day}
    finally:
        client.close()
    print("Database factor reader check passed")


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--rust-bin")
    parser.add_argument("--database-config")
    args = parser.parse_args()
    if args.database_config:
        check_database(args.database_config)
    check(args.rust_bin)
