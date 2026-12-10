//! Database access, migrations and auth persistence for CafeFlow.
//!
//! CafeFlow has a single database mode: PostgreSQL. The shipped image runs
//! pgrust (a Postgres-compatible server written in Rust) next to the API.

mod auth_repository;
mod config;
mod database;
mod password;
mod seed;

pub mod testing;

pub use auth_repository::{AuditEntry, AuthSession, SessionRow, UserRow};
pub use config::{DRIVER, DbConfig};
pub use database::{BackupReport, Database};
pub use password::{
    create_token, hash_password, now_iso, now_iso_after_minutes, sha256_hex, verify_password,
};
pub use seed::{SeedOptions, apply_demo_catalog, is_seeded, seed_database};
