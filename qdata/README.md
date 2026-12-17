# qdata

下载沪深 A 股和指数数据到本地 `.data/qdata.duckdb`。股票日线优先用 FTShare，同花顺补缺。

## 安装与下载

在 `qdata/` 目录下使用 Python 3.11 或更高版本安装。

```sh
python -m venv .venv
source .venv/bin/activate
python -m pip install -e '.[all]'
```

按 [.env.example](.env.example) 在 `.env` 中填写 FTShare 和同花顺的 API 密钥，然后下载指定日期范围内的全部数据。

```sh
qdata sync all --start 20260622 --end 20260626
```

[数据来源与单项下载](数据说明.md) · [数据库表结构](src/init.sql)

## 与 CQuote + 聚源的对账结论

2022-01-01 至 2026-09-26，Alpha020、025、041 共 90 个组合，累计收益平均绝对差为 **0.0429 个百分点**。仅对齐复权因子后降至 **0.0039 个百分点**。默认保留 FTShare 原始复权因子。

| 项目 | 结论 |
|---|---|
| 开高低收、成交量 | 匹配日线全部一致 |
| ST 和退市整理期 | 每日过滤数和入池数一致 |
| 成交额 | 取整差异最大 1 元，保留原值 |
| 涨跌停 | 10 条限价未知，禁止成交。35 条注册制新股记录按首五日无限价处理 |
| 零成交行情 | 含预热和标签期，少 510 条，暂不补价 |
