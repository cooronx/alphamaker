from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from fastapi import HTTPException
from . import main


class DashboardTest(TestCase):
    def test_single_and_batch(self):
        with TemporaryDirectory() as tmp, patch.object(main, "DATA", Path(tmp)):
            for path in ["alpha003_2025", "batch/alpha003"]:
                folder = Path(tmp, path)
                folder.mkdir(parents=True)
                (folder / "summary.csv").write_text(
                    "horizon,rank_ic_mean,rank_icir,rank_ic_positive_ratio,rank_ic_count\n5,0.1,,1,1\n")
                (folder / "ic.csv").write_text("signal_date,horizon,rank_ic\na,1,2\na,5,0.1\nb,5,NaN\n")
                (folder / "portfolio_daily.csv").write_text(
                    "date,horizon,quantile,nav,drawdown,turnover\na,5,1,1,0,0\n")
                (folder / "benchmark_daily.csv").write_text("date,benchmark,nav\na,index,1\n")
                (folder / "quantile_summary.csv").write_text("horizon,quantile,mean_return\n5,1,0.1\n")
            self.assertEqual(len(main.runs()), 2)
            for run in main.runs():
                self.assertIsNone(run["factors"][0]["icir"])
                data = main.detail(run["id"], "alpha003", 5)
                self.assertEqual(data["ic"], [["a", 0.1], ["b", None]])
                self.assertEqual(data["groups"]["Q1"], [["a", 1, 0, 0]])
            with self.assertRaises(HTTPException):
                main.detail("../other", "alpha003", 5)
