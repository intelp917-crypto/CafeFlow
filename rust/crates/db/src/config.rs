use std::path::PathBuf;

use anyhow::{Context, Result};

/// CafeFlow has one database mode: PostgreSQL. The bundled image runs pgrust
/// (a Postgres-compatible server written in Rust) on `127.0.0.1`.
pub const DRIVER: &str = "postgres";

#[derive(Debug, Clone)]
pub struct DbConfig {
    /// PostgreSQL connection string, for example
    /// `postgresql://cafeflow:secret@127.0.0.1:5439/cafeflow`.
    pub database_url: String,
    /// Optional schema that holds every CafeFlow table. Tests use one schema
    /// per case so they can run in parallel against a shared server.
    pub search_path: Option<String>,
    pub pool_max: u32,
    pub auto_migrate: bool,
    pub data_directory: PathBuf,
}

impl DbConfig {
    pub fn from_env() -> Result<Self> {
        let database_url = std::env::var("DATABASE_URL")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
            .context(
                "DATABASE_URL تنظیم نشده است؛ CafeFlow فقط با PostgreSQL (pgrust) کار می‌کند. \
                 نمونه: postgresql://cafeflow:secret@127.0.0.1:5439/cafeflow",
            )?;

        let search_path = std::env::var("DATABASE_SCHEMA")
            .ok()
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());

        let data_directory = std::env::var_os("CAFEFLOW_DATA_DIR")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("data"));
        let data_directory = absolute(&data_directory)?;

        let pool_max = std::env::var("DB_POOL_MAX")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .filter(|value| *value > 0)
            .unwrap_or(10);

        let auto_migrate = std::env::var("DB_AUTO_MIGRATE")
            .map(|value| matches!(value.trim(), "1" | "true" | "yes" | "on"))
            .unwrap_or(true);

        Ok(Self {
            database_url,
            search_path,
            pool_max,
            auto_migrate,
            data_directory,
        })
    }

    /// Connection string handed to the pool. A schema is applied through the
    /// `options` startup parameter so every pooled connection sees it.
    pub fn connection_url(&self) -> String {
        let Some(schema) = self
            .search_path
            .as_deref()
            .filter(|schema| !schema.is_empty())
        else {
            return self.database_url.clone();
        };
        let separator = if self.database_url.contains('?') {
            '&'
        } else {
            '?'
        };
        format!(
            "{}{separator}options=-c%20search_path%3D{}",
            self.database_url,
            encode(schema)
        )
    }
}

fn encode(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(byte as char)
            }
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

fn absolute(path: &std::path::Path) -> Result<PathBuf> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    let cwd = std::env::current_dir().context("خواندن مسیر جاری")?;
    Ok(cwd.join(path))
}
