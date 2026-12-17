"""按日计算成对 Rank IC；真实收益缺失不影响选股分数。"""

import numpy as np
import pandas as pd


def daily_ic(frame, score="score"):
    pair = frame[["signal_date", score, "future_return"]].replace([np.inf, -np.inf], np.nan).dropna()
    ranks = pair.groupby("signal_date")[[score, "future_return"]].rank(method="average")
    centered = ranks - ranks.groupby(pair.signal_date).transform("mean")
    numerator = (centered[score] * centered.future_return).groupby(pair.signal_date).sum()
    denominator = np.sqrt(
        centered[score].pow(2).groupby(pair.signal_date).sum()
        * centered.future_return.pow(2).groupby(pair.signal_date).sum()
    )
    ic = numerator / denominator.where(denominator > 0)
    result = frame.groupby("signal_date").size().rename("universe_count").to_frame()
    result["score_count"] = frame.groupby("signal_date")[score].count()
    result["pair_count"] = pair.groupby("signal_date").size().reindex(result.index, fill_value=0)
    result["rank_ic"] = ic
    return result.reset_index()


def ic_summary(daily):
    values = daily.rank_ic.dropna()
    mean, std = values.mean(), values.std(ddof=1)
    number = lambda x: float(x) if pd.notna(x) and np.isfinite(x) else None
    return {"rank_ic_mean": number(mean), "rank_ic_std": number(std),
            "rank_icir": number(mean / std) if std > 0 else None,
            "positive_fraction": number((values > 0).mean()) if len(values) else None,
            "valid_days": int(len(values))}


def baseline_directions(train, features):
    return {feature: -1 if daily_ic(train, feature).rank_ic.mean() < 0 else 1 for feature in features}


def baseline_scores(frame, directions):
    ranks = frame.groupby("signal_date")[list(directions)].rank(method="average", pct=True) - 0.5
    return ranks.mul(pd.Series(directions)).mean(axis=1)
