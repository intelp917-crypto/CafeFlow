//! Helpers that let the integration tests share one PostgreSQL server.
//!
//! Every test gets its own schema, so tests can run in parallel and do not
//! touch each other's rows. Set `CAFEFLOW_TEST_DATABASE_URL` (or
//! `DATABASE_URL`) to a database where the test user may create schemas.

use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{Context, Result};

use crate::config::DbConfig;
use crate::database::Database;

static COUNTER: AtomicU64 = AtomicU64::new(0);

pub fn test_database_url() -> Result<String> {
    let url = std::env::var("CAFEFLOW_TEST_DATABASE_URL")
        .or_else(|_| std::env::var("DATABASE_URL"))
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .context(
            "تست‌ها به یک PostgreSQL در حال اجرا نیاز دارند. \
             CAFEFLOW_TEST_DATABASE_URL را تنظیم کنید؛ \
             نمونه: postgresql://cafeflow:secret@127.0.0.1:5439/cafeflow",
        )?;
    Ok(url)
}

/// Connects to a fresh schema that is migrated and ready for one test.
pub async fn database_for_test(label: &str) -> Result<Database> {
    let database_url = test_database_url()?;
    let schema = format!("{}_{}_{}", sanitize(label), std::process::id(), unique());

    let admin = Database::connect(&DbConfig {
        database_url: database_url.clone(),
        search_path: None,
        pool_max: 1,
        auto_migrate: false,
        data_directory: std::env::temp_dir(),
    })
    .await?;
    sqlx::query(&format!("CREATE SCHEMA IF NOT EXISTS \"{schema}\""))
        .execute(&admin.pool)
        .await
        .with_context(|| format!("ساخت schema تست {schema}"))?;
    drop(admin);

    let database = Database::connect(&DbConfig {
        database_url,
        search_path: Some(schema),
        pool_max: 4,
        auto_migrate: true,
        data_directory: std::env::temp_dir(),
    })
    .await?;
    Ok(database)
}

fn unique() -> u64 {
    let count = COUNTER.fetch_add(1, Ordering::SeqCst);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.subsec_nanos() as u64)
        .unwrap_or_default();
    count * 1_000 + nanos % 1_000
}

fn sanitize(label: &str) -> String {
    let lower = label.to_ascii_lowercase();
    let mut cleaned: String = lower
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() {
                character
            } else {
                '_'
            }
        })
        .collect();
    cleaned.truncate(24);
    if cleaned.is_empty() {
        cleaned.push_str("case");
    }
    cleaned
}
