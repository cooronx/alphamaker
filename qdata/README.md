# qdata

将沪深 A 股和指数数据下载到本地 DuckDB，默认保存在 `../.data/qdata/qdata.duckdb`。

## 快速开始

在 `qdata/` 目录下使用 Python 3.11 或更高版本安装。

```sh
python -m venv .venv
source .venv/bin/activate
python -m pip install -e '.[all]'
cp -n .env.example .env
```

在 `.env` 中填入 FTShare 和同花顺的 API 密钥。按需修改起止日期（年月日），下载这段时间的全部数据。

```sh
qdata sync all --start 20260622 --end 20260626
```

只想下载日线、复权因子等单项数据，请看[数据说明](数据说明.md)。

## 从旧版升级

首次同步前，先停止写入并备份数据库。运行 `qdata sync code_changes` 合并同一证券的新旧代码。对换过代码的股票，用 `qdata sync factors` 重新下载覆盖回测期和预热期的复权因子。
