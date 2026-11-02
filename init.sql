CREATE DATABASE IF NOT EXISTS factordb;

-- 1. 因子元信息表
CREATE TABLE IF NOT EXISTS factordb.factor_meta
(
    factor_id   UUID DEFAULT generateUUIDv4() COMMENT '因子唯一ID（UUIDv4，由 ClickHouse 生成）',
    factor_name String                       COMMENT '因子名称',
    start_date  Date                         COMMENT '数据开始日期',
    end_date    Date                         COMMENT '数据结束日期',
    updated_at  DateTime DEFAULT now()       COMMENT '更新时间'
)
ENGINE = ReplacingMergeTree(updated_at)
ORDER BY (factor_id);

-- 2. 因子数据表
CREATE TABLE IF NOT EXISTS factordb.factor_data
(
    factor_id  UUID                   COMMENT '因子唯一ID（关联 factor_meta.factor_id）',
    dt         Date                   COMMENT '交易日期',
    symbol     LowCardinality(String) COMMENT '标的代码，例如 000001.XSHE',
    value      Float64                COMMENT '因子值',
    updated_at DateTime DEFAULT now() COMMENT '写入时间'
)
ENGINE = ReplacingMergeTree(updated_at)
PARTITION BY toYear(dt)
ORDER BY (factor_id, dt, symbol);