# qdata

将沪深 A 股和指数数据同步到本地 DuckDB。可编辑安装后，默认数据库为仓库根目录下的 `.data/qdata.duckdb`，首次同步自动建库。

[数据项、来源与注意事项](数据说明.md) · [数据库表结构](src/init.sql)

## 建议时间范围

- **全量采集**从 2021-07-30 到最近一个数据已更新的交易日。当前申万行业字典仅支持该日起的历史，其他数据项可单独向前补采。
- **正式回测**从 2022-01-01 起，2021 年下半年的数据用于滚动因子预热。
- **250 个交易日的因子**需要更长的预热期。若从 2022 年初开始回测，建议从 2020 年 12 月起单独补采股票日线和复权因子，并逐股确认有效观测数满 250 条。

以上是建议区间，实际覆盖仍需按证券和数据项核验。

## 安装与配置

使用 Python 3.11 或更高版本，在仓库根目录执行安装命令。

```sh
python -m venv .venv
source .venv/bin/activate
python -m pip install -e '.[all]'
```

参照 [.env.example](.env.example) 在仓库根目录的 `.env` 中配置 [FTShare](https://ftai.chat/me/profile) 的 `FTSHARE_API_KEY` 和[同花顺](https://fuyao.aicubes.cn/)的 `HITHINK_FINANCE_API_KEY`。

## 常用命令

```sh
# 同步全部七张表
qdata sync all --start 20260622 --end 20260626
```

[单项同步示例](数据说明.md#单项同步)

```sh
# 只读核对本地指数日线与同花顺行情
qdata check-index --symbols 000300.SH --start 20260622 --end 20260626
```

日期包含首尾两天，支持 `YYYYMMDD` 和 `YYYY-MM-DD`。用 `--db 路径` 指定其他数据库。

`sync all` 分批提交。失败时保留已完成批次，可重跑同一命令补采。更多参数见 `qdata sync --help`。

股票日线优先使用 FTShare 未复权行情。全市场按交易日拉取，指定股票按年拉取。已退市证券仅使用 FTShare，其他股票上市区间内缺失的证券日由同花顺补采，两边都缺失时报告缺口，不填造价格。FTShare 请求失败或限额会报错。重跑相同日期可将旧的同花顺行情更新为 FTShare，补采不会覆盖已有 FTShare 行情。来源见 `daily_bar.source`。单独运行 `sync bars --all` 前请确保证券主表已包含退市股票。需要配套限价与停牌时使用 `sync all`。

中航成飞换码前使用 `300114.XSHE`，自 2025-02-17 起使用 `302132.XSHE`。跨换码日指定股票时请同时传入两个代码。旧库先运行 `sync security` 补齐历史代码。同步不会删除旧库已存在的重复日线。

涨跌停价来自 FTShare。若 `stk_limit` 明确返回上下限均为 `null`，且交易日历确认处于注册制新股上市前五个交易日，写入 `has_price_limit=false`。按上市日判断，科创板从 2019-07-22、创业板从 2020-08-24、主板从 2023-04-10 起适用。除下述退市整理首日例外，上下限齐全时保留原价。缺行、单边缺价或无法确认的空值不覆盖已有数据，首次同步时保持未知。

退市整理期由 FTShare `namechange` 历史简称以“退市”开头或以“退”结尾识别。`security_status.is_delisting` 与原始 `risk_status` 分开保存。以简称生效日及交易日历判断整理首日，补采不会重置首日。首日上下限明确双空，或接口给出有效边界但当日有成交且开盘已越界时，写入无限价。旧规过渡股票的有效限价保留。后续交易日仍按原始数据处理。未提供公告时间，按简称生效日判断。

旧库升级只加列，历史值保留 NULL。重新同步 `status` 和 `limits` 或运行对应日期的 `sync all` 后应用规则。两个入口共享本轮的历史简称缓存。

## PrismAlpha 退市整理期过滤

在回测 TOML 中单独设置股票池选项，或在命令行传入 `--exclude-delisting true`。qdata 和聚源均默认排除全部退市整理期股票，ST 开关保持独立。旧 qdata 库需要升级并重采历史状态，临时关闭可用 `--exclude-delisting false`。启用后会屏蔽全部板块退市整理期的信号输入，保留持仓估值和收益标签。

```toml
[universe]
exclude_st = true
exclude_delisting = true
```

## 在 PrismAlpha 中选择复权口径

在回测 TOML 中设置输入库和复权口径，路径相对于 TOML 文件所在目录。

```toml
[duckdb_qdata]
path = "../qdata/.data/qdata.duckdb"
adjustment = "reference"
```

- 默认值 `raw` 读取 FTShare 原始累计因子 `adjustment_factor.cumulative_factor`。
- `reference` 读取视图 `reference_adjustment.reference_factor`。第一条记录以原始累计值为基准。原始因子变化时，将上次累计值乘以该证券上一条日线的收盘价，再除以当日 FTShare `stk_limit.pre_close`。原始累计值没有变化时不重复复权。

`sync all` 和 `sync limits` 会将参考价写入 `daily_bar.pre_close`。旧库运行 `qdata init --db 路径` 可添加列和视图，历史参考价需重新同步。若某个变动日缺少参考价或上次收盘价，视图会从该日起返回空值。PrismAlpha 对所用证券报错并给出日期，补齐行情或参考价后视图会自动重算。

例如，已有工商银行日线和原始因子时，可单独补采除息日参考价。

```sh
qdata sync limits --symbols 601398.SH --start 20240716 --end 20240716
```

## 与 CQuote + 聚源的对账结论

2022-01-01 至 2026-09-26，使用 Alpha020、Alpha025、Alpha041 回测。90 个组合的累计收益平均绝对差为 **0.0429 个百分点**，仅对齐复权因子后降至 **0.0039 个百分点**。默认保留 FTShare 原始复权因子（`raw`）。

| 项目 | 核对结果与处理 |
|---|---|
| 开高低收、成交量 | 匹配日线全部一致。 |
| ST 和退市整理期 | 两边每日过滤数和入池数一致。 |
| 成交额 | 最大差 1 元，主要来自上游取整，保留原值。 |
| 涨跌停 | 信号期内 10 条限价未知，继续禁止成交。另有 35 条注册制新股日线与 CQuote 不同，保留上市后的前五个交易日无限价规则。 |
| 零成交行情 | 含预热和收益标签期，qdata 少 510 条，均无成交，暂不补价。 |

## 本地测试

```sh
python -m test.test_schema
python -m test.test_sync
python -m test.test_download
```
