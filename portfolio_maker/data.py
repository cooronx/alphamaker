"""从已入库因子和 Rust 快照组装月度训练数据，不计算因子或价格标签。"""

import hashlib
import json
import tomllib
from datetime import datetime, timezone
from pathlib import Path

import numpy as np
import pandas as pd
import pyarrow as pa
import pyarrow.parquet as pq

KEYS = ["signal_date", "symbol"]
SNAPSHOT_FILES = ["snapshot.toml", "universe.parquet", "forward_returns.parquet",
                  "prices.parquet", "benchmark.parquet"]


def read_toml(path):
    try:
        with Path(path).open("rb") as handle:
            return tomllib.load(handle)
    except tomllib.TOMLDecodeError:
        raise ValueError(f"invalid TOML: {Path(path).name}") from None


def read_config(path):
    path = Path(path).resolve()
    config = read_toml(path)
    for section, names in [("dataset", ["snapshot_dir", "cache_dir", "database_config"]),
                           ("training", ["output_dir"])]:
        for name in names:
            config[section][name] = str((path.parent / config[section][name]).resolve())
    for key in ["test_start", "test_end"]:
        config["training"][key] = str(config["training"][key])
    return config


def digest(path):
    with Path(path).open("rb") as handle:
        return hashlib.file_digest(handle, "sha256").hexdigest()


def read_manifest(directory):
    return json.loads((Path(directory) / "manifest.json").read_text())


def verify_snapshot(directory, hashes):
    for name, expected in hashes.items():
        if digest(Path(directory) / name) != expected:
            raise ValueError(f"snapshot changed: {name}; prepare a new dataset")


def stock_keys(frame):
    frame = frame.copy()
    frame["signal_date"] = pd.to_datetime(frame["signal_date"])
    frame["symbol"] = frame.pop("symbol_id").astype(str) + "." + frame.pop("market").astype(str)
    if frame[KEYS].isna().any().any() or not frame.symbol.str.fullmatch(r"\d{6}\.(XSHG|XSHE|BJ)").all():
        raise ValueError("invalid snapshot date/security key")
    return frame


def assemble_month(universe, labels, values, features, id_to_name):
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


def factor_client(path):
    import clickhouse_connect

    config = read_toml(path)["ckdb_factor"]
    return clickhouse_connect.get_client(
        host=config["host"], port=config["http_port"], database=config["dbname"],
        username=config["username"], password=config["pass"],
        connect_timeout=10, send_receive_timeout=120,
    )


def read_factor_values(client, ids, start, stop):
    # 保留 UUID 类型，避免同名字符串别名替换 WHERE 中的 factor_id。
    return client.query_df(
        "SELECT dt AS signal_date, symbol, factor_id, value "
        "FROM factor_data FINAL WHERE factor_id IN {ids:Array(UUID)} "
        "AND dt >= {start:Date} AND dt < {stop:Date}",
        parameters={"ids": ids, "start": start, "stop": stop},
    )


def prepare(config, client=None):
    options = config["dataset"]
    snapshot, output = Path(options["snapshot_dir"]), Path(options["cache_dir"])
    features = options["factors"]
    if not features or len(set(features)) != len(features) or any(not isinstance(f, str) or not f.strip() for f in features):
        raise ValueError("factors must be a nonempty unique list of names")
    if output.exists():
        raise ValueError(f"cache directory already exists: {output}")
    metadata = read_toml(snapshot / "snapshot.toml")
    if metadata["format_version"] != 1 or metadata["research"]["label_lag"] != 1:
        raise ValueError("expected snapshot v1 with next-open execution (label_lag=1)")
    hashes = {name: digest(snapshot / name) for name in SNAPSHOT_FILES}
    universe = stock_keys(pd.read_parquet(snapshot / "universe.parquet"))
    label_path = snapshot / "forward_returns.parquet"
    # Arrow 的行过滤不支持 Rust 导出的 StringView；读取时先指定普通 UTF-8 类型。
    schema = pa.schema([field.with_type(pa.string()) if pa.types.is_string_view(field.type) else field
                        for field in pq.read_schema(label_path)])
    labels = pd.read_parquet(label_path, filters=[("horizon", "==", 5)], schema=schema)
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
    client = factor_client(options["database_config"]) if owned_client else client
    try:
        rows = client.query(
            "SELECT factor_name, toString(factor_id), start_date, end_date "
            "FROM factor_meta FINAL WHERE factor_name IN {names:Array(String)}",
            parameters={"names": features},
        ).result_rows
        if len(rows) != len(features) or {row[0] for row in rows} != set(features):
            raise ValueError("missing or ambiguous factor metadata; inspect factor_meta")
        id_to_name = {str(row[1]): row[0] for row in rows}
        if len(id_to_name) != len(features):
            raise ValueError("factor IDs are not unique")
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
        manifest = {
            "format_version": 1, "horizon": 5, "label_lag": 1,
            "created_at": datetime.now(timezone.utc).isoformat(),
            "snapshot_hashes": hashes, "features": features,
            "signal_start": str(metadata["research"]["start"]),
            "signal_end": str(metadata["research"]["end"]),
            "factor_metadata": [list(map(str, row)) for row in rows], "batches": batches,
            "rows": sum(batch["rows"] for batch in batches),
        }
        (output / "manifest.json").write_text(json.dumps(manifest, indent=2, ensure_ascii=False))
        return manifest
    finally:
        if owned_client:
            client.close()


def load_dataset(directory):
    directory = Path(directory)
    manifest = read_manifest(directory)
    if manifest["format_version"] != 1 or manifest["horizon"] != 5 or manifest["label_lag"] != 1:
        raise ValueError("unsupported training dataset")
    frames = []
    for batch in manifest["batches"]:
        path = directory / batch["file"]
        if digest(path) != batch["sha256"]:
            raise ValueError(f"dataset changed: {path.name}")
        frames.append(pd.read_parquet(path))
    frame = pd.concat(frames, ignore_index=True).sort_values(KEYS).reset_index(drop=True)
    if frame.duplicated(KEYS).any() or len(frame) != manifest["rows"]:
        raise ValueError("invalid cached dataset keys/row count")
    return frame, manifest
