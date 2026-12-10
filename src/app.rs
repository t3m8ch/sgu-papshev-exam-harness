use std::path::PathBuf;

use laravel::foundation::ApplicationBuilder;
use laravel::prelude::*;
use uuid::Uuid;

use crate::acp::client::AcpManager;
use crate::acp::protocol::McpServerConfig;
use crate::acp::turns::TurnRegistry;
use crate::http::handlers::mcp::{self, McpAuthToken};
use crate::routes;

laravel::db::migrations!(fn migrations = "database/migrations");

pub fn data_dir() -> PathBuf {
    laravel::config().app.base_path.join("data")
}

pub fn configure() -> ApplicationBuilder {
    Application::configure()
        .with_migrations(migrations())
        .with_services(|app| {
            let mcp_token = Uuid::new_v4().to_string();
            app.instance(McpAuthToken(mcp_token.clone()));
            app.singleton(move |_| {
                let token = mcp_token.clone();
                async move {
                    let cfg = laravel::config();
                    let cwd = cfg.app.base_path.clone();
                    let app_url = cfg.app.url.trim_end_matches('/').to_string();
                    let mcp_enabled = std::env::var("MCP_MEMORY_ENABLED")
                        .map(|v| v != "false" && v != "0")
                        .unwrap_or(true);
                    let mcp_server = if mcp_enabled && !app_url.is_empty() {
                        Some(McpServerConfig {
                            name: "tutor_memory".to_string(),
                            url: format!("{app_url}/api/mcp/memory"),
                            bearer_token: token,
                        })
                    } else {
                        None
                    };
                    Ok(AcpManager::from_env(cwd, mcp_server))
                }
            });
            app.instance(TurnRegistry::default());
        })
        .with_routing(|routing, _| {
            routing
                .web(routes::web::routes)
                .api(|route| {
                    route.post("/mcp/memory", mcp::handle);
                })
                .health("/up");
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
