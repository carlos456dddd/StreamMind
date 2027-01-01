use std::time::Duration;
use anyhow::{Context, Ok};
use sqlx::{Connection, migrate::{AppliedMigration, Migrate, MigrateDatabase, Migration}, mysql::MySqlPoolOptions};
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
    connection.ensure_migrations_table().await?;
    let applied = connection.list_applied_migrations().await?;
    let mut migrator = sqlx::migrate!();
    accept_line_endings(migrator.migrations.to_mut(), &applied);
    migrator
        .run(&mut connection)
        .await
        .context("no se pudieron crear las tablas")?;
    connection.close().await?;
    Ok(())
}

/// Git puede cambiar los finales de línea de los .sql en Windows, y sqlx lo toma por una
/// migración modificada. Si solo cambió eso, se da por buena la que ya está aplicada.
fn accept_line_endings(migrations: &mut [Migration], applied: &[AppliedMigration]) {
    for migration in migrations {
        let Some(old) = applied.iter().find(|a| a.version == migration.version) else {
            continue;
        };
        let unix = migration.sql.replace("\r\n", "\n");
        let windows = unix.replace('\n', "\r\n");
        let same = [unix, windows].into_iter().any(|sql| {
            let variant = Migration::new(
                migration.version,
                migration.description.clone(),
                migration.migration_type,
                sql.into(),
                migration.no_tx,
            );
            variant.checksum == old.checksum
        });
        if same {
            migration.checksum = old.checksum.clone();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::migrate::MigrationType;

    fn migration(sql: &str) -> Migration {
        let sql = sql.to_string().into();
        Migration::new(1, "prueba".into(), MigrationType::Simple, sql, false)
    }

    #[test]
    fn solo_perdona_los_finales_de_linea() {
        let (unix, windows) = ("CREATE\nTABLE a;\n", "CREATE\r\nTABLE a;\r\n");
        for (now, before, accepted) in [
            (unix, windows, true),
            (windows, unix, true),
            (unix, unix, true),
            (unix, "CREATE\nTABLE b;\n", false),
        ] {
            let checksum = migration(before).checksum;
            let applied = [AppliedMigration { version: 1, checksum: checksum.clone() }];
            let mut migrations = [migration(now)];
            accept_line_endings(&mut migrations, &applied);
            assert_eq!(migrations[0].checksum == checksum, accepted, "{now:?} {before:?}");
        }
    }
}
