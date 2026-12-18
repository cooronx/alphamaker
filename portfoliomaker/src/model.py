"""LightGBM 与等权因子基线的拟合和打分。"""

from typing import Any, Sequence

import lightgbm as lgb
import pandas as pd

from .config import MakerConfig, TrainingConfig
from .evaluate import daily_ic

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


def fit_model(
    training: pd.DataFrame,
    validation: pd.DataFrame,
    features: list[str],
    params: dict[str, Any],
    options: TrainingConfig,
) -> lgb.Booster:
    return lgb.train(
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


def score_model(
    model: lgb.Booster, frame: pd.DataFrame, features: list[str], num_threads: int
) -> pd.Series:
    usable = has_any_feature(frame, features)
    if frame.empty or not usable.groupby(frame.signal_date).any().all():
        raise ValueError("no usable features for at least one requested date")
    scores = model.predict(frame.loc[usable, features], num_threads=num_threads)
    return pd.Series(scores, index=frame.index[usable]).reindex(frame.index)


def baseline_directions(train, features):
    return {feature: -1 if daily_ic(train, feature).rank_ic.mean() < 0 else 1 for feature in features}


def baseline_scores(frame, directions):
    ranks = frame.groupby("signal_date")[list(directions)].rank(method="average", pct=True) - 0.5
    return ranks.mul(pd.Series(directions)).mean(axis=1)
