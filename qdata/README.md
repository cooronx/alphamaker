# qdata

将网上市场数据转换为内部统一记录，保存到本地 DuckDB。首期支持沪深股票及指数，7 张表定义见 `init.sql`。

AKShare 能否替代全部来源、各字段缺口及真实样本，见 [AKShare 需求覆盖调研](AKShare需求覆盖调研.md)。

## 安装与采集

在仓库根目录执行：

```sh
python -m pip install -e './qdata[all]'
qdata sync all --start 20220101 --end 20260926
```

首次使用先在 [FTShare 账号中心](https://ftai.chat/me/profile) 注册或登录并获取 API Key，填入 `qdata/.env`：

```dotenv
FTSHARE_API_KEY=你的Key
```

程序自动读取 qdata 包目录下的 `.env`，从仓库根目录或其他目录执行均可；终端中已有的环境变量优先。`qdata/.env.example` 提供模板，实际 `.env` 已被 Git 和安装包排除。浏览器登录不会自动给 Python 请求鉴权，账号权限及额度以服务响应为准。

采集命令只提供日期即可：自动建库、获取沪深 A 股和指数列表，依次同步全部 7 张表。数据库默认保存在 `.data/qdata.duckdb`，无需先执行 `init`、选择来源或提供行业 CSV。证券范围包括来源能返回、且在所选区间上市的退市证券。

默认以 **FTShare 为主、AKShare 为辅**：证券列表与公司代码、日历、股票／指数日线、限价、全天停牌、市值、累计因子、ST／简称状态均使用 FTShare；仅申万行业历史使用 AKShare。全市场日线与因子按交易日分页拉取，因子保存区间内首个有效观测值及后续变化日，不逐股重查整段历史。BaoStock 适配器及依赖已删除。

2026-11-10 的指数旧日期样本曾返回空；用户向官方确认是数据问题、正在修复。采集仍按既定来源请求，空响应会报告未完成，不据此断言永久没有历史，也不静默切源。全量重建采用新库，不提供旧因子迁移或按窗口重新归一化。

命令显示各阶段进度，按交易日、证券或月份分批提交。部分失败会汇总错误并以非零状态退出，已成功批次保留；可以重新执行同一命令，写入保持幂等（仍会重新请求上游）。全市场多年采集需要较长时间，也受各来源覆盖和额度限制；同步完成不代表已证明供应商逐股历史无缺口。

也可以用 `python -m qdata` 替代 `qdata`。只使用某一家时可安装 `./qdata[ftshare]` 或 `./qdata[akshare]`。来源按数据集固定分工，不提供 `--source` 切换。`sync all` 当日日线失败后会跳过依赖日线的限价和停牌，市值等独立数据继续同步，最终仍报告本轮未完成。

`--db` 默认为运行目录下的 `.data/qdata.duckdb`。`--start`、`--end` 支持 `YYYY-MM-DD` 或 `YYYYMMDD`，查询区间两端都包含。结束日不能在未来。

## 单独同步某个数据集（可选）

| sync 数据集 | 内部表 | 来源 |
|---|---|---|
| security | security | FTShare |
| calendar | trade_calendar | FTShare |
| bars | daily_bar | FTShare |
| limits | daily_bar 限价字段 | FTShare |
| suspensions | daily_bar 全天停牌字段 | FTShare |
| factors | adjustment_factor | FTShare |
| status | security_status | FTShare |
| market_cap | daily_market_cap | FTShare |
| industry | industry_membership | AKShare |

```sh
# 日历不需要指定证券。
qdata sync calendar --start 2026-06-01 --end 2026-06-30

# 同步指数日线。
qdata sync bars --kind index --symbols 000300.XSHG --start 2026-06-01 --end 2026-06-30

# 同步证券全集，包含供应商实际可返回的退市证券；尚未验证全历史完整性。
qdata sync security
qdata sync bars --all --start 2026-06-23 --end 2026-06-23
qdata sync factors --all --start 2026-06-01 --end 2026-06-30

# 按日取得风险名单，再与历史简称合并为状态区间。
qdata sync status --symbols 000001.XSHE --start 2026-06-01 --end 2026-06-30
```

`--symbols` 接受多个完整代码，也兼容 `.SH/.SZ`、`sh.600000` 等格式；入库统一为 `.XSHG/.XSHE`。`--all` 使用本地证券表的同类型证券。单项同步除 `security`、`calendar` 外必须指定证券或 `--all`；`security` 不带证券参数时查询供应商全集。

限价和独立停牌同步必须先有对应日线，否则整批报错，不丢弃未关联记录。暂不支持北交所、`.CSI` 指数及分钟线。

## 行业历史

直接调用 `akshare.stock_industry_clf_hist_sw()`。该函数返回股票代码、计入日期、原始行业代码及更新日期，**不返回分类版本和一级／二级代码名称字典**。适配器会自动下载并缓存申万官方 2021 版分类字典，按字典的实际层级名称匹配一／二级分类代码，不引入 Tushare。默认字典适用于 2021-07-30 起的记录，已核验用户所需的 2022 年起范围；更早版本需要用 `--industry-map` 提供已核实的免费 CSV。缺失映射会报错，不能把当前字典套到全部历史。

可选的 CSV 字段：

```csv
industry_code,scheme_version,valid_from,valid_to,level1_code,level1_name,level2_code,level2_name
```

- `industry_code` 为 AKShare 原始行业代码，字符串保留前导零。
- `scheme_version`、`level1_code` 必填，二级代码／名称可空。
- `valid_from`、`valid_to` 是该映射适用的历史日期区间，左闭右开；空值分别表示无起始／结束限制。相同代码不同年代含义不同时必须分段。
- 一级、二级代码须统一口径，不能混用行业分类代码与行业指数代码；未知映射报错，整批不落库。

```sh
qdata sync industry --symbols 000001.XSHE --start 2014-01-01 --end 2026-06-30 --industry-map /path/to/shenwan.csv
```

已实际调用 AKShare 读取到 12933 条记录、5937 只股票，原始计入日期范围为 1990-01-01 至 2026-11-02；这些统计不证明逐股历史完整。所选 2022-01-01 至 2026-09-26 范围内，BaoStock 可返回的 5411 只股票均匹配到官方字典，共得到 5946 段行业区间；这不证明变更记录逐段无缺口。更早版本字典及来源未返回的退市股仍需另外核实。行业及风险表保存同步覆盖范围内的状态区间，不声称区间起点一定是最初事件发生日。

Python 此前下载失败的原因是站点握手未提供完整中间证书链。安装包已附带从 DigiCert 取得并核验的中间证书；采集时自动与 certifi 根证书合并到 `.data/qdata-cache/shenwan-ca.pem`，仅在该次请求期间启用，保持 TLS 校验开启。若用户已设置 `REQUESTS_CA_BUNDLE`，优先使用该配置，无需手动导出环境变量。

## 数据与写入规则

- 内部统一使用 `date`、`Decimal`、整数和布尔值；SDK DataFrame、字段名只在对应适配器中使用。批量入库对整批数据分析精度，避免默认1000行抽样漏掉高价股或大市值而溢出，金额不转为浮点数。
- 日线不复权；股票价格、成交额、市值为元，成交量为股，指数价格为点。FTShare 与 BaoStock 的平安银行 2026-06-23 日线 OHLC、成交量、成交额实测一致。
- 累计因子默认保存 FTShare `ex_adj_factor` 的原始累计尺度，不使用当日 `adj_factor`、不按每次查询重新归一为1。区间首条是实际观测基准，不声称是上市日或真实除权事件；在第一条有效记录之前不默认因子为1，不承诺上市以来完整。内部定义 `P(t)×F(t)` 及 `P(t)×F(t)/F(T)` 用于固定累计尺度和以 T 为基准的计算；它与 FTShare 另含常数项的复权 K 线是不同口径，不能混称。已有 BaoStock 因子不能直接拼接；本轮按全新数据库重建，不做旧数据迁移。
- 单项和全量共用一个写入入口，平面数据统一批量入库；每批数据拉完并校验后事务写入；单项同步整批回滚，`sync all` 按批保留已成功结果，最终报告失败项。空响应不删除数据。重复同步更新相同主键，不增加重复记录。
- 行业记录只接受 AKShare，其余事实数据只接受 FTShare，不在请求失败时自动切源。证券代码映射按来源合并；AKShare 行业附带的证券简表不能覆盖 FTShare 的完整资料。
- 行情、限价、全天停牌分别更新并记录来源。未知字段不清空已有值；有明确无限价依据才允许清除旧限价，否则保持未知。
- 复权因子及同一组历史区间禁止混用来源。历史区间局部更新保留范围外数据和已知字段；不保存公告日，属于事后历史状态。
- 证券引用、映射唯一性及跨行区间在事务写入层校验；其他主键、数值和单行约束由 DuckDB 执行。SQL 直接写入时需自行维护证券引用。
- 首期串行；`sync all` 自动分批，单项同步仍在内存中处理整个所选范围。FTShare 对临时服务错误有限重试；HTTP 429 立即报告服务端等待时间并停止本轮同步，保留已完成批次，避免按 Retry-After 静默等待数小时。

## 验证

```sh
python qdata/test_schema.py
python -m qdata.test_sync
python -m qdata.test_download
```

验证真实内存 DuckDB 建表、规范化、重复写入、来源保护、MAP 更新、事务回滚、状态区间合并、FTShare／AKShare 两家适配器的格式转换，以及仅提供日期的一键七表流程、批量写入、部分失败汇总和自动行业字典。实测证据见 `字段可用性核验.md`。

2026-11-11 已用 2025-09-01 完成小范围真实七表流程：FTShare 提供基础数据、行情、停牌、因子和状态，AKShare 提供行业；逐表核对来源通过。旧 `.data/qdata.duckdb` 已按要求清空并重建七张空表，未做旧因子迁移，也未执行多年全市场回采。历史空段、账号限额和其他上游问题仍会明确报告未完成。
