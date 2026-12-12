//! Embed migrations without SQLx's multi-database procedural macro graph.
//! SQLx still resolves names/order/transaction flags and computes all checksums.
use std::{env, error::Error, fmt::Write, fs, path::PathBuf};

fn main() -> Result<(), Box<dyn Error>> {
    let source = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("migrations");
    println!("cargo:rerun-if-changed={}", source.display());
    let mut generated = String::from(
        "fn embedded_migrations() -> Vec<sqlx_core::migrate::Migration> {\n\
         use sqlx_core::{migrate::{Migration, MigrationType}, sql_str::SqlSafeStr};\nvec![\n",
    );
    for (migration, path) in sqlx_core::migrate::resolve_blocking(&source)? {
        println!("cargo:rerun-if-changed={}", path.display());
        writeln!(
            generated,
            "Migration::new({}, {:?}.into(), MigrationType::{:?}, {:?}.into_sql_str(), {}),",
            migration.version,
            migration.description,
            migration.migration_type,
            migration.sql.as_str(),
            migration.no_tx,
        )?;
    }
    generated.push_str("]\n}\n");
    fs::write(
        PathBuf::from(env::var("OUT_DIR")?).join("control_plane_migrations.rs"),
        generated,
    )?;
    Ok(())
}
