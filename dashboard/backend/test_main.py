from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

from fastapi import HTTPException
from . import main


class DashboardTest(TestCase):
    def test_performance(self):
        with TemporaryDirectory() as tmp:
            folder = Path(tmp)
            (folder / "portfolio_summary.csv").write_text(
                "horizon,quantile,trading_days,total_return,annualized_return,max_drawdown,"
                "sharpe,relative_return,benchmark_return,total_turnover\n"
                "5,1,126,-0.01,-0.0199,0.3,-0.25,-0.1,0.1,6.3\n"
                "5,10,126,0.1,0.21,0.2,,0,0.1,12.6\n"
                "1,1,252,0,0,0,,0,0,0\n")
            result = main.performance(folder, 5)
            self.assertAlmostEqual(result["Q1"]["relative_return_annualized"], -0.19)
            self.assertAlmostEqual(result["Q1"]["benchmark_return_annualized"], 0.21)
            self.assertAlmostEqual(result["Q10"]["daily_turnover"], 0.1)
            self.assertIsNone(result["Q10"]["sharpe"])

    def test_single_and_batch(self):
        with TemporaryDirectory() as tmp, patch.object(main, "DATA", Path(tmp)):
            for path in ["alpha101.alpha003_2025", "batch/alpha101.alpha003"]:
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
                data = main.detail(run["id"], "alpha101.alpha003", 5)
                self.assertEqual(data["ic"], [["a", 0.1], ["b", None]])
                self.assertEqual(data["groups"]["Q1"], [["a", 1, 0, 0]])
            with self.assertRaises(HTTPException):
                main.detail("../other", "alpha101.alpha003", 5)
