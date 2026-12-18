from pathlib import Path
from tempfile import TemporaryDirectory
from unittest import TestCase
from unittest.mock import patch

import duckdb
from fastapi import HTTPException
from . import main


class DashboardTest(TestCase):
    def test_profiles_and_curves(self):
        with TemporaryDirectory() as tmp, patch.object(main, "DATA", Path(tmp) / "test.duckdb"):
            self.assertEqual(main.runs(), [])
            with duckdb.connect(main.DATA) as db:
                db.execute((main.ROOT / "prismalpha/backtest.sql").read_text())
                db.execute("""
                    INSERT INTO backtest_profile
                    SELECT i, 'test', 'none', false, 'index', '600', true, true, true, i/1000, 0, 1, 'raw', 10
                    FROM range(1,3) t(i);
                    INSERT INTO factor_summary (profile_id,factor_id,factor_name,horizon,start_date,end_date,rank_ic_count)
                    SELECT profile_id, '00000000-0000-0000-0000-000000000001'::UUID, 'alpha101.alpha003', 5, DATE '2025-01-01',
                           DATE '2025-06-30', 2 FROM backtest_profile;
                    INSERT INTO portfolio_summary
                    SELECT profile_id, factor_id, horizon, 10, 0.01, -0.01, -0.0199, 0.3, 0.1, -0.1,
                           0.3, NULL, 1.5, 126 FROM factor_summary;
                    INSERT INTO factor_daily
                    SELECT profile_id, factor_id, horizon, start_date+i::INT, NULL,
                           list_resize([1.00],10,profile_id - i/4), list_resize([]::FLOAT[],10,i*1.5), 1+i/10
                    FROM factor_summary CROSS JOIN range(2) t(i);
                    INSERT INTO benchmark_daily VALUES
                    (1,'2025-01-01','other','2025-01-01',1),
                    (1,'2025-01-01','other','2025-01-02',0.9),
                    (1,'2025-01-01','partial','2025-01-01',1);
                """)
            self.assertEqual(len(main.runs()), 2)
            data = main.detail(1, "alpha101.alpha003", 5)
            self.assertEqual(data["groups"]["Q10"][-1][1:], [0.75, -0.25, 0.75])
            curves = data["benchmarks"]
            self.assertEqual(set(curves), {"index", "other"})
            self.assertEqual(curves["other"]["nav"], [1, 0.9])
            self.assertAlmostEqual(curves["other"]["annual"], -0.19)
            self.assertAlmostEqual(curves["other"]["excess"]["Q10"], 0.21)
            self.assertEqual(set(main.detail(2, "alpha101.alpha003", 5)["benchmarks"]), {"index"})
            result = data["performance"]["Q10"]
            self.assertAlmostEqual(result["relative_return_annualized"], -0.19)
            self.assertAlmostEqual(result["benchmark_return_annualized"], 0.21)
            self.assertAlmostEqual(result["daily_turnover"], 0.75 / 126)
            self.assertAlmostEqual(result["rebalance_turnover"], 0.75)
            with duckdb.connect(main.DATA) as db:
                db.execute("""
                    INSERT INTO factor_daily
                    SELECT profile_id, factor_id, horizon, start_date+i::INT, NULL,
                           list_resize([]::FLOAT[],10,1), list_resize([]::FLOAT[],10,0), 1.1
                    FROM factor_summary CROSS JOIN range(2,7) t(i);
                """)
            extended = main.detail(1, "alpha101.alpha003", 5)
            self.assertEqual([r[3] for r in extended["groups"]["Q10"]],
                             [None, 0.75, None, None, None, None, 0])
            self.assertAlmostEqual(extended["performance"]["Q10"]["rebalance_turnover"], 0.375)
            self.assertIsNone(result["sharpe"])
            with self.assertRaises(HTTPException):
                main.detail(1, "alpha101.alpha003", 1)
