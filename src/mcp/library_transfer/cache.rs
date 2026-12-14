//! One operator-pinned local persistence action. This router is not mounted
//! by the read-only recall, library transfer or restricted team launchers.
use std::sync::{Arc, Mutex};

use anyhow::{Result, ensure};
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{router::tool::ToolRouter, wrapper::Parameters},
    model::CallToolResult,
    schemars, tool, tool_handler, tool_router,
    transport::stdio,
};
use serde::Deserialize;
use serde_json::json;

use crate::{journal::validate_id, mcp::run_blocking};

use super::Owner;

#[derive(Clone)]
struct Cache {
    owner: Owner,
    project: String,
    lock: Arc<Mutex<()>>,
    tools: ToolRouter<Self>,
}

#[derive(Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Selection {
    /// Repeat the exact HTTPS server ID granted by the launcher.
    server: String,
    /// Repeat the exact project ID selected for local caching.
    project: String,
}

#[tool_handler(
    router=self.tools,
    name="trusticanum-offline-activity",
    instructions="Cache retained activity for exactly the project and server approved by the operator. Copies persist as plaintext on this device. Nothing is uploaded or published."
)]
impl ServerHandler for Cache {}

#[tool_router]
impl Cache {
    #[tool(
        description = "Keep the approved project's confirmed activity on this device for offline reading. Returns only verified and newly recovered event counts. Never copies documents or expands to another project.",
        annotations(
            read_only_hint = false,
            destructive_hint = false,
            open_world_hint = true
        )
    )]
    async fn cache_project_activity(&self, Parameters(a): Parameters<Selection>) -> CallToolResult {
        let current = self.clone();
        run_blocking(move || {
            current.owner.check(&a.server)?;
            ensure!(
                current.project == a.project,
                "Project identity does not match the launcher"
            );
            let _guard = current
                .lock
                .try_lock()
                .map_err(|_| anyhow::anyhow!("An offline activity request is already running"))?;
            let report = current.owner.open(true)?.cache_remote_project_pinned(
                &current.project,
                &current.owner.server,
                Some(&current.owner.origin),
            )?;
            Ok(json!({ "verified": report.verified, "recovered": report.recovered }))
        })
        .await
    }
}

pub fn run(server: String, project: String) -> Result<()> {
    validate_id(&project)?;
    let mcp = Cache {
        owner: Owner::new(server)?,
        project,
        lock: Arc::new(Mutex::new(())),
        tools: Cache::tool_router(),
    };
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(2)
        .enable_all()
        .build()?
        .block_on(async {
            let service = mcp.serve(stdio()).await?;
            service.waiting().await?;
            Ok(())
        })
}
