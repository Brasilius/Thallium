//! Postgres connection pool management and compile-time schema migrations.

pub mod models;
pub mod repository;

use std::time::Duration;

use sqlx::PgPool;
use sqlx::migrate::Migrator;
use sqlx::postgres::PgPoolOptions;

use crate::config::DatabaseConfig;
use crate::error::Result;

/// Embedded Postgres schema migrations compiled from `./migrations`.
pub static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// Tuning and lifecycle settings for the Postgres connection pool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbPoolConfig {
    /// Maximum number of connections maintained by the pool.
    pub max_connections: u32,
    /// Minimum number of idle connections kept warm in the pool.
    pub min_connections: u32,
    /// Maximum time to wait when acquiring a connection from the pool.
    pub acquire_timeout: Duration,
    /// Maximum idle duration before a connection is closed.
    pub idle_timeout: Option<Duration>,
    /// Maximum total lifetime of a pooled connection.
    pub max_lifetime: Option<Duration>,
    /// Whether pending migrations should run automatically after connecting.
    pub run_migrations: bool,
}

impl Default for DbPoolConfig {
    fn default() -> Self {
        Self {
            max_connections: 10,
            min_connections: 1,
            acquire_timeout: Duration::from_secs(5),
            idle_timeout: Some(Duration::from_secs(600)),
            max_lifetime: Some(Duration::from_secs(1800)),
            run_migrations: true,
        }
    }
}

/// Connects to Postgres using default pool settings and runs pending migrations.
pub async fn connect_and_migrate(config: &DatabaseConfig) -> Result<PgPool> {
    connect_with_settings(config, &DbPoolConfig::default()).await
}

/// Connects to Postgres using explicit pool settings and optionally runs pending migrations.
pub async fn connect_with_settings(
    config: &DatabaseConfig,
    settings: &DbPoolConfig,
) -> Result<PgPool> {
    let pool = build_pool_options(settings)
        .connect(config.database_url.expose_secret())
        .await?;

    if settings.run_migrations {
        run_migrations(&pool).await?;
    }

    Ok(pool)
}

/// Executes all embedded schema migrations against the given pool.
pub async fn run_migrations(pool: &PgPool) -> Result<()> {
    MIGRATOR.run(pool).await?;
    Ok(())
}

/// Verifies database connectivity with a lightweight `SELECT 1` probe.
pub async fn health_check(pool: &PgPool) -> Result<()> {
    sqlx::query("SELECT 1").execute(pool).await?;
    Ok(())
}

/// Maps `DbPoolConfig` to `sqlx::postgres::PgPoolOptions`.
pub(crate) fn build_pool_options(settings: &DbPoolConfig) -> PgPoolOptions {
    PgPoolOptions::new()
        .max_connections(settings.max_connections)
        .min_connections(settings.min_connections)
        .acquire_timeout(settings.acquire_timeout)
        .idle_timeout(settings.idle_timeout)
        .max_lifetime(settings.max_lifetime)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_pool_config_invariants() {
        let cfg = DbPoolConfig::default();
        assert!(cfg.max_connections >= cfg.min_connections);
        assert!(cfg.min_connections >= 1);
        assert!(!cfg.acquire_timeout.is_zero());
        assert!(cfg.idle_timeout.is_some_and(|d| !d.is_zero()));
        assert!(cfg.max_lifetime.is_some_and(|d| !d.is_zero()));
        assert!(cfg.run_migrations);
    }

    #[test]
    fn build_pool_options_accepts_default_and_custom_configs() {
        let default_opts = build_pool_options(&DbPoolConfig::default());
        let _ = format!("{default_opts:?}");

        let custom = DbPoolConfig {
            max_connections: 4,
            min_connections: 0,
            acquire_timeout: Duration::from_secs(2),
            idle_timeout: None,
            max_lifetime: None,
            run_migrations: false,
        };
        let custom_opts = build_pool_options(&custom);
        let _ = format!("{custom_opts:?}");
    }

    #[test]
    fn migrator_embeds_initial_schema() {
        let has_initial = MIGRATOR
            .iter()
            .any(|m| m.version == 1 && m.description == "initial schema");
        assert!(
            has_initial,
            "expected version 1 ('initial schema') in MIGRATOR, found: {:?}",
            MIGRATOR
                .iter()
                .map(|m| (m.version, m.description.as_ref()))
                .collect::<Vec<_>>()
        );
    }
}
