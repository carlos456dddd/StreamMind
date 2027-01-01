use std::time::Duration;
use anyhow::{Context, Ok};
use sqlx::{Connection, migrate::MigrateDatabase, mysql::MySqlPoolOptions};
use dotenvy;

pub async fn create_pool() -> Result<sqlx::MySqlPool, anyhow::Error> {

    let database_url = dotenvy::var("DATABASE_URL")?;
    let b = database_url.as_str();
    let value = MySqlPoolOptions::new()
        .max_connections(10)
        .acquire_timeout(Duration::new(10, 0))
        .connect(b)
        .await
        .context("Error de conexion")?;
    Ok(value)
}

/// Crea la base de datos si no existe y aplica las migraciones que falten.
pub async fn prepare_database() -> Result<(), anyhow::Error> {
    let url = dotenvy::var("DATABASE_URL").context("falta DATABASE_URL")?;
    if !sqlx::MySql::database_exists(&url).await? {
        sqlx::MySql::create_database(&url)
            .await
            .context("no se pudo crear la base de datos")?;
    }
    let mut connection = sqlx::MySqlConnection::connect(&url).await?;
    sqlx::migrate!()
        .run(&mut connection)
        .await
        .context("no se pudieron crear las tablas")?;
    connection.close().await?;
    Ok(())
}
