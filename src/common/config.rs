//! 本地 TOML 连接配置；不派生 Debug，避免日志泄露口令。

use std::{fs, io, path::Path, time::Duration};

use serde::Deserialize;

#[derive(Deserialize)]
pub struct DatabaseConfig {
    db_gildata: GildataConfig,
    ckdb_cquote: CquoteConfig,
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
struct CquoteConfig {
    host: String,
    http_port: u16,
    dbname: String,
    username: String,
    pass: String,
}

impl DatabaseConfig {
    pub fn load(path: impl AsRef<Path>) -> io::Result<Self> {
        Self::parse(&fs::read_to_string(path)?)
    }

    fn parse(text: &str) -> io::Result<Self> {
        // TOML 的原始错误包含源文件片段，不能直接输出可能含口令的错误。
        let config: Self = toml::from_str(text).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid database TOML config or missing fields",
            )
        })?;
        if config.db_gildata.port == 0
            || config.ckdb_cquote.http_port == 0
            || [
                &config.db_gildata.host,
                &config.db_gildata.database,
                &config.db_gildata.name,
                &config.ckdb_cquote.host,
                &config.ckdb_cquote.dbname,
                &config.ckdb_cquote.username,
            ]
            .iter()
            .any(|value| value.trim().is_empty())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid database host, name or port",
            ));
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
        let config = &self.ckdb_cquote;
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
        for bad in [
            text.replace("3306", "0"),
            text.replace("8123", "70000"),
            text.replace("'private'", "'private"),
        ] {
            let error = DatabaseConfig::parse(&bad).err().unwrap().to_string();
            assert!(!error.contains("private") && !error.contains("a$b"));
        }
    }
}
