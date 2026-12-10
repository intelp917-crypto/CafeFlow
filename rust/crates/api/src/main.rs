use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::{Context, Result};
use cafeflow_api::{AppState, Config, build_router};
use cafeflow_db::{Database, SeedOptions};
use clap::{Parser, Subcommand};
use time::OffsetDateTime;
use tokio::net::TcpListener;
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(name = "cafeflow", version, about = "CafeFlow Rust backend")]
struct Cli {
    #[command(subcommand)]
    action: Option<Action>,
}

#[derive(Debug, Subcommand)]
enum Action {
    /// Run the HTTP server (default).
    Serve,
    /// Database maintenance commands.
    Db {
        #[command(subcommand)]
        command: DbAction,
    },
    /// Write a logical PostgreSQL backup into $CAFEFLOW_BACKUP_DIR.
    Backup,
}

#[derive(Debug, Subcommand)]
enum DbAction {
    Migrate,
    Seed,
    Setup,
    /// Write every table into one JSON-lines file in $CAFEFLOW_BACKUP_DIR.
    Backup,
    /// Load a JSON-lines backup file written by `db backup`.
    Restore {
        /// Backup file to load.
        file: PathBuf,
        /// Delete rows that are already in the database first.
        #[arg(long)]
        force: bool,
    },
}

#[tokio::main]
async fn main() {
    if let Err(error) = run().await {
        eprintln!("cafeflow: {error:#}");
        std::process::exit(1);
    }
}

async fn run() -> Result<()> {
    let cli = Cli::parse();
    init_tracing();
    match cli.action.unwrap_or(Action::Serve) {
        Action::Serve => serve().await,
        Action::Db { command } => database_command(command).await,
        Action::Backup => backup().await,
    }
}

async fn serve() -> Result<()> {
    let config = Config::from_env()?;
    let database = Database::connect(&config.db).await?;
    let state = AppState::new(database, config.clone());
    let app = build_router(state);

    let address: SocketAddr = format!("{}:{}", config.host, config.port)
        .parse()
        .with_context(|| format!("آدرس نامعتبر: {}:{}", config.host, config.port))?;
    let listener = TcpListener::bind(address)
        .await
        .with_context(|| format!("listen on {address}"))?;
    tracing::info!(
        "CafeFlow API روی http://{} آماده است (prefix={}, db={}, data={})",
        address,
        config.api_prefix,
        cafeflow_db::DRIVER,
        config.data_directory.display()
    );
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .await
    .context("اجرای HTTP server")?;
    Ok(())
}

async fn database_command(command: DbAction) -> Result<()> {
    let config = Config::from_env()?;
    let database = Database::connect(&config.db).await?;
    match command {
        DbAction::Migrate => {
            let applied = database.migrate().await?;
            println!("✅ {} مهاجرت اعمال شد.", applied.len());
        }
        DbAction::Seed => {
            let seeded = seed(&database).await?;
            println!(
                "{}",
                if seeded {
                    "✅ داده اولیه ساخته شد."
                } else {
                    "ℹ️ داده اولیه از قبل وجود دارد."
                }
            );
        }
        DbAction::Setup => {
            database.migrate().await?;
            let seeded = seed(&database).await?;
            println!(
                "{}",
                if seeded {
                    "✅ پایگاه داده آماده شد."
                } else {
                    "ℹ️ پایگاه داده از قبل آماده بود."
                }
            );
        }
        DbAction::Backup => {
            let path = backup_file(&config)?;
            let report = database.backup_json(&path).await?;
            println!(
                "✅ پشتیبان ساخته شد: {} ({} جدول، {} ردیف)",
                report.path.display(),
                report.tables,
                report.rows
            );
        }
        DbAction::Restore { file, force } => {
            let report = database.restore_json(&file, force).await?;
            println!(
                "✅ بازگردانی شد: {} ({} جدول، {} ردیف)",
                file.display(),
                report.tables,
                report.rows
            );
        }
    }
    Ok(())
}

async fn seed(database: &Database) -> Result<bool> {
    let demo_menu = env_bool("SEED_DEMO_MENU", true);
    let options = SeedOptions {
        admin_username: std::env::var("SEED_ADMIN_USERNAME")
            .unwrap_or_else(|_| "admin".to_string()),
        // Optional: without it the first admin is created through the
        // install-key wizard on /staff/login.
        admin_password: std::env::var("SEED_ADMIN_PASSWORD").unwrap_or_default(),
        demo_staff: env_bool("SEED_DEMO_STAFF", true),
        demo_menu,
    };
    let seeded = cafeflow_db::seed_database(database, &options).await?;

    // The demo catalog grew after the first release. Seeding never runs twice,
    // so an existing volume would keep its five-item menu; this fills in the
    // missing demo rows (and their photos) without touching anything edited in
    // the panel. It is skipped when the demo menu is switched off.
    if demo_menu {
        let added = cafeflow_db::apply_demo_catalog(database).await?;
        if added > 0 {
            println!("✅ {added} محصول نمایشی اضافه شد.");
        }
    }

    Ok(seeded)
}

async fn backup() -> Result<()> {
    let config = Config::from_env()?;
    let database = Database::connect(&config.db).await?;
    let target = backup_file(&config)?;
    let report = database.backup_json(&target).await?;
    println!(
        "✅ پشتیبان ساخته شد: {} ({} جدول، {} ردیف)",
        report.path.display(),
        report.tables,
        report.rows
    );
    Ok(())
}

fn backup_file(config: &Config) -> Result<PathBuf> {
    std::fs::create_dir_all(&config.backup_directory)?;
    let stamp = OffsetDateTime::now_utc()
        .format(time::macros::format_description!(
            "[year][month][day]-[hour][minute][second]"
        ))
        .context("timestamp")?;
    Ok(config
        .backup_directory
        .join(format!("cafeflow-{stamp}.jsonl")))
}

fn env_bool(name: &str, fallback: bool) -> bool {
    std::env::var(name)
        .map(|value| matches!(value.trim(), "1" | "true" | "yes" | "on"))
        .unwrap_or(fallback)
}

fn init_tracing() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("cafeflow_api=info,tower_http=info,sqlx=warn"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}
