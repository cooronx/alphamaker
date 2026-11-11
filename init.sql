-- 1. 因子元信息表
CREATE TABLE IF NOT EXISTS factor_meta
(
    factor_id   UUID DEFAULT uuid() PRIMARY KEY,
    factor_name VARCHAR NOT NULL UNIQUE,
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
    updated_at TIMESTAMP DEFAULT current_timestamp NOT NULL,
    PRIMARY KEY (factor_id, dt, symbol)
);
