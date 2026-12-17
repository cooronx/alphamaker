-- qdata / DuckDB。价格为不复权价；金额为人民币元；成交量为股。
-- 公告日不落库。历史区间统一为 [effective_date, valid_to)。
-- DuckDB 含 MAP 的父表被外键引用时不能更新；证券引用由事务写入层校验。
-- 建表及增量升级均可重复执行。

CREATE TABLE IF NOT EXISTS security (
    security_id VARCHAR PRIMARY KEY,
    symbol VARCHAR NOT NULL,
    code VARCHAR NOT NULL CHECK (regexp_full_match(code, '[0-9]{6}')),
    market VARCHAR NOT NULL CHECK (market IN ('XSHG', 'XSHE')),
    instrument_type VARCHAR NOT NULL CHECK (instrument_type IN ('stock', 'index')),
    name VARCHAR CHECK (length(trim(name)) > 0),
    board VARCHAR CHECK (board IN ('main', 'star', 'chinext')),
    listed_date DATE,
    delisted_date DATE,
    source_codes MAP(VARCHAR, STRUCT(symbol VARCHAR, company_code VARCHAR)) NOT NULL DEFAULT map(),
    source VARCHAR NOT NULL CHECK (length(trim(source)) > 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    UNIQUE (instrument_type, symbol),
    UNIQUE (instrument_type, market, code),
    CHECK (symbol = code || '.' || market),
    CHECK (starts_with(security_id, instrument_type || ':')),
    CHECK (instrument_type = 'stock' OR board IS NULL),
    CHECK (listed_date IS NULL OR delisted_date IS NULL OR delisted_date >= listed_date)
);

-- 主表保留当前代码。历史代码的右端不含当日，实际交易日与代码有效期分开。
CREATE TABLE IF NOT EXISTS security_symbol_history (
    security_id VARCHAR NOT NULL,
    instrument_type VARCHAR NOT NULL CHECK (instrument_type IN ('stock','index')),
    symbol VARCHAR NOT NULL CHECK (regexp_full_match(symbol, '[0-9]{6}[.](XSHG|XSHE)')),
    valid_from DATE,
    valid_to DATE,
    first_trade_date DATE,
    last_trade_date DATE,
    source VARCHAR NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    PRIMARY KEY (instrument_type, symbol),
    UNIQUE (security_id, valid_from),
    CHECK (starts_with(security_id, instrument_type || ':')),
    CHECK (valid_from < valid_to),
    CHECK (first_trade_date >= valid_from AND first_trade_date < valid_to),
    CHECK (last_trade_date >= valid_from AND last_trade_date < valid_to),
    CHECK (first_trade_date <= last_trade_date)
);

CREATE TABLE IF NOT EXISTS trade_calendar (
    market VARCHAR NOT NULL CHECK (market IN ('XSHG', 'XSHE')),
    calendar_date DATE NOT NULL,
    is_open BOOLEAN NOT NULL,
    source VARCHAR NOT NULL CHECK (length(trim(source)) > 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    PRIMARY KEY (market, calendar_date)
);

CREATE TABLE IF NOT EXISTS daily_bar (
    security_id VARCHAR NOT NULL,
    trade_date DATE NOT NULL,
    open DECIMAL(20,6) NOT NULL CHECK (open > 0),
    high DECIMAL(20,6) NOT NULL CHECK (high > 0),
    low DECIMAL(20,6) NOT NULL CHECK (low > 0),
    close DECIMAL(20,6) NOT NULL CHECK (close > 0),
    volume BIGINT CHECK (volume >= 0),
    amount DECIMAL(28,4) CHECK (amount >= 0),
    is_suspended BOOLEAN,
    suspension_source VARCHAR,
    has_price_limit BOOLEAN,
    limit_up DECIMAL(20,6),
    limit_down DECIMAL(20,6),
    price_limit_source VARCHAR,
    source VARCHAR NOT NULL CHECK (length(trim(source)) > 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    PRIMARY KEY (security_id, trade_date),
    CHECK (high >= greatest(open, close, low) AND low <= least(open, close, high)),
    CHECK (
        (is_suspended IS NULL AND suspension_source IS NULL)
        OR (is_suspended IS NOT NULL AND suspension_source IS NOT NULL
            AND length(trim(suspension_source)) > 0)
    ),
    CHECK (CASE
        WHEN has_price_limit IS TRUE THEN
            limit_up IS NOT NULL AND limit_down IS NOT NULL
            AND limit_down > 0 AND limit_up >= limit_down
            AND price_limit_source IS NOT NULL AND length(trim(price_limit_source)) > 0
        WHEN has_price_limit IS FALSE THEN
            limit_up IS NULL AND limit_down IS NULL
            AND price_limit_source IS NOT NULL AND length(trim(price_limit_source)) > 0
        ELSE limit_up IS NULL AND limit_down IS NULL AND price_limit_source IS NULL
    END),
    CHECK (starts_with(security_id, 'stock:')
        OR (is_suspended IS NULL AND has_price_limit IS NULL))
);

-- FTShare stk_limit 的除权参考价，和上一交易日的实际收盘价含义不同。
ALTER TABLE daily_bar ADD COLUMN IF NOT EXISTS pre_close DECIMAL(20,6);

-- 停牌名单独立于价格。daily_bar 保留兼容字段，旧库首次升级时回填。
CREATE TABLE IF NOT EXISTS daily_suspension (
    security_id VARCHAR NOT NULL CHECK (starts_with(security_id, 'stock:')),
    trade_date DATE NOT NULL,
    is_suspended BOOLEAN NOT NULL,
    suspension_source VARCHAR NOT NULL CHECK (length(trim(suspension_source)) > 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    PRIMARY KEY (security_id, trade_date)
);
INSERT INTO daily_suspension
SELECT security_id, trade_date, is_suspended, suspension_source, updated_at FROM daily_bar
WHERE is_suspended IS NOT NULL AND NOT EXISTS (SELECT 1 FROM daily_suspension);

-- 默认保存 FTShare 原始累计尺度；首条是有效观测基准，不推定上市日或基准为1。
CREATE TABLE IF NOT EXISTS adjustment_factor (
    security_id VARCHAR NOT NULL,
    ex_date DATE NOT NULL,
    cumulative_factor DECIMAL(38,18) NOT NULL CHECK (cumulative_factor > 0),
    source VARCHAR NOT NULL CHECK (length(trim(source)) > 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    PRIMARY KEY (security_id, ex_date),
    CHECK (starts_with(security_id, 'stock:'))
);

CREATE TABLE IF NOT EXISTS security_status (
    security_id VARCHAR NOT NULL,
    effective_date DATE NOT NULL,
    valid_to DATE,
    risk_status VARCHAR CHECK (risk_status IN ('normal', 'st', 'star_st', 'other')),
    name VARCHAR CHECK (length(trim(name)) > 0),
    source VARCHAR NOT NULL CHECK (length(trim(source)) > 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    PRIMARY KEY (security_id, effective_date),
    CHECK (starts_with(security_id, 'stock:')),
    CHECK (valid_to IS NULL OR valid_to > effective_date),
    CHECK (risk_status IS NOT NULL OR name IS NOT NULL)
);

-- 旧库未重采历史简称时保留未知，不能默认视为正常。
ALTER TABLE security_status ADD COLUMN IF NOT EXISTS is_delisting BOOLEAN;

CREATE TABLE IF NOT EXISTS daily_market_cap (
    security_id VARCHAR NOT NULL,
    trade_date DATE NOT NULL,
    total_market_cap DECIMAL(28,4) NOT NULL CHECK (total_market_cap > 0),
    source VARCHAR NOT NULL CHECK (length(trim(source)) > 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    PRIMARY KEY (security_id, trade_date),
    CHECK (starts_with(security_id, 'stock:'))
);

CREATE TABLE IF NOT EXISTS industry_membership (
    security_id VARCHAR NOT NULL,
    scheme VARCHAR NOT NULL CHECK (scheme = 'shenwan'),
    scheme_version VARCHAR NOT NULL CHECK (length(trim(scheme_version)) > 0),
    effective_date DATE NOT NULL,
    valid_to DATE,
    level1_code VARCHAR NOT NULL CHECK (length(trim(level1_code)) > 0),
    level1_name VARCHAR CHECK (length(trim(level1_name)) > 0),
    level2_code VARCHAR CHECK (length(trim(level2_code)) > 0),
    level2_name VARCHAR CHECK (length(trim(level2_name)) > 0),
    source VARCHAR NOT NULL CHECK (length(trim(source)) > 0),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT current_timestamp,
    PRIMARY KEY (security_id, scheme, scheme_version, effective_date),
    CHECK (starts_with(security_id, 'stock:')),
    CHECK (valid_to IS NULL OR valid_to > effective_date),
    CHECK (level2_code IS NOT NULL OR level2_name IS NULL)
);

-- 首条沿用原始观测尺度。增量同步可能重复保存相同累计值，不能重复除权。
-- 缺少事件日参考价或上一条收盘价时，后续累计值也不可用。
CREATE OR REPLACE VIEW reference_adjustment AS
WITH events AS (
    SELECT security_id, ex_date, cumulative_factor,
           lag(cumulative_factor) OVER (PARTITION BY security_id ORDER BY ex_date) AS prior_factor
    FROM adjustment_factor
), prices AS (
    SELECT security_id, trade_date, pre_close,
           lag(close) OVER (PARTITION BY security_id ORDER BY trade_date) AS prior_close
    FROM daily_bar WHERE starts_with(security_id, 'stock:')
), steps AS (
    SELECT e.security_id, ex_date, cumulative_factor, prior_close, pre_close,
           CASE WHEN prior_factor IS NULL THEN cumulative_factor::DOUBLE
                WHEN prior_factor = cumulative_factor THEN 1.0
                WHEN pre_close > 0 THEN prior_close / pre_close END AS step
    FROM events e LEFT JOIN prices p ON e.security_id=p.security_id AND e.ex_date=p.trade_date
)
SELECT security_id, ex_date, cumulative_factor, prior_close, pre_close,
       CASE WHEN count(*) OVER w = count(step) OVER w THEN product(step) OVER w END AS reference_factor
FROM steps
WINDOW w AS (PARTITION BY security_id ORDER BY ex_date ROWS UNBOUNDED PRECEDING);
