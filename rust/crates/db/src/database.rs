use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use include_dir::{Dir, include_dir};
use serde_json::{Map, Value};
use sqlx::any::AnyPoolOptions;
use sqlx::{AnyPool, Column, Row, ValueRef};
use tracing::info;

use crate::config::{DRIVER, DbConfig};

static MIGRATIONS: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/../../migrations/postgres");

#[derive(Clone)]
pub struct Database {
    pub pool: AnyPool,
    pub data_directory: PathBuf,
}

#[derive(Debug, Default, Clone)]
pub struct BackupReport {
    pub tables: usize,
    pub rows: u64,
    pub path: PathBuf,
}

impl Database {
    pub async fn connect(config: &DbConfig) -> Result<Self> {
        sqlx::any::install_default_drivers();

        let url = config.connection_url();
        let pool = AnyPoolOptions::new()
            .max_connections(config.pool_max)
            .connect(&url)
            .await
            .with_context(|| {
                format!(
                    "اتصال به پایگاه داده ({DRIVER}). مقدار DATABASE_URL و بالا بودن سرور را بررسی کنید."
                )
            })?;

        let database = Self {
            pool,
            data_directory: config.data_directory.clone(),
        };

        if config.auto_migrate {
            database.migrate().await?;
        }

        Ok(database)
    }

    pub async fn migrate(&self) -> Result<Vec<String>> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                name TEXT PRIMARY KEY,
                applied_at TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await
        .context("ساخت جدول schema_migrations")?;

        // Databases created by an earlier release have no checksum column; add
        // it in place. The checksum is what lets `migrate` notice a file that
        // was edited after it had already been applied.
        sqlx::query("ALTER TABLE schema_migrations ADD COLUMN IF NOT EXISTS checksum TEXT")
            .execute(&self.pool)
            .await
            .context("افزودن ستون checksum به schema_migrations")?;

        let rows = sqlx::query("SELECT name, checksum FROM schema_migrations")
            .fetch_all(&self.pool)
            .await
            .context("خواندن مهاجرت‌های اعمال‌شده")?;
        let applied: std::collections::HashMap<String, Option<String>> = rows
            .iter()
            .map(|row| {
                (
                    row.get::<String, _>("name"),
                    row.get::<Option<String>, _>("checksum"),
                )
            })
            .collect();

        let mut files: Vec<_> = MIGRATIONS
            .files()
            .filter(|file| {
                file.path()
                    .extension()
                    .is_some_and(|extension| extension == "sql")
            })
            .collect();
        files.sort_by_key(|file| file.path().file_name().map(|name| name.to_owned()));

        let mut newly_applied = Vec::new();
        for file in files {
            let name = file
                .path()
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| anyhow!("نام فایل مهاجرت نامعتبر است"))?
                .to_string();
            let sql = file
                .contents_utf8()
                .ok_or_else(|| anyhow!("مهاجرت {name} UTF-8 نیست"))?;
            let checksum = crate::password::sha256_hex(sql);
            if let Some(stored) = applied.get(&name) {
                if stored
                    .as_deref()
                    .is_some_and(|previous| previous != checksum)
                {
                    tracing::warn!(
                        "مهاجرت {name} پس از اعمال تغییر کرده است؛ checksum قدیمی با فایل فعلی نمی‌خواند."
                    );
                }
                continue;
            }

            info!("اعمال مهاجرت {} ({DRIVER})", name);

            let mut transaction = self.pool.begin().await.context("شروع تراکنش مهاجرت")?;
            sqlx::raw_sql(sql)
                .execute(&mut *transaction)
                .await
                .with_context(|| format!("اجرای مهاجرت {name}"))?;
            sqlx::query(
                "INSERT INTO schema_migrations (name, applied_at, checksum) VALUES ($1, $2, $3)",
            )
            .bind(&name)
            .bind(crate::password::now_iso())
            .bind(&checksum)
            .execute(&mut *transaction)
            .await
            .context("ثبت مهاجرت")?;
            transaction.commit().await.context("ثبت تراکنش مهاجرت")?;
            newly_applied.push(name);
        }

        if newly_applied.is_empty() {
            info!("پایگاه داده به‌روز است؛ مهاجرت جدیدی وجود ندارد.");
        }
        Ok(newly_applied)
    }

    pub async fn ping(&self) -> bool {
        sqlx::query("SELECT 1").fetch_one(&self.pool).await.is_ok()
    }

    pub async fn table_count(&self) -> Result<i64> {
        let row = sqlx::query(
            "SELECT COUNT(*) AS n FROM information_schema.tables
              WHERE table_schema = current_schema() AND table_type = 'BASE TABLE'",
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(row.get::<i64, _>("n"))
    }

    pub fn ensure_data_directory(&self) -> Result<()> {
        std::fs::create_dir_all(&self.data_directory)
            .with_context(|| format!("ساخت مسیر داده: {}", self.data_directory.display()))?;
        Ok(())
    }

    /// Writes every table into one JSON-lines file. The image ships no
    /// `pg_dump`, so this keeps a portable logical copy inside the volume.
    pub async fn backup_json(&self, target: &Path) -> Result<BackupReport> {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        // One REPEATABLE READ snapshot for the whole dump. Reading each table
        // from the pool separately produced backups where a row existed in one
        // table but not in the table it references.
        let mut tx = self.pool.begin().await.context("شروع تراکنش پشتیبان")?;
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await
            .context("تنظیم سطح ایزولهٔ پشتیبان")?;
        let tables = table_names_in(&mut tx).await?;
        let mut file = std::io::BufWriter::new(std::fs::File::create(target)?);

        writeln!(
            file,
            "{}",
            Value::Object(Map::from_iter([
                ("cafeflowBackup".to_string(), Value::from(1)),
                ("version".to_string(), Value::from(1)),
                ("driver".to_string(), Value::from(DRIVER)),
                (
                    "createdAt".to_string(),
                    Value::from(crate::password::now_iso())
                ),
            ]))
        )?;

        let mut report = BackupReport {
            tables: tables.len(),
            rows: 0,
            path: target.to_path_buf(),
        };

        for table in tables {
            writeln!(
                file,
                "{}",
                Value::Object(Map::from_iter([(
                    "table".to_string(),
                    Value::from(table.clone())
                )]))
            )?;
            let columns = column_types_in(&mut tx, &table).await?;
            let rows = sqlx::query(&format!(
                "SELECT {} FROM {}",
                select_list(&columns),
                quote(&table)
            ))
            .fetch_all(&mut *tx)
            .await
            .with_context(|| format!("خواندن جدول {table} برای پشتیبان"))?;
            for row in rows {
                let mut object = Map::new();
                for column in row.columns() {
                    let name = column.name();
                    object.insert(name.to_string(), column_json(&row, name));
                }
                writeln!(file, "{}", Value::Object(object))?;
                report.rows += 1;
            }
        }
        file.flush()?;
        // The snapshot is read-only; ending it with a rollback is the cheapest exit.
        tx.rollback().await.ok();
        Ok(report)
    }

    /// Loads a file written by [`Database::backup_json`]. With `force` the
    /// existing rows are removed first; otherwise tables must be empty.
    pub async fn restore_json(&self, source: &Path, force: bool) -> Result<BackupReport> {
        let contents = std::fs::read_to_string(source)
            .with_context(|| format!("خواندن فایل پشتیبان: {}", source.display()))?;
        let mut table: Option<String> = None;
        let mut report = BackupReport {
            path: source.to_path_buf(),
            ..Default::default()
        };

        let mut transaction = self.pool.begin().await.context("شروع تراکنش بازگردانی")?;
        // Disabling FK checks needs superuser, which pgrust grants to the app
        // user but a managed PostgreSQL usually does not. When it is refused,
        // the restore still runs: rows are inserted in table-name order.
        if sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *transaction)
            .await
            .is_err()
        {
            tracing::warn!(
                "session_replication_role در دسترس نیست؛ بازگردانی بدون خاموش‌کردن کلید خارجی ادامه می‌یابد."
            );
        }

        for line in contents.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let value: Value = serde_json::from_str(line)
                .with_context(|| format!("خط نامعتبر در فایل پشتیبان: {line:.80}"))?;
            if value.get("cafeflowBackup").is_some() {
                continue;
            }
            if let Some(name) = value.get("table").and_then(Value::as_str) {
                let name = name.to_string();
                if force {
                    sqlx::query(&format!("DELETE FROM {}", quote(&name)))
                        .execute(&mut *transaction)
                        .await
                        .with_context(|| format!("پاک کردن جدول {name}"))?;
                } else {
                    let row = sqlx::query(&format!("SELECT COUNT(*) AS n FROM {}", quote(&name)))
                        .fetch_one(&mut *transaction)
                        .await
                        .with_context(|| format!("جدول {name} در پایگاه داده نیست"))?;
                    let count: i64 = row.get("n");
                    if count > 0 {
                        anyhow::bail!(
                            "جدول {name} خالی نیست ({count} ردیف). با --force داده‌ها را پاک کنید."
                        );
                    }
                }
                report.tables += 1;
                table = Some(name);
                continue;
            }
            let Some(name) = table.as_deref() else {
                anyhow::bail!("ردیف بدون سرآیند جدول در فایل پشتیبان");
            };
            let object = value
                .as_object()
                .ok_or_else(|| anyhow!("ردیف جدول {name} شیء JSON نیست"))?;
            if let Some(statement) = insert_statement(name, object) {
                sqlx::query(&statement)
                    .execute(&mut *transaction)
                    .await
                    .with_context(|| format!("درج ردیف در {name}"))?;
                report.rows += 1;
            }
        }

        sqlx::query("SET LOCAL session_replication_role = origin")
            .execute(&mut *transaction)
            .await
            .ok();
        transaction.commit().await.context("ثبت بازگردانی")?;
        Ok(report)
    }
}

async fn table_names_in(tx: &mut sqlx::Transaction<'_, sqlx::Any>) -> Result<Vec<String>> {
    let rows = sqlx::query(
        "SELECT table_name::text AS table_name FROM information_schema.tables
          WHERE table_schema = current_schema()
            AND table_type = 'BASE TABLE'
            AND table_name NOT IN ('schema_migrations', '__drizzle_migrations')
          ORDER BY table_name",
    )
    .fetch_all(&mut **tx)
    .await
    .context("خواندن فهرست جدول‌ها")?;
    Ok(rows.iter().map(|row| row.get("table_name")).collect())
}

/// Column names and their PostgreSQL type, used to pick an exact text cast.
async fn column_types_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Any>,
    table: &str,
) -> Result<Vec<(String, String)>> {
    let rows = sqlx::query(
        "SELECT column_name::text AS column_name, data_type::text AS data_type
           FROM information_schema.columns
          WHERE table_schema = current_schema() AND table_name = $1
          ORDER BY ordinal_position",
    )
    .bind(table)
    .fetch_all(&mut **tx)
    .await
    .with_context(|| format!("خواندن ستون‌های {table}"))?;
    Ok(rows
        .iter()
        .map(|row| {
            (
                row.get::<String, _>("column_name"),
                row.get::<String, _>("data_type"),
            )
        })
        .collect())
}

/// `numeric` would lose precision as f64, `bytea` cannot be written as base64
/// and JSON/XML must not be re-serialized, so those columns are read as text.
fn select_list(columns: &[(String, String)]) -> String {
    if columns.is_empty() {
        return "*".to_string();
    }
    columns
        .iter()
        .map(|(name, data_type)| {
            if matches!(
                data_type.as_str(),
                "numeric" | "bytea" | "json" | "jsonb" | "xml"
            ) {
                format!("{}::text AS {}", quote(name), quote(name))
            } else {
                quote(name)
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn column_json(row: &sqlx::any::AnyRow, name: &str) -> Value {
    let raw = match row.try_get_raw(name) {
        Ok(raw) => raw,
        Err(_) => return Value::Null,
    };
    if raw.is_null() {
        return Value::Null;
    }
    if let Ok(value) = row.try_get::<i64, _>(name) {
        return Value::from(value);
    }
    if let Ok(value) = row.try_get::<bool, _>(name) {
        return Value::Bool(value);
    }
    if let Ok(value) = row.try_get::<f64, _>(name) {
        return Value::from(value);
    }
    if let Ok(value) = row.try_get::<String, _>(name) {
        return Value::String(value);
    }
    if let Ok(value) = row.try_get::<Vec<u8>, _>(name) {
        return Value::from(base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            value,
        ));
    }
    Value::Null
}

fn insert_statement(table: &str, row: &Map<String, Value>) -> Option<String> {
    if row.is_empty() {
        return None;
    }
    let columns = row
        .keys()
        .map(|column| quote(column))
        .collect::<Vec<_>>()
        .join(", ");
    let values = row.values().map(literal).collect::<Vec<_>>().join(", ");
    Some(format!(
        "INSERT INTO {} ({columns}) VALUES ({values})",
        quote(table)
    ))
}

fn literal(value: &Value) -> String {
    match value {
        Value::Null => "NULL".to_string(),
        Value::Bool(value) => {
            if *value {
                "TRUE".to_string()
            } else {
                "FALSE".to_string()
            }
        }
        Value::Number(number) => number.to_string(),
        Value::String(text) => format!("'{}'", text.replace('\'', "''")),
        other => format!("'{}'", other.to_string().replace('\'', "''")),
    }
}

fn quote(identifier: &str) -> String {
    format!("\"{}\"", identifier.replace('"', "\"\""))
}
