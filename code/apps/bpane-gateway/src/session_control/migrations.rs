use sqlx_core::connection::Connection;
use std::sync::LazyLock;

use super::*;

include!(concat!(env!("OUT_DIR"), "/control_plane_migrations.rs"));

static CONTROL_PLANE_MIGRATOR: LazyLock<sqlx_core::migrate::Migrator> =
    LazyLock::new(|| sqlx_core::migrate::Migrator::with_migrations(embedded_migrations()));

pub(super) async fn run_postgres_migrations(database_url: &str) -> Result<(), SessionStoreError> {
    let max_attempts = 30;
    let mut last_error = String::new();

    for attempt in 0..max_attempts {
        match sqlx_postgres::PgConnection::connect(database_url).await {
            Ok(mut connection) => {
                CONTROL_PLANE_MIGRATOR
                    .run(&mut connection)
                    .await
                    .map_err(|error| {
                        SessionStoreError::Backend(format!(
                            "failed to run postgres migrations: {error}"
                        ))
                    })?;
                return Ok(());
            }
            Err(error) => {
                last_error = error.to_string();
                if attempt + 1 < max_attempts {
                    sleep(Duration::from_secs(2)).await;
                }
            }
        }
    }

    Err(SessionStoreError::Backend(format!(
        "failed to connect to postgres for migrations after retries: {last_error}"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha384};

    #[test]
    fn embedded_migrations_preserve_order_sql_checksums_and_transaction_flags() {
        let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let resolved = sqlx_core::migrate::resolve_blocking(&source).unwrap();
        let embedded = embedded_migrations();
        assert!(!embedded.is_empty());
        assert_eq!(embedded.len(), resolved.len());
        for (migration, (expected, path)) in embedded.iter().zip(resolved) {
            let original_sql = std::fs::read_to_string(path).unwrap();
            assert_eq!(migration.version, expected.version);
            assert_eq!(migration.description, expected.description);
            assert_eq!(migration.migration_type, expected.migration_type);
            assert_eq!(migration.no_tx, expected.no_tx);
            assert_eq!(migration.sql.as_str(), original_sql);
            // SQLx 0.8 migration records use SHA-384 over the unchanged SQL bytes.
            assert_eq!(
                migration.checksum.as_ref(),
                Sha384::digest(original_sql).as_slice()
            );
        }
        assert!(embedded
            .windows(2)
            .all(|pair| pair[0].version < pair[1].version));
    }
}
