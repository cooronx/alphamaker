-- 同名因子重新建库后 UUID 可能改变，先按名称定位上一份结果。
CREATE TEMP TABLE previous_results AS
SELECT f.profile_id, f.factor_id, f.horizon
FROM factor_summary f JOIN target USING (profile_id, factor_name) JOIN stats USING (horizon);

DELETE FROM factor_daily WHERE (profile_id, factor_id, horizon) IN (FROM previous_results);
DELETE FROM portfolio_summary WHERE (profile_id, factor_id, horizon) IN (FROM previous_results);
DELETE FROM factor_summary WHERE (profile_id, factor_id, horizon) IN (FROM previous_results);

INSERT INTO factor_summary BY NAME SELECT * FROM target CROSS JOIN stats;

INSERT INTO portfolio_summary BY NAME
SELECT profile_id, factor_id, p.*, mean_return
FROM portfolios p JOIN returns_by_group USING (horizon, quantile) CROSS JOIN target;

INSERT INTO factor_daily
WITH daily AS (
    SELECT horizon, date AS dt, list(nav ORDER BY quantile) AS nav, list(turnover ORDER BY quantile) AS turnover
    FROM positions GROUP BY horizon, date
    HAVING count(DISTINCT quantile)=10 AND min(quantile)=1 AND max(quantile)=10
)
SELECT t.profile_id, t.factor_id, d.horizon, d.dt, s.rank_ic, d.nav, d.turnover, b.nav
FROM target t JOIN backtest_profile p USING (profile_id)
JOIN benchmarks b USING (benchmark)
JOIN daily d ON d.dt=b.date
JOIN signals s ON s.signal_date=d.dt AND s.horizon=d.horizon;

INSERT INTO benchmark_daily
SELECT profile_id, min(date) OVER (), benchmark, date, nav
FROM benchmarks CROSS JOIN target
ON CONFLICT DO UPDATE SET nav = excluded.nav
WHERE benchmark_daily.nav <> excluded.nav;
