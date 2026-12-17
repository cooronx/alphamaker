# qdata

将沪深 A 股和指数数据同步到本地 DuckDB。可编辑安装后，默认数据库为仓库根目录下的 `.data/qdata.duckdb`，首次同步自动建库。

[数据项、来源与注意事项](数据说明.md) · [数据库表结构](src/qdata/init.sql)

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

## 本地测试

```sh
python -m test.test_schema
python -m test.test_sync
python -m test.test_download
```
