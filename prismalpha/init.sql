-- 1. 因子元信息表
CREATE TABLE IF NOT EXISTS factor_meta
(
    factor_id   UUID DEFAULT uuid() PRIMARY KEY,
    factor_name VARCHAR NOT NULL UNIQUE CHECK (regexp_full_match(factor_name, '[a-z0-9_]+[.][a-z0-9_]+')),
    start_date  DATE NOT NULL,
    end_date    DATE NOT NULL,
    updated_at  TIMESTAMP DEFAULT current_timestamp NOT NULL
);

-- 2. 因子数据表
CREATE TABLE IF NOT EXISTS factor_data
(
    factor_id  UUID NOT NULL,
    dt         DATE NOT NULL,
    symbol     VARCHAR NOT NULL,
    value      DOUBLE NOT NULL,
    updated_at TIMESTAMP DEFAULT current_timestamp NOT NULL
);

-- 因子当前计算口径；旧库原有数据没有此记录，必须完整重算后才能用于新训练。
CREATE TABLE IF NOT EXISTS factor_version
(
    factor_id UUID PRIMARY KEY,
    formula_version VARCHAR NOT NULL,
    calculation_config VARCHAR NOT NULL,
    code_version VARCHAR NOT NULL
);

-- 区分未计算日期与全空截面，并记录每次写入所用的完整构建。
CREATE TABLE IF NOT EXISTS factor_day
(
    factor_id UUID NOT NULL,
    dt DATE NOT NULL,
    value_count BIGINT NOT NULL,
    build_version VARCHAR NOT NULL,
    PRIMARY KEY (factor_id, dt)
);
