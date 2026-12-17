#!/usr/bin/env python3
"""读取 PrismAlpha 已有回测 CSV，生成中文图表，无需访问数据库。"""

import argparse
import csv
from pathlib import Path

import matplotlib

matplotlib.use("Agg")
from matplotlib import font_manager
import matplotlib.dates as mdates
import matplotlib.pyplot as plt
from matplotlib.ticker import PercentFormatter
import numpy as np


BLUE, ORANGE, GRAY = "#2375AD", "#D87732", "#444F60"


def read_table(root, name, columns, nullable=()):
    path = root / f"{name}.csv"
    with path.open(newline="", encoding="utf-8-sig") as stream:
        reader = csv.DictReader(stream)
        missing = set(columns) - set(reader.fieldnames or [])
        if missing:
            raise ValueError(f"{path}：缺少字段 {sorted(missing)}")
        rows = list(reader)
    if not rows:
        raise ValueError(f"{path}：数据表为空")
    result = {}
    for column in columns:
        values = [row[column] for row in rows]
        if column in ("date", "signal_date"):
            array = np.array(values, dtype="datetime64[D]")
            if np.isnat(array).any():
                raise ValueError(f"{path}：{column} 存在缺失值")
        elif column == "benchmark":
            array = np.array(values)
        else:
            array = np.array([float(v) if v else np.nan for v in values])
            if np.isinf(array).any() or (column not in nullable and np.isnan(array).any()):
                raise ValueError(f"{path}：{column} 存在无效值或缺失值")
        result[column] = array
    date_key = next((k for k in ("date", "signal_date") if k in result), None)
    if date_key:
        order = np.argsort(result[date_key], kind="stable")
        result = {key: value[order] for key, value in result.items()}
    return result


def select(table, **filters):
    mask = np.ones(len(next(iter(table.values()))), dtype=bool)
    for key, value in filters.items():
        mask &= table[key] == value
    return {key: value[mask] for key, value in table.items()}


def annual_returns(dates, returns):
    """Keep the first return of each new year: it includes the overnight move."""
    years = dates.astype("datetime64[Y]")
    unique = np.unique(years)
    return unique, np.array([np.prod(1 + returns[years == year], axis=0) - 1 for year in unique])


def rolling_mean(values, window=20):
    # Require a complete window; missing ICs remain missing, never zero-filled.
    result = np.full(len(values), np.nan)
    if len(values) >= window:
        result[window - 1:] = np.mean(np.lib.stride_tricks.sliding_window_view(values, window), axis=1)
    return result


def safe_ratio(numerator, denominator):
    return np.divide(numerator, denominator, out=np.full_like(numerator, np.nan, dtype=float), where=denominator != 0)


def configure_style():
    available = {font.name for font in font_manager.fontManager.ttflist}
    chinese_font = next((name for name in (
        "Noto Sans CJK SC", "Source Han Sans SC", "Microsoft YaHei", "PingFang SC",
        "WenQuanYi Zen Hei", "SimHei", "Droid Sans Fallback",
    ) if name in available), None)
    if chinese_font is None:
        raise ValueError("未找到中文字体，请安装思源黑体或 Noto Sans CJK SC 后重试")
    plt.rcParams.update({
        "font.family": ["DejaVu Sans", chinese_font], "font.size": 10,
        "axes.unicode_minus": False,
        "axes.titlesize": 11, "axes.titleweight": "bold", "axes.titlelocation": "left",
        "axes.labelcolor": GRAY, "text.color": "#243247", "axes.edgecolor": "#DCE2E9",
        "xtick.color": GRAY, "ytick.color": GRAY,
        "axes.spines.top": False, "axes.spines.right": False,
        "axes.grid": True, "grid.color": "#E8ECF1", "grid.linewidth": 0.7,
        "axes.axisbelow": True, "lines.linewidth": 1.7,
        "legend.frameon": False, "figure.facecolor": "white", "savefig.facecolor": "white",
    })


def canvas(title, context, panels=1, height=7, ratios=None):
    fig, axes = plt.subplots(panels, 1, figsize=(13, height), squeeze=False,
                             gridspec_kw={"height_ratios": ratios} if ratios else None)
    fig.subplots_adjust(left=0.085, right=0.97, bottom=0.13, top=0.80, hspace=0.42)
    fig.text(0.085, 0.94, title, fontsize=21, weight="bold")
    fig.text(0.085, 0.875, context, fontsize=10, color=GRAY, linespacing=1.7)
    return fig, axes[:, 0]


def finish(fig, output, name, note, dpi):
    fig.text(0.085, 0.035, note, fontsize=9, color=GRAY)
    path = output / f"{name}.png"
    fig.savefig(path, dpi=dpi)
    plt.close(fig)
    print(path, flush=True)


def date_axis(ax, dates, ylabel, percent=False):
    locator = mdates.AutoDateLocator(minticks=4, maxticks=9)
    ax.xaxis.set_major_locator(locator)
    ax.xaxis.set_major_formatter(mdates.ConciseDateFormatter(
        locator, formats=["%Y年", "%m月", "%d日", "%H:%M", "%H:%M", "%S秒"],
        zero_formats=["", "%Y年", "%m月", "%d日", "%H:%M", "%H:%M"],
        offset_formats=["", "%Y年", "%Y年%m月", "%Y年%m月%d日", "%Y年%m月%d日", "%Y年%m月%d日 %H:%M"],
    ))
    ax.set_ylabel(ylabel)
    ax.margins(x=0.01)
    if percent:
        ax.yaxis.set_major_formatter(PercentFormatter(1))


def legend(ax, columns=3):
    labels = ax.legend(loc="lower left", bbox_to_anchor=(0, 1.01), ncol=columns, borderaxespad=0)
    fig = ax.figure
    fig.canvas.draw()
    renderer = fig.canvas.get_renderer()
    header_bottom = min(text.get_window_extent(renderer).y0 for text in fig.texts)
    overlap = labels.get_window_extent(renderer).y1 + fig.dpi / 9 - header_bottom
    if overlap > 0:
        position = ax.get_position()
        ax.set_position([position.x0, position.y0, position.width,
                         position.height - overlap / fig.bbox.height])


def plot_horizon(root, output, tables, metadata, horizon, log_nav, dpi):
    daily, benchmark, ic, groups, coverage = tables
    part = select(daily, horizon=horizon)
    quantiles = np.unique(part["quantile"])
    if not len(quantiles):
        raise ValueError(f"缺少 {horizon} 日调仓组合数据")
    portfolios = [select(part, quantile=q) for q in quantiles]
    dates = portfolios[0]["date"]
    benchmark_codes = list(dict.fromkeys(benchmark["benchmark"]))
    benchmarks = [select(benchmark, benchmark=code) for code in benchmark_codes]
    for series in portfolios + benchmarks:
        if len(np.unique(series["date"])) != len(series["date"]) or not np.array_equal(series["date"], dates):
            raise ValueError(f"{horizon} 日周期：各组合及各基准日期必须唯一且完全一致")
    nav = np.column_stack([p["nav"] for p in portfolios + benchmarks])
    returns = np.column_stack([p["daily_return"] for p in portfolios + benchmarks])
    if (nav <= 0).any():
        raise ValueError("相对净值与回撤图要求净值大于零")
    if not np.allclose(nav[1:] / nav[:-1] - 1, returns[1:], rtol=1e-7, atol=1e-10):
        raise ValueError("每日收益与净值变化不一致")
    benchmark_names = {"000300.XSHG": "沪深300", "000905.XSHG": "中证500", "000852.XSHG": "中证1000"}
    names = [f"第{q:g}组" for q in quantiles] + [benchmark_names.get(code, code) for code in benchmark_codes]
    edges = list(dict.fromkeys([0, len(quantiles) - 1]))
    benchmark_indices = list(range(len(quantiles), len(names)))
    colors = [plt.get_cmap("cividis")(v) for v in np.linspace(0.15, 0.8, len(quantiles))]
    colors[0], colors[-1] = BLUE, ORANGE
    colors.extend(plt.get_cmap("tab10")(i + 2) for i in range(len(benchmarks)))
    fee = metadata.get("portfolio_fee_rate")
    fee_label = f"买卖各 {float(fee):.2%}" if fee is not None else "未记录"
    stamp_tax = metadata.get("portfolio_sell_stamp_tax_rate")
    if stamp_tax is not None:
        tax_label = f"卖出 {float(stamp_tax):.2%}"
    elif "no slippage, lot size, cash interest or separate stamp tax" in metadata.get("portfolio_costs", ""):
        tax_label = "未计入（旧回测）"
    else:
        tax_label = "未记录"
    context = (f"因子：{metadata.get('factor', root.name)}  |  {dates[0]} 至 {dates[-1]}  |  调仓周期：{horizon} 个交易日\n"
               f"基准：{'、'.join(names[len(quantiles):])}（价格指数）  |  手续费：{fee_label}  |  印花税：{tax_label}")
    factor_context = context.replace(f"调仓周期：{horizon} 个交易日", f"未来收益期限：{horizon} 个交易日")
    portfolio_note = f"历史模拟，组合净值已扣回测记录的交易费用，基准不扣费。第1组因子值最低，第{quantiles[-1]:g}组最高。"

    fig, axes = canvas("组合净值与回撤", context, 2, 8, [2.2, 1])
    drawdowns = nav / np.maximum.accumulate(nav, axis=0) - 1
    for i in edges + benchmark_indices:
        style = "--" if i in benchmark_indices else "-"
        axes[0].plot(dates, nav[:, i], style, color=colors[i], label=names[i])
        axes[1].plot(dates, drawdowns[:, i], style, color=colors[i])
    if log_nav:
        axes[0].set_yscale("log")
    date_axis(axes[0], dates, "净值（对数坐标）" if log_nav else "净值")
    date_axis(axes[1], dates, "回撤", True)
    legend(axes[0])
    finish(fig, output, "01_performance", portfolio_note, dpi)

    fig, (ax,) = canvas("各分组净值与基准对比", context)
    for i, name in enumerate(names):
        ax.plot(dates, nav[:, i], color=colors[i], label=name,
                linestyle="--" if i in benchmark_indices else "-",
                linewidth=2 if i in edges + benchmark_indices else 1,
                alpha=1 if i in edges + benchmark_indices else 0.65)
    if log_nav:
        ax.set_yscale("log")
    date_axis(ax, dates, "净值（对数坐标）" if log_nav else "净值")
    legend(ax, 6)
    finish(fig, output, "02_quantile_nav", portfolio_note, dpi)

    fig, axes = canvas("相对基准净值", context, len(benchmarks), max(7, 3 + 3 * len(benchmarks)))
    for ax, j in zip(axes, benchmark_indices):
        for i in edges:
            ax.plot(dates, nav[:, i] / nav[:, j], color=colors[i], label=f"{names[i]} / {names[j]}")
        ax.axhline(1, color=GRAY, linewidth=1, linestyle="--")
        date_axis(ax, dates, "相对净值")
        legend(ax)
    finish(fig, output, "03_relative_nav",
           "相对净值 = 组合净值 ÷ 基准净值。大于 1 表示累计表现优于基准；虚线为比较基线 1。", dpi)

    factor = select(ic, horizon=horizon)
    if not len(factor["rank_ic"]):
        raise ValueError(f"缺少 {horizon} 日期限的秩相关系数数据")
    values = factor["rank_ic"]
    valid = values[np.isfinite(values)]
    mean = valid.mean() if len(valid) else np.nan
    std = valid.std(ddof=1) if len(valid) > 1 else np.nan
    icir = mean / std if std > 0 else np.nan
    positive = np.mean(valid > 0) if len(valid) else np.nan
    fig, (ax,) = canvas("因子预测能力：秩相关系数", factor_context)
    ax.plot(factor["signal_date"], values, color=BLUE, alpha=0.3, linewidth=0.8, label="每日秩相关系数")
    ax.plot(factor["signal_date"], rolling_mean(values), color=ORANGE, label="20 日滚动均值")
    ax.axhline(0, color=GRAY, linewidth=0.8)
    date_axis(ax, factor["signal_date"], "秩相关系数")
    legend(ax)
    finish(fig, output, "04_rank_ic",
           f"均值 {mean:.4f}  |  信息比率 {icir:.3f}（未年化）  |  正值比例 {positive:.1%}  |  有效天数 {len(valid)}\n"
           "因子值与未来收益的秩相关系数；缺失值保持为空。滚动均值要求连续 20 个交易日均有效。", dpi)

    group = select(groups, horizon=horizon)
    if set(group["quantile"]) != set(quantiles) or len(group["quantile"]) != len(quantiles):
        raise ValueError(f"{horizon} 日周期：分组收益汇总与组合分组不一致")
    order = np.argsort(group["quantile"])
    values = group["mean_return"][order]
    fig, (ax,) = canvas("各分组平均未来收益", factor_context)
    bars = ax.bar(np.arange(len(quantiles)), values, color=colors[:len(quantiles)], width=0.66)
    ax.bar_label(bars, labels=[f"{v:.2%}" if np.isfinite(v) else "无数据" for v in values], padding=5, fontsize=9)
    ax.set_xticks(np.arange(len(quantiles)), names[:len(quantiles)])
    ax.set_ylabel(f"未来 {horizon} 日平均收益")
    ax.yaxis.set_major_formatter(PercentFormatter(1))
    ax.axhline(0, color=GRAY, linewidth=0.8)
    ax.margins(y=0.22)
    ax.grid(axis="x", visible=False)
    finish(fig, output, "05_forward_returns",
           "按信号日等权平均，未扣交易费用。未来持有期收益存在重叠，不用于复利构造组合净值。", dpi)

    years, yearly = annual_returns(dates, returns)
    fig, (ax,) = canvas("年度收益热力图", context, height=max(7, 3 + len(years) * 0.45))
    limit = max(float(np.max(np.abs(yearly))), 0.01)
    mesh = ax.imshow(yearly, cmap="RdBu", vmin=-limit, vmax=limit, aspect="auto")
    ax.grid(False)
    ax.set_xticks(np.arange(len(names)), names, rotation=25, ha="right")
    ax.set_yticks(np.arange(len(years)), [str(y) + "年" + (" *" if i in (0, len(years) - 1) else "") for i, y in enumerate(years)])
    for (row, col), value in np.ndenumerate(yearly):
        ax.text(col, row, f"{value:.1%}", ha="center", va="center", fontsize=9,
                color="white" if abs(value) > limit * 0.55 else "#243247")
    fig.colorbar(mesh, ax=ax, shrink=0.8, pad=0.02, format=PercentFormatter(1))
    finish(fig, output, "06_annual_returns",
           "按每日收益复利计算，包含每年首个交易日收益。* 首尾年份仅覆盖实际回测日期，未作年化。", dpi)

    quality = select(coverage, horizon=horizon)
    if not len(quality["signal_date"]):
        raise ValueError(f"缺少 {horizon} 日期限的覆盖率数据")
    fig, axes = canvas("数据覆盖率与持仓质量", context, 3, 10)
    for key, label, color in [("factor_count", "有效因子数 / 股票池数量", BLUE), ("paired_count", "有效因子与收益配对数 / 股票池数量", ORANGE)]:
        axes[0].plot(quality["signal_date"], safe_ratio(quality[key], quality["universe_count"]), label=label, color=color)
    date_axis(axes[0], quality["signal_date"], "覆盖率", True)
    axes[0].set_ylim(-0.03, 1.08)
    legend(axes[0], 2)
    for i, portfolio in enumerate(portfolios):
        for ax, key in zip(axes[1:], ("cash_weight", "stale_price_count")):
            ax.plot(dates, portfolio[key], color=colors[i], label=names[i],
                    alpha=1 if i in edges else 0.4, linewidth=1.5 if i in edges else 0.8)
    date_axis(axes[1], dates, "现金比例", True)
    date_axis(axes[2], dates, "缺价持仓数量")
    legend(axes[1], 5)
    finish(fig, output, "07_diagnostics",
           "覆盖率以信号日股票池数量为分母。缺价持仓指当日缺少有效收盘价、沿用最近已知价格估值的持仓。\n"
           "现金比例与缺价数量展示全部分组，并突出首尾两组。股票池数量为零时，覆盖率保持为空。", dpi)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", type=Path, help="回测结果目录")
    parser.add_argument("--output-dir", type=Path, help="输出根目录，默认为回测目录下的 plots；每个周期写入 h1/h5/h10 子目录")
    parser.add_argument("--horizon", type=int, nargs="+", choices=[1, 5, 10], default=[1, 5, 10])
    parser.add_argument("--log-nav", action="store_true", help="净值图使用对数坐标")
    parser.add_argument("--dpi", type=int, default=200)
    args = parser.parse_args()
    if args.dpi < 72 or args.dpi > 600:
        parser.error("--dpi 必须介于 72 与 600 之间")
    try:
        daily = read_table(args.input, "portfolio_daily", "date horizon quantile daily_return nav cash_weight stale_price_count".split())
        benchmark = read_table(args.input, "benchmark_daily", "date benchmark daily_return nav".split())
        ic = read_table(args.input, "ic", "signal_date horizon rank_ic".split(), nullable=("rank_ic",))
        groups = read_table(args.input, "quantile_summary", "horizon quantile mean_return".split(), nullable=("mean_return",))
        coverage = read_table(args.input, "coverage", "signal_date horizon universe_count factor_count paired_count".split())
        audit = args.input / "data_audit.txt"
        metadata = dict(line.split("=", 1) for line in audit.read_text(encoding="utf-8").splitlines() if "=" in line) if audit.exists() else {}
        output = args.output_dir or args.input / "plots"
        output.mkdir(parents=True, exist_ok=True)
        configure_style()
        for horizon in dict.fromkeys(args.horizon):
            horizon_output = output / f"h{horizon}"
            horizon_output.mkdir(parents=True, exist_ok=True)
            plot_horizon(args.input, horizon_output, (daily, benchmark, ic, groups, coverage), metadata, horizon, args.log_nav, args.dpi)
    except (OSError, ValueError, csv.Error) as error:
        parser.exit(1, f"绘图失败：{error}\n")


if __name__ == "__main__":
    main()
