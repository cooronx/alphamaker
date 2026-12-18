"""Run with: python3 scripts/test_plot_backtest.py"""

from pathlib import Path
from tempfile import TemporaryDirectory
from unittest.mock import patch

import matplotlib.pyplot as plt
import plot_backtest

import numpy as np

from plot_backtest import annual_returns, read_table, rolling_mean, safe_ratio


def test_calculations():
    dates = np.array(["2023-12-28", "2023-12-29", "2024-01-02", "2024-01-03"], dtype="datetime64[D]")
    returns = np.array([[0, 0], [0.1, -0.1], [0.2, 0.05], [-0.1, 0.1]])
    years, annual = annual_returns(dates, returns)
    assert list(years.astype(str)) == ["2023", "2024"]
    np.testing.assert_allclose(annual, [[0.1, -0.1], [0.08, 0.155]])
    np.testing.assert_allclose(np.prod(1 + annual, axis=0), np.prod(1 + returns, axis=0))
    np.testing.assert_allclose(rolling_mean(np.array([1., 3., np.nan, 7., 9.]), 2),
                               [np.nan, 2, np.nan, np.nan, 8], equal_nan=True)
    assert np.isnan(rolling_mean(np.array([1.]))).all()
    np.testing.assert_allclose(safe_ratio(np.array([1., 0.]), np.array([2., 0.])),
                               [0.5, np.nan], equal_nan=True)
    with TemporaryDirectory() as directory:
        root = Path(directory)
        (root / "ic.csv").write_text("signal_date,horizon,rank_ic\n2024-01-03,1,\n2024-01-02,1,0.2\n")
        table = read_table(root, "ic", ["signal_date", "horizon", "rank_ic"], nullable=("rank_ic",))
        assert str(table["signal_date"][0]) == "2024-01-02"
        np.testing.assert_allclose(table["rank_ic"], [0.2, np.nan], equal_nan=True)
        try:
            read_table(root, "ic", ["rank_ic"])
        except ValueError:
            pass
        else:
            raise AssertionError("Missing required values must be rejected")


def test_multiple_benchmarks():
    plot_backtest.configure_style()
    dates = np.array(["2024-01-02", "2024-01-03"], dtype="datetime64[D]")
    daily = {"date": np.tile(dates, 2), "horizon": np.ones(4),
             "quantile": np.repeat([1, 2], 2), "nav": np.array([1., 1.1, 1., 0.9]),
             "daily_return": np.array([0., 0.1, 0., -0.1]),
             "cash_weight": np.zeros(4), "stale_price_count": np.zeros(4)}
    benchmark = {"date": np.tile(dates, 3),
                 "benchmark": np.repeat(["000300.XSHG", "000905.XSHG", "000852.XSHG"], 2),
                 "nav": np.array([1., 1.02, 1., 1.03, 1., 0.98]),
                 "daily_return": np.array([0., 0.02, 0., 0.03, 0., -0.02])}
    ic = {"signal_date": dates, "horizon": np.ones(2), "rank_ic": np.array([0.1, 0.2])}
    groups = {"horizon": np.ones(2), "quantile": np.array([1, 2]), "mean_return": np.array([0.1, -0.1])}
    coverage = {"signal_date": dates, "horizon": np.ones(2), "universe_count": np.ones(2),
                "factor_count": np.ones(2), "paired_count": np.ones(2)}
    figures = {}
    def capture(fig, output, name, note, dpi):
        figures[name] = fig
        plt.close(fig)
    with patch.object(plot_backtest, "finish", capture):
        plot_backtest.plot_horizon(Path("test"), Path("test"),
                                   (daily, benchmark, ic, groups, coverage), {}, 1, False, 72)
        assert len(figures) == 7
        assert len(figures["01_performance"].axes[0].lines) == 5
        assert [line.get_label() for line in figures["02_quantile_nav"].axes[0].lines][-3:] == ["沪深300", "中证500", "中证1000"]
        relative = figures["03_relative_nav"].axes
        assert len(relative) == 3
        for ax, nav in zip(relative, [1.02, 1.03, 0.98]):
            np.testing.assert_allclose(ax.lines[0].get_ydata(), [1, 1.1 / nav])
        assert figures["06_annual_returns"].axes[0].images[0].get_array().shape == (1, 5)
        benchmark["date"][2] = dates[1]
        try:
            plot_backtest.plot_horizon(Path("test"), Path("test"),
                                       (daily, benchmark, ic, groups, coverage), {}, 1, False, 72)
        except ValueError:
            pass
        else:
            raise AssertionError("Duplicate benchmark dates must be rejected")


def test_legend_leaves_room_for_header():
    plot_backtest.configure_style()
    for count in (11, 13):
        fig, (ax,) = plot_backtest.canvas("各分组净值与基准对比",
            "因子：alpha101.alpha003  |  2022-01-04 至 2026-09-24  |  调仓周期：5 个交易日\n"
            "基准：沪深300、中证500、中证1000（价格指数）  |  手续费：买卖各 0.01%  |  印花税：卖出 0.05%")
        for i in range(count):
            ax.plot([0, 1], [1, 1.1], label=f"第{i + 1}组" if i < 10 else ["沪深300", "中证500", "中证1000"][i - 10])
        plot_backtest.legend(ax, 6)
        fig.canvas.draw()
        renderer = fig.canvas.get_renderer()
        box = ax.get_legend().get_window_extent(renderer)
        assert not any(box.overlaps(text.get_window_extent(renderer)) for text in fig.texts), "图例与标题说明重叠"
        assert fig.bbox.contains(box.x0, box.y0) and fig.bbox.contains(box.x1, box.y1)
        plt.close(fig)


if __name__ == "__main__":
    test_calculations()
    test_multiple_benchmarks()
    test_legend_leaves_room_for_header()
    print("Plot calculation checks passed")
