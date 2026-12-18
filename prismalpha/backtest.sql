-- 独立回测库。方案按参数去重，日期和名称不参与匹配。
CREATE SEQUENCE IF NOT EXISTS profile_seq;

CREATE TABLE IF NOT EXISTS backtest_profile (
    profile_id INTEGER PRIMARY KEY DEFAULT nextval('profile_seq'),
    name VARCHAR NOT NULL,
    industry_neutralization VARCHAR NOT NULL DEFAULT 'none'
        CHECK (industry_neutralization IN ('none', 'industry_l1', 'industry_l2', 'industry_l3')),
    market_cap_neutralization BOOLEAN NOT NULL DEFAULT false,
    benchmark VARCHAR NOT NULL,
    universe_prefixes VARCHAR NOT NULL, -- 生效的股票代码前缀，排序去重后用逗号连接
    include_star BOOLEAN NOT NULL,
    exclude_st BOOLEAN NOT NULL,
    exclude_delisting BOOLEAN NOT NULL,
    fee_rate DOUBLE NOT NULL CHECK (fee_rate >= 0),
    stamp_tax_rate DOUBLE NOT NULL CHECK (stamp_tax_rate >= 0),
    label_lag INTEGER NOT NULL CHECK (label_lag >= 1),
    adjustment VARCHAR NOT NULL,
    quantile_count SMALLINT NOT NULL DEFAULT 10 CHECK (quantile_count = 10),
    CHECK (fee_rate + stamp_tax_rate < 1),
    UNIQUE (industry_neutralization, market_cap_neutralization, benchmark,
            universe_prefixes, include_star, exclude_st, exclude_delisting,
            fee_rate, stamp_tax_rate, label_lag, adjustment, quantile_count)
);

-- factor_id 对应因子库 factor_meta.factor_id。每个方案、因子和周期只保留一份结果。
CREATE TABLE IF NOT EXISTS factor_summary (
    profile_id INTEGER REFERENCES backtest_profile(profile_id),
    factor_id UUID,
    factor_name VARCHAR NOT NULL,
    horizon SMALLINT CHECK (horizon > 0),
    start_date DATE NOT NULL,
    end_date DATE NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    rank_ic_mean DOUBLE,
    rank_ic_std DOUBLE,
    rank_icir DOUBLE,
    rank_ic_positive_ratio DOUBLE,
    rank_ic_same_direction_ratio DOUBLE,
    rank_ic_count INTEGER NOT NULL,
    monotonicity DOUBLE,
    regression_t_mean DOUBLE,
    regression_t_count INTEGER,
    CHECK (start_date <= end_date),
    PRIMARY KEY (profile_id, factor_id, horizon)
);

CREATE TABLE IF NOT EXISTS portfolio_summary (
    profile_id INTEGER REFERENCES backtest_profile(profile_id),
    factor_id UUID,
    horizon SMALLINT CHECK (horizon > 0),
    quantile SMALLINT CHECK (quantile BETWEEN 1 AND 10),
    mean_return DOUBLE,
    total_return DOUBLE,
    annualized_return DOUBLE,
    annualized_volatility DOUBLE,
    benchmark_return DOUBLE,
    relative_return DOUBLE,
    max_drawdown DOUBLE,
    sharpe DOUBLE,
    total_turnover DOUBLE,
    trading_days INTEGER NOT NULL CHECK (trading_days > 0),
    PRIMARY KEY (profile_id, factor_id, horizon, quantile)
);

-- 数组下标 1 到 10 对应 Q1 到 Q10，回撤由净值计算。
CREATE TABLE IF NOT EXISTS factor_daily (
    profile_id INTEGER REFERENCES backtest_profile(profile_id),
    factor_id UUID,
    horizon SMALLINT CHECK (horizon > 0),
    dt DATE,
    rank_ic DOUBLE,
    nav FLOAT[10],
    turnover FLOAT[10],
    benchmark_nav DOUBLE,
    PRIMARY KEY (profile_id, factor_id, horizon, dt)
);

-- 同一方案、同一起始交易日的因子与持有周期共享基准净值，建仓延迟由方案决定。
CREATE TABLE IF NOT EXISTS benchmark_daily (
    profile_id INTEGER REFERENCES backtest_profile(profile_id),
    first_dt DATE,
    benchmark VARCHAR,
    dt DATE,
    nav DOUBLE NOT NULL CHECK (isfinite(nav) AND nav > 0),
    PRIMARY KEY (profile_id, first_dt, benchmark, dt)
);
