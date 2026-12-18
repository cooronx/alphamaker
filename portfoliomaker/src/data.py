"""从已入库因子和 Rust 快照组装月度训练数据，不计算因子或价格标签。"""

import hashlib
import json
from collections.abc import Iterable, Sequence
from datetime import datetime, timezone
from pathlib import Path
from typing import Any

import numpy as np
import pandas as pd
import pyarrow as pa
import pyarrow.parquet as pq

from .config import FORMAT_VERSION, HORIZON, LABEL_LAG, DatasetConfig, MakerConfig, read_toml

KEYS = ["signal_date", "symbol"]
SNAPSHOT_FILES = ["snapshot.toml", "universe.parquet", "forward_returns.parquet",
                  "prices.parquet", "benchmark.parquet"]


def digest(path: str | Path) -> str:
    with Path(path).open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def read_manifest(directory: str | Path) -> dict[str, Any]:
    return json.loads((Path(directory) / "manifest.json").read_text())


def verify_snapshot(directory: str | Path, hashes: dict[str, str]) -> None:
    for name, expected in hashes.items():
        if digest(Path(directory) / name) != expected:
            raise ValueError(f"snapshot changed: {name}; prepare a new dataset")


def verify_dataset_snapshot(config: DatasetConfig) -> dict[str, Any]:
    """读取数据集 manifest，并核对它记录的原始快照哈希。"""
    manifest = read_manifest(config.cache_dir)
    verify_snapshot(config.snapshot_dir, manifest["snapshot_hashes"])
    return manifest


def factor_ids_by_name(rows: Iterable[Sequence[Any]]) -> dict[str, str]:
    """把 factor_meta 行转换成 factor_name -> factor_id。"""
    return {row[0]: str(row[1]) for row in rows}


def factor_names_by_id(rows: Iterable[Sequence[Any]]) -> dict[str, str]:
    """把 factor_meta 行转换成 factor_id -> factor_name。"""
    return {str(row[1]): row[0] for row in rows}


def factor_versions(manifest: dict[str, Any]) -> dict[str, dict[str, str]]:
    """拒绝没有可追溯口径的旧缓存或模型。"""
    versions = manifest.get("factor_versions")
    fields = {"formula_version", "calculation_config", "code_version"}
    if (
        not isinstance(versions, dict)
        or set(versions) != set(manifest["features"])
        or any(
            not isinstance(record, dict)
            or set(record) != fields
            or any(not isinstance(value, str) or not value.strip() for value in record.values())
            for record in versions.values()
        )
    ):
        raise ValueError("missing or invalid factor versions; recompute unversioned factors and prepare/train again")
    return versions


def stock_keys(frame: pd.DataFrame) -> pd.DataFrame:
    frame = frame.copy()
    frame["signal_date"] = pd.to_datetime(frame["signal_date"])
    frame["symbol"] = frame.pop("symbol_id").astype(str) + "." + frame.pop("market").astype(str)
    if frame[KEYS].isna().any().any() or not frame.symbol.str.fullmatch(r"\d{6}\.(XSHG|XSHE|BJ)").all():
        raise ValueError("invalid snapshot date/security key")
    return frame


def assemble_month(
    universe: pd.DataFrame,
    labels: pd.DataFrame,
    values: pd.DataFrame,
    features: Sequence[str],
    id_to_name: dict[str, str],
) -> pd.DataFrame:
    """以历史股票池为左表；缺因子、缺未来收益均不改变预测样本集合。"""
    frame = universe.merge(labels, on=KEYS, how="left", validate="one_to_one")
    values = values.copy()
    if len(values):
        values["signal_date"] = pd.to_datetime(values["signal_date"])
        values["feature"] = values.factor_id.astype(str).map(id_to_name)
        if values.feature.isna().any():
            raise ValueError("query returned an unexpected factor ID")
        values["value"] = values.value.replace([np.inf, -np.inf], np.nan)
        wide = values.pivot(index=KEYS, columns="feature", values="value").reindex(columns=features)
        frame = frame.merge(wide, on=KEYS, how="left", validate="one_to_one")
    else:
        frame[features] = np.nan
    frame[features] = frame[features].astype("float32")
    return frame.sort_values(KEYS).reset_index(drop=True)


def factor_client(path: str | Path):
    import duckdb

    config_path = Path(path).resolve()
    config = read_toml(config_path)["duckdb_factor"]
    database = Path(config["path"]).expanduser()
    if not database.is_absolute() and str(database) != ":memory:":
        database = config_path.parent / database
    return duckdb.connect(str(database), read_only=str(database) != ":memory:")


def _placeholders(values: Sequence[Any]) -> str:
    if not values:
        raise ValueError("factor selection must not be empty")
    return ", ".join("?" for _ in values)


def read_factor_values(client, ids: Sequence[str], start, stop):
    return client.execute(
        "SELECT dt AS signal_date, symbol, factor_id, value FROM factor_data "
        f"WHERE factor_id IN ({_placeholders(ids)}) AND dt >= ? AND dt < ?",
        [*map(str, ids), start, stop],
    ).df()


def prepare(config: MakerConfig, client=None) -> dict[str, Any]:
    options = config.dataset
    options.validate()
    snapshot, output = options.snapshot_dir, options.cache_dir
    features = list(options.factors)
    if output.exists():
        raise ValueError(f"cache directory already exists: {output}")

    metadata = read_toml(snapshot / "snapshot.toml")
    if metadata["format_version"] != FORMAT_VERSION or metadata["research"]["label_lag"] != LABEL_LAG:
        raise ValueError("expected snapshot v1 with next-open execution (label_lag=1)")
    hashes = {name: digest(snapshot / name) for name in SNAPSHOT_FILES}
    universe = stock_keys(pd.read_parquet(snapshot / "universe.parquet"))
    label_path = snapshot / "forward_returns.parquet"
    # Arrow 的行过滤不支持 Rust 导出的 StringView；读取时先指定普通 UTF-8 类型。
    schema = pa.schema([field.with_type(pa.string()) if pa.types.is_string_view(field.type) else field
                        for field in pq.read_schema(label_path)])
    labels = pd.read_parquet(label_path, filters=[("horizon", "==", HORIZON)], schema=schema)
    labels = stock_keys(labels.drop(columns="horizon"))
    labels = labels.rename(columns={"return": "future_return"})
    for name in ["entry_date", "exit_date"]:
        labels[name] = pd.to_datetime(labels[name])
    if not ((labels.signal_date < labels.entry_date) & (labels.entry_date < labels.exit_date)).all():
        raise ValueError("invalid forward label interval")
    if not np.isfinite(labels.future_return.dropna()).all():
        raise ValueError("nonfinite forward return")
    if universe.empty or universe.duplicated(KEYS).any() or labels.duplicated(KEYS).any():
        raise ValueError("empty universe or duplicate snapshot keys")

    owned_client = client is None
    client = factor_client(options.database_config) if owned_client else client
    transaction_open = False
    try:
        client.execute("BEGIN TRANSACTION")
        transaction_open = True
        if not client.execute("SELECT count(*) FROM information_schema.tables WHERE table_name = 'factor_version'").fetchone()[0]:
            raise ValueError("unversioned factor database; recompute factors with the current Rust binary")
        rows = client.execute(
            "SELECT factor_name, factor_id, start_date, end_date FROM factor_meta "
            f"WHERE factor_name IN ({_placeholders(features)})",
            features,
        ).fetchall()
        if len(rows) != len(features) or {row[0] for row in rows} != set(features):
            raise ValueError("missing or ambiguous factor metadata; inspect factor_meta")
        id_to_name = factor_names_by_id(rows)
        if len(id_to_name) != len(features):
            raise ValueError("factor IDs are not unique")

        version_rows = client.execute(
            "SELECT m.factor_name, v.formula_version, v.calculation_config, v.code_version "
            "FROM factor_meta m LEFT JOIN factor_version v USING (factor_id) "
            f"WHERE m.factor_name IN ({_placeholders(features)})", features,
        ).fetchall()
        versions = factor_versions({"features": features, "factor_versions": {
            row[0]: dict(zip(("formula_version", "calculation_config", "code_version"), row[1:]))
            for row in version_rows
        }})

        output.mkdir(parents=True)
        batches = []
        for month, population in universe.groupby(universe.signal_date.dt.to_period("M"), sort=True):
            start, stop = month.start_time, (month + 1).start_time
            values = read_factor_values(client, list(id_to_name), start.date(), stop.date())
            month_labels = labels.loc[(labels.signal_date >= start) & (labels.signal_date < stop)]
            frame = assemble_month(population, month_labels, values, features, id_to_name)
            name = f"{month}.parquet"
            frame.to_parquet(output / name, index=False)
            batches.append({"file": name, "rows": len(frame), "sha256": digest(output / name),
                            "missing_fraction": frame[features].isna().mean().to_dict(),
                            "labeled_rows": int(frame.future_return.notna().sum())})
            print(f"[prepare] {month}: {len(frame):,} stock-days", flush=True)

        client.execute("COMMIT")
        transaction_open = False
        manifest = {
            "format_version": FORMAT_VERSION, "horizon": HORIZON, "label_lag": LABEL_LAG,
            "created_at": datetime.now(timezone.utc).isoformat(),
            "snapshot_hashes": hashes, "features": features,
            "factor_versions": versions,
            "signal_start": str(metadata["research"]["start"]),
            "signal_end": str(metadata["research"]["end"]),
            "factor_metadata": [list(map(str, row)) for row in rows], "batches": batches,
            "rows": sum(batch["rows"] for batch in batches),
        }
        (output / "manifest.json").write_text(json.dumps(manifest, indent=2, ensure_ascii=False))
        return manifest
    finally:
        if transaction_open:
            client.execute("ROLLBACK")
        if owned_client:
            client.close()


def _dataset_manifest(directory: Path) -> dict[str, Any]:
    manifest = read_manifest(directory)
    if (
        manifest["format_version"] != FORMAT_VERSION
        or manifest["horizon"] != HORIZON
        or manifest["label_lag"] != LABEL_LAG
    ):
        raise ValueError("unsupported training dataset")
    factor_versions(manifest)
    batches = manifest["batches"]
    if not batches or sum(batch["rows"] for batch in batches) != manifest["rows"]:
        raise ValueError("invalid cached dataset row count")
    return manifest


def _read_batches(directory: Path, manifest: dict, filename: str | None = None) -> pd.DataFrame:
    frames = []
    columns = KEYS + manifest["features"] if filename else None
    for batch in manifest["batches"]:
        path = directory / batch["file"]
        if digest(path) != batch["sha256"]:
            raise ValueError(f"dataset changed: {path.name}")
        if filename and batch["file"] != filename:
            if pq.read_metadata(path).num_rows != batch["rows"]:
                raise ValueError(f"invalid cached row count: {path.name}")
            continue
        frame = pd.read_parquet(path, columns=columns)
        if len(frame) != batch["rows"]:
            raise ValueError(f"invalid cached row count: {path.name}")
        frames.append(frame)
    if not frames:
        raise ValueError("requested month missing from dataset")
    frame = pd.concat(frames, ignore_index=True) if len(frames) > 1 else frames[0]
    if frame.duplicated(KEYS).any():
        raise ValueError("duplicate cached dataset keys")
    return frame.sort_values(KEYS).reset_index(drop=True)


def load_dataset(directory: str | Path) -> tuple[pd.DataFrame, dict[str, Any]]:
    directory = Path(directory)
    manifest = _dataset_manifest(directory)
    return _read_batches(directory, manifest), manifest


def _verified_manifest(config: DatasetConfig) -> dict[str, Any]:
    config.validate()
    manifest = _dataset_manifest(config.cache_dir)
    if manifest["features"] != list(config.factors):
        raise ValueError("configured factors/order differ from prepared dataset")
    verify_snapshot(config.snapshot_dir, manifest["snapshot_hashes"])
    return manifest


def load_verified_dataset(config: DatasetConfig) -> tuple[pd.DataFrame, dict[str, Any]]:
    manifest = _verified_manifest(config)
    return _read_batches(config.cache_dir, manifest), manifest


def load_prediction_day(config: DatasetConfig, date=None) -> tuple[pd.DataFrame, dict[str, Any]]:
    """保留全量哈希校验，仅解码目标月份的键和因子列。"""
    manifest = _verified_manifest(config)
    if date is None:
        filename = max(batch["file"] for batch in manifest["batches"])
    else:
        date = pd.Timestamp(date)
        filename = date.strftime("%Y-%m.parquet")
    frame = _read_batches(config.cache_dir, manifest, filename)
    if date is None:
        date = frame.signal_date.max()
    sample = frame.loc[frame.signal_date == date].copy()
    if sample.empty:
        raise ValueError("requested date missing from dataset")
    return sample, manifest
