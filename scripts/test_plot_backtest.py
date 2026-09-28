"""Run with: python3 scripts/test_plot_backtest.py"""

from pathlib import Path
from tempfile import TemporaryDirectory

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


if __name__ == "__main__":
    test_calculations()
    print("Plot calculation checks passed")
