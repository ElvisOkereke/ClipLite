//! The connection pool settings, install rows: registration and bearer verification.

use std::time::Duration;

use sqlx::postgres::PgPoolOptions;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::auth::constant_time_eq;
use crate::error::{AppError, AppResult};

/// Pool settings for a serverless Postgres (Neon) behind a scale-to-zero service: no
/// connection is kept warm, and idle ones close within a minute so the database compute
/// can suspend. The longest lifetime is well under Neon's connection recycling.
pub fn pool_options() -> PgPoolOptions {
    PgPoolOptions::new()
        .max_connections(10)
        .min_connections(0)
        .idle_timeout(Duration::from_secs(60))
        .max_lifetime(Duration::from_secs(30 * 60))
        .acquire_timeout(Duration::from_secs(10))
}

/// An install as stored.
#[derive(Debug, Clone)]
pub struct InstallRow {
    pub id: Uuid,
    pub secret_hash: String,
    pub deleted: bool,
}

fn row(r: sqlx::postgres::PgRow) -> InstallRow {
    use sqlx::Row;
    InstallRow { id: r.get("id"), secret_hash: r.get("secret_hash"), deleted: r.get("deleted") }
}

pub async fn find_install(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<InstallRow>> {
    let r = sqlx::query("SELECT id, secret_hash, deleted_at IS NOT NULL AS deleted FROM installs WHERE id = $1")
        .bind(id)
        .fetch_optional(conn)
        .await?;
    Ok(r.map(row))
}

/// Locks the install row (`FOR UPDATE`) for the rest of the transaction.
pub async fn lock_install(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<InstallRow>> {
    let r =
        sqlx::query("SELECT id, secret_hash, deleted_at IS NOT NULL AS deleted FROM installs WHERE id = $1 FOR UPDATE")
            .bind(id)
            .fetch_optional(conn)
            .await?;
    Ok(r.map(row))
}

/// Share-locks the install row (`FOR SHARE`): it cannot be deleted until the transaction
/// ends, while other readers still get through.
pub async fn share_lock_install(conn: &mut PgConnection, id: Uuid) -> sqlx::Result<Option<InstallRow>> {
    let r =
        sqlx::query("SELECT id, secret_hash, deleted_at IS NOT NULL AS deleted FROM installs WHERE id = $1 FOR SHARE")
            .bind(id)
            .fetch_optional(conn)
            .await?;
    Ok(r.map(row))
}

/// Registers the install with `secret_hash` if it is new, then locks and verifies it:
/// deleted → 410, other hash → 401.
pub async fn register_or_verify(conn: &mut PgConnection, id: Uuid, secret_hash: &str) -> AppResult<InstallRow> {
    sqlx::query("INSERT INTO installs (id, secret_hash) VALUES ($1, $2) ON CONFLICT (id) DO NOTHING")
        .bind(id)
        .bind(secret_hash)
        .execute(&mut *conn)
        .await?;
    verify(lock_install(conn, id).await?, secret_hash)
}

/// Verifies an existing install: unknown → 404, deleted → 410, other hash → 401.
pub fn verify(row: Option<InstallRow>, secret_hash: &str) -> AppResult<InstallRow> {
    let row = row.ok_or_else(|| AppError::not_found("install"))?;
    if row.deleted {
        return Err(AppError::gone());
    }
    if !constant_time_eq(&row.secret_hash, secret_hash) {
        return Err(AppError::unauthorized());
    }
    Ok(row)
}

/// True when a deleted install was registered with this secret hash (a late request from
/// a client whose data was deleted).
pub async fn is_deleted_secret(conn: &mut PgConnection, secret_hash: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM installs WHERE secret_hash = $1 AND deleted_at IS NOT NULL)")
        .bind(secret_hash)
        .fetch_one(conn)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_pool_lets_a_serverless_database_suspend() {
        let o = pool_options();
        assert_eq!(o.get_min_connections(), 0, "nothing is kept warm");
        assert_eq!(o.get_idle_timeout(), Some(Duration::from_secs(60)), "idle connections close within 60 s");
        assert_eq!(o.get_max_lifetime(), Some(Duration::from_secs(30 * 60)));
        assert_eq!(o.get_acquire_timeout(), Duration::from_secs(10));
        assert_eq!(o.get_max_connections(), 10);
    }
}
