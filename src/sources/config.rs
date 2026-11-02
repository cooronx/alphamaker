//! 本地 TOML 连接配置；不派生 Debug，避免日志泄露口令。

use std::{fs, path::Path, time::Duration};

use anyhow::{Context, Result, anyhow, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct DatabaseConfig {
    db_gildata: GildataConfig,
    ckdb_cquote: CkdbConfig,
    /// 因子库；仅 `backtest --save` 需要，普通回测可以省略。
    #[serde(default)]
    ckdb_factor: Option<CkdbConfig>,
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

impl DatabaseConfig {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = fs::read_to_string(path)
            .with_context(|| format!("failed to read database config {}", path.display()))?;
        Self::parse(&text)
            .with_context(|| format!("failed to parse database config {}", path.display()))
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
        if let Some(factor) = &config.ckdb_factor {
            ensure!(
                factor.http_port != 0
                    && [&factor.host, &factor.dbname, &factor.username]
                        .iter()
                        .all(|value| !value.trim().is_empty()),
                "invalid [ckdb_factor] host, name or port"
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

    /// 因子库客户端；只有显式配置 `[ckdb_factor]` 时可用。
    pub fn factor_client(&self) -> Result<clickhouse::Client> {
        let config = self
            .ckdb_factor
            .as_ref()
            .context("missing [ckdb_factor] config required by --save")?;
        Ok(Self::ck_client(config))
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
        assert!(config.factor_client().is_err());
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
                .factor_client()
                .is_err()
        );
        let text = format!(
            r#"{base}
[ckdb_factor]
host = "localhost"
http_port = 8123
dbname = "factordb"
username = "default"
pass = ""
"#
        );
        assert!(
            DatabaseConfig::parse(&text)
                .unwrap()
                .factor_client()
                .is_ok()
        );
        for bad in [
            text.replace("factordb", " "),
            text.replace("username = \"default\"", "username = \" \""),
        ] {
            assert!(DatabaseConfig::parse(&bad).is_err());
        }
    }
}
