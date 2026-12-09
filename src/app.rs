use std::path::PathBuf;

use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;

use crate::acp::client::AcpManager;
use crate::acp::turns::TurnRegistry;
use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn data_dir() -> PathBuf {
    laravel::config().app.base_path.join("data")
}

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_services(|app| {
            app.singleton(async |_| {
                let cwd = laravel::config().app.base_path.clone();
                Ok(AcpManager::from_env(cwd))
            });
            app.instance(TurnRegistry::default());
        })
        .with_routing(|routing, _| {
            routing.web(routes::web::routes).health("/up");
        })
        .booted(async |_| {
            let running_migrate = std::env::args()
                .nth(1)
                .is_some_and(|arg| arg.starts_with("migrate"));
            if !running_migrate {
                crate::db::seeder::ensure_schema_and_seed(&data_dir()).await?;
            }
            Ok(())
        })
}
