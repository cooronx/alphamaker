//! 本地 TOML 连接配置；不派生 Debug，避免日志泄露口令。

use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, anyhow, ensure};
use duckdb::Connection;
use serde::Deserialize;

#[derive(Deserialize)]
pub struct DatabaseConfig {
    db_gildata: GildataConfig,
    ckdb_cquote: CkdbConfig,
    /// DuckDB 因子库；仅 `backtest --save` 需要，普通回测可以省略。
    #[serde(default)]
    duckdb_factor: Option<DuckdbConfig>,
}

#[derive(Deserialize)]
struct GildataConfig {
    host: String,
    port: u16,
    database: String,
    name: String,
    pass: String,
}

#[derive(Deserialize)]
struct CkdbConfig {
    host: String,
    http_port: u16,
    dbname: String,
    username: String,
    pass: String,
}

#[derive(Deserialize)]
struct DuckdbConfig {
    path: PathBuf,
}

impl DatabaseConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = fs::read_to_string(path)
            .with_context(|| format!("failed to read database config {}", path.display()))?;
        let mut config = Self::parse(&text)
            .with_context(|| format!("failed to parse database config {}", path.display()))?;
        if let Some(factor) = &mut config.duckdb_factor
            && factor.path.is_relative()
        {
            let base = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            factor.path = base.join(&factor.path);
        }
        Ok(config)
    }

    fn parse(text: &str) -> Result<Self> {
        // TOML 的原始错误包含源文件片段，不能直接输出可能含口令的错误。
        let config: Self = toml::from_str(text)
            .map_err(|_| anyhow!("invalid database TOML config or missing fields"))?;
        ensure!(
            config.db_gildata.port != 0
                && config.ckdb_cquote.http_port != 0
                && [
                    &config.db_gildata.host,
                    &config.db_gildata.database,
                    &config.db_gildata.name,
                    &config.ckdb_cquote.host,
                    &config.ckdb_cquote.dbname,
                    &config.ckdb_cquote.username,
                ]
                .iter()
                .all(|value| !value.trim().is_empty()),
            "invalid database host, name or port"
        );
        if let Some(factor) = &config.duckdb_factor {
            ensure!(
                !factor.path.to_string_lossy().trim().is_empty(),
                "invalid [duckdb_factor] path"
            );
        }
        Ok(config)
    }

    pub fn gildata_opts(&self) -> mysql::OptsBuilder {
        let config = &self.db_gildata;
        mysql::OptsBuilder::new()
            .ip_or_hostname(Some(config.host.clone()))
            .tcp_port(config.port)
            .db_name(Some(config.database.clone()))
            .user(Some(config.name.clone()))
            .pass(Some(config.pass.clone()))
            .tcp_connect_timeout(Some(Duration::from_secs(10)))
            .read_timeout(Some(Duration::from_secs(120)))
    }

    /// clickhouse Rust 客户端使用 HTTP；原生协议 port 保留给其他客户端。
    pub fn cquote_client(&self) -> clickhouse::Client {
        Self::ck_client(&self.ckdb_cquote)
    }

    /// 打开 DuckDB 因子库并按根目录 `init.sql` 初始化表结构。
    pub fn factor_connection(&self) -> Result<Connection> {
        let config = self
            .duckdb_factor
            .as_ref()
            .context("missing [duckdb_factor] config required by --save")?;
        if let Some(parent) = config
            .path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent).with_context(|| {
                format!(
                    "failed to create factor database directory {}",
                    parent.display()
                )
            })?;
        }
        let connection = Connection::open(&config.path)
            .with_context(|| format!("failed to open factor database {}", config.path.display()))?;
        connection
            .execute_batch(include_str!("../../init.sql"))
            .context("failed to initialize DuckDB factor tables")?;
        Ok(connection)
    }

    fn ck_client(config: &CkdbConfig) -> clickhouse::Client {
        clickhouse::Client::default()
            .with_url(format!("http://{}:{}", config.host, config.http_port))
            .with_database(&config.dbname)
            .with_user(&config.username)
            .with_password(&config.pass)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn toml_preserves_literal_passwords_and_errors_do_not_disclose_them() {
        let text = r#"
[db_gildata]
host = "localhost"
port = 3306
database = "gildata"
name = "test"
pass = 'a$b+c(d)*e=f'
[ckdb_cquote]
host = "localhost"
port = 9000
http_port = 8123
dbname = "cquote"
username = "test"
pass = 'private'
"#;
        let config = DatabaseConfig::parse(text).unwrap();
        assert_eq!(config.db_gildata.pass, "a$b+c(d)*e=f");
        assert_eq!(config.ckdb_cquote.http_port, 8123);
        assert!(config.factor_connection().is_err());
        for bad in [
            text.replace("3306", "0"),
            text.replace("8123", "70000"),
            text.replace("'private'", "'private"),
        ] {
            let error = DatabaseConfig::parse(&bad)
                .err()
                .unwrap()
                .context("failed to parse database config");
            for rendered in [
                error.to_string(),
                format!("{error:#}"),
                format!("{error:?}"),
            ] {
                assert!(!rendered.contains("private") && !rendered.contains("a$b"));
            }
        }
    }

    #[test]
    fn factor_connection_is_optional_and_validated_when_present() {
        let base = r#"
[db_gildata]
host = "localhost"
port = 3306
database = "gildata"
name = "test"
pass = "test"
[ckdb_cquote]
host = "localhost"
http_port = 8123
dbname = "cquote"
username = "test"
pass = "test"
"#;
        assert!(
            DatabaseConfig::parse(base)
                .unwrap()
                .factor_connection()
                .is_err()
        );
        let text = format!(
            r#"{base}
[duckdb_factor]
path = ".data/factordb.duckdb"
"#
        );
        let config = DatabaseConfig::parse(&text).unwrap();
        assert_eq!(
            config.duckdb_factor.unwrap().path,
            PathBuf::from(".data/factordb.duckdb")
        );
        assert!(
            DatabaseConfig::parse(
                &text.replace("path = \".data/factordb.duckdb\"", "path = \" \"")
            )
            .is_err()
        );
    }
}
