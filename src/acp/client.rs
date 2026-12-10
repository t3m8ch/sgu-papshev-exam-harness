use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, mpsc, oneshot};

use crate::acp::protocol::{
    AcpConfigCatalog, AcpStatus, McpServerConfig, PromptImage, StreamEvent,
    build_initialize_request, build_permission_response, build_session_cancel_notification,
    build_session_close_request, build_session_load_request, build_session_new_request,
    build_session_prompt_request_with_images, build_session_set_config_option_request,
    parse_config_catalog, parse_session_update,
};

#[derive(Debug, Clone)]
pub struct AcpConfig {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub mcp_server: Option<McpServerConfig>,
}

impl AcpConfig {
    pub fn from_env(cwd: PathBuf, mcp_server: Option<McpServerConfig>) -> Self {
        let command = std::env::var("ACP_COMMAND")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "agy".to_string());
        let args_str = std::env::var("ACP_ARGS")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "acp".to_string());
        let args = args_str.split_whitespace().map(str::to_string).collect();
        Self {
            command,
            args,
            cwd,
            mcp_server,
        }
    }
}

struct AcpProcess {
    writer_tx: mpsc::UnboundedSender<String>,
    pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>,
    subscribers: Arc<StdMutex<HashMap<String, mpsc::UnboundedSender<StreamEvent>>>>,
    loaded_sessions: StdMutex<HashSet<String>>,
    applied_configs: StdMutex<HashMap<String, (Option<String>, Option<String>)>>,
    next_id: AtomicU64,
    server_name: String,
    server_version: String,
    supports_load_session: bool,
    _child: Child,
}

impl AcpProcess {
    fn is_closed(&self) -> bool {
        self.writer_tx.is_closed()
    }

    async fn request(&self, payload_fn: impl FnOnce(u64) -> Value, timeout_dur: Duration) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let payload = payload_fn(id);
        let line = serde_json::to_string(&payload).map_err(|e| format!("JSON serialize error: {e}"))?;

        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().expect("pending lock");
            guard.insert(id, tx);
        }

        if self.writer_tx.send(line).is_err() {
            let mut guard = self.pending.lock().expect("pending lock");
            guard.remove(&id);
            return Err("ACP process stdin closed".to_string());
        }

        match tokio::time::timeout(timeout_dur, rx).await {
            Ok(Ok(res)) => res,
            Ok(Err(_)) => Err("ACP process terminated before answering".to_string()),
            Err(_) => {
                let mut guard = self.pending.lock().expect("pending lock");
                guard.remove(&id);
                Err("ACP request timed out".to_string())
            }
        }
    }
}

pub struct AcpManager {
    config: AcpConfig,
    conn_lock: Mutex<()>,
    conn: StdMutex<Option<Arc<AcpProcess>>>,
    catalog: StdMutex<Option<AcpConfigCatalog>>,
    catalog_lock: Mutex<()>,
}

impl std::fmt::Debug for AcpManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpManager")
            .field("command", &self.config.command)
            .field("args", &self.config.args)
            .field("cwd", &self.config.cwd)
            .finish()
    }
}

impl AcpManager {
    pub fn from_env(cwd: PathBuf, mcp_server: Option<McpServerConfig>) -> Self {
        Self::new(AcpConfig::from_env(cwd, mcp_server))
    }

    pub fn new(config: AcpConfig) -> Self {
        Self {
            config,
            conn_lock: Mutex::new(()),
            conn: StdMutex::new(None),
            catalog: StdMutex::new(None),
            catalog_lock: Mutex::new(()),
        }
    }

    pub fn cached_catalog(&self) -> Option<AcpConfigCatalog> {
        self.catalog.lock().expect("catalog lock").clone()
    }

    fn update_cached_catalog(&self, res: &Value) {
        let parsed = parse_config_catalog(res);
        if !parsed.models.is_empty() {
            *self.catalog.lock().expect("catalog lock") = Some(parsed);
        }
    }

    pub async fn discover_catalog(&self) -> Result<AcpConfigCatalog, String> {
        if let Some(cached) = self.cached_catalog() {
            return Ok(cached);
        }
        let _guard = self.catalog_lock.lock().await;
        if let Some(cached) = self.cached_catalog() {
            return Ok(cached);
        }

        let proc = self.ensure_connected().await?;
        let cwd = self.config.cwd.to_string_lossy().to_string();
        let res = proc
            .request(
                |id| build_session_new_request(id, &cwd, None),
                Duration::from_secs(20),
            )
            .await?;

        self.update_cached_catalog(&res);

        // Clean up the probe session so we don't leave empty sessions behind
        if let Some(probe_sid) = res
            .get("sessionId")
            .or_else(|| res.get("session_id"))
            .and_then(|v| v.as_str())
        {
            let sid = probe_sid.to_string();
            let _ = proc
                .request(
                    |id| build_session_close_request(id, &sid),
                    Duration::from_secs(5),
                )
                .await;
        }

        self.cached_catalog()
            .ok_or_else(|| "ACP server did not return model configOptions".to_string())
    }

    async fn ensure_connected(&self) -> Result<Arc<AcpProcess>, String> {
        if let Some(existing) = self.conn.lock().expect("conn lock").clone()
            && !existing.is_closed()
        {
            return Ok(existing);
        }

        let _guard = self.conn_lock.lock().await;
        if let Some(existing) = self.conn.lock().expect("conn lock").clone()
            && !existing.is_closed()
        {
            return Ok(existing);
        }

        let proc = self.spawn_and_initialize().await?;
        let proc = Arc::new(proc);
        *self.conn.lock().expect("conn lock") = Some(Arc::clone(&proc));
        Ok(proc)
    }

    async fn spawn_and_initialize(&self) -> Result<AcpProcess, String> {
        let mut cmd = Command::new(&self.config.command);
        cmd.args(&self.config.args)
            .current_dir(&self.config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let mut child = cmd.spawn().map_err(|e| {
            format!(
                "Не удалось запустить `{}`: {e}. Проверьте, что Antigravity CLI (`agy`) установлен и доступен в PATH.",
                self.config.command
            )
        })?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed to acquire ACP stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to acquire ACP stdout".to_string())?;
        let stderr = child
            .stderr
            .take()
            .ok_or_else(|| "Failed to acquire ACP stderr".to_string())?;

        let (writer_tx, mut writer_rx) = mpsc::unbounded_channel::<String>();
        let pending: Arc<StdMutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>> =
            Arc::new(StdMutex::new(HashMap::new()));
        let subscribers: Arc<StdMutex<HashMap<String, mpsc::UnboundedSender<StreamEvent>>>> =
            Arc::new(StdMutex::new(HashMap::new()));

        // Stdin writer task
        tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(line) = writer_rx.recv().await {
                if stdin.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
                if stdin.write_all(b"\n").await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
                    break;
                }
            }
        });

        // Stderr drain task
        tokio::spawn(async move {
            let mut reader = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = reader.next_line().await {
                tracing::debug!(target: "acp::stderr", "{line}");
            }
        });

        // Stdout reader task
        let pending_reader = Arc::clone(&pending);
        let subs_reader = Arc::clone(&subscribers);
        let writer_for_perm = writer_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
                    tracing::debug!(target: "acp::stdout", "Non-JSON line: {trimmed}");
                    continue;
                };

                let has_id = msg.get("id").is_some() && !msg["id"].is_null();
                let has_method = msg.get("method").and_then(|v| v.as_str());

                if has_id && has_method == Some("session/request_permission") {
                    let resp = build_permission_response(
                        &msg["id"],
                        msg.get("params").unwrap_or(&Value::Null),
                    );
                    if let Ok(serialized) = serde_json::to_string(&resp) {
                        let _ = writer_for_perm.send(serialized);
                    }
                    continue;
                }

                if has_id && has_method.is_none() {
                    if let Some(id) = msg["id"].as_u64()
                        && let Some(tx) = pending_reader.lock().expect("pending lock").remove(&id)
                    {
                        if let Some(err) = msg.get("error") {
                            let err_msg = err
                                .get("message")
                                .and_then(|v| v.as_str())
                                .unwrap_or("Unknown ACP error")
                                .to_string();
                            let _ = tx.send(Err(err_msg));
                        } else {
                            let _ = tx.send(Ok(msg.get("result").cloned().unwrap_or(Value::Null)));
                        }
                    }
                    continue;
                }

                if has_method == Some("session/update")
                    && let Some(params) = msg.get("params")
                    && let Some((sid, event)) = parse_session_update(params)
                    && let Some(sub_tx) = subs_reader.lock().expect("subs lock").get(&sid).cloned()
                {
                    let _ = sub_tx.send(event);
                }
            }

            // Wake any pending requests if stdout ends
            let mut guard = pending_reader.lock().expect("pending lock");
            for (_, tx) in guard.drain() {
                let _ = tx.send(Err("ACP process exited".to_string()));
            }
        });

        let mut proc = AcpProcess {
            writer_tx,
            pending,
            subscribers,
            loaded_sessions: StdMutex::new(HashSet::new()),
            applied_configs: StdMutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            server_name: String::new(),
            server_version: String::new(),
            supports_load_session: false,
            _child: child,
        };

        let init_res = proc
            .request(build_initialize_request, Duration::from_secs(10))
            .await?;

        proc.server_name = init_res
            .pointer("/agentInfo/name")
            .and_then(|v| v.as_str())
            .unwrap_or("Antigravity ACP Server")
            .to_string();
        proc.server_version = init_res
            .pointer("/agentInfo/version")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown")
            .to_string();
        proc.supports_load_session = init_res
            .pointer("/agentCapabilities/loadSession")
            .or_else(|| init_res.pointer("/agentCapabilities/load_session"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);

        Ok(proc)
    }

    pub async fn health(&self) -> AcpStatus {
        match self.ensure_connected().await {
            Ok(proc) => AcpStatus::Connected {
                server_name: proc.server_name.clone(),
                server_version: proc.server_version.clone(),
            },
            Err(reason) => AcpStatus::Unavailable { reason },
        }
    }

    pub async fn create_session(&self) -> Result<String, String> {
        let proc = self.ensure_connected().await?;
        let cwd = self.config.cwd.to_string_lossy().to_string();
        let mcp = self.config.mcp_server.as_ref();
        let res = proc
            .request(
                |id| build_session_new_request(id, &cwd, mcp),
                Duration::from_secs(20),
            )
            .await?;

        self.update_cached_catalog(&res);

        let sid = res
            .get("sessionId")
            .or_else(|| res.get("session_id"))
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| "ACP `session/new` response missing sessionId".to_string())?;

        proc.loaded_sessions
            .lock()
            .expect("loaded_sessions lock")
            .insert(sid.clone());
        Ok(sid)
    }

    pub async fn apply_session_config(
        &self,
        acp_session_id: &str,
        model: Option<&str>,
        effort: Option<&str>,
    ) {
        let desired = (
            model.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
            effort.map(str::trim).filter(|s| !s.is_empty()).map(str::to_string),
        );
        if desired.0.is_none() && desired.1.is_none() {
            return;
        }

        let Ok(proc) = self.ensure_connected().await else {
            return;
        };

        {
            let applied = proc.applied_configs.lock().expect("applied_configs lock");
            if applied.get(acp_session_id) == Some(&desired) {
                return;
            }
        }

        let sid = acp_session_id.to_string();
        if let Some(ref m) = desired.0 {
            let m_clone = m.clone();
            let sid_clone = sid.clone();
            if let Err(err) = proc
                .request(
                    |id| build_session_set_config_option_request(id, &sid_clone, "model", &m_clone),
                    Duration::from_secs(10),
                )
                .await
            {
                tracing::warn!(target: "acp::client", "Failed to set model `{m}`: {err}");
            }
        }
        if let Some(ref e) = desired.1 {
            let e_clone = e.clone();
            let sid_clone = sid.clone();
            if let Err(err) = proc
                .request(
                    |id| {
                        build_session_set_config_option_request(
                            id,
                            &sid_clone,
                            "thought_level",
                            &e_clone,
                        )
                    },
                    Duration::from_secs(10),
                )
                .await
            {
                tracing::warn!(target: "acp::client", "Failed to set thought_level `{e}`: {err}");
            }
        }

        proc.applied_configs
            .lock()
            .expect("applied_configs lock")
            .insert(sid, desired);
    }

    pub async fn is_session_loaded(&self, acp_session_id: &str) -> bool {
        let conn_opt = self.conn.lock().expect("conn lock").clone();
        match conn_opt {
            Some(proc) if !proc.is_closed() => proc
                .loaded_sessions
                .lock()
                .expect("loaded_sessions lock")
                .contains(acp_session_id),
            _ => false,
        }
    }

    pub async fn invalidate_session(&self, acp_session_id: &str) {
        let conn_opt = self.conn.lock().expect("conn lock").clone();
        if let Some(proc) = conn_opt {
            proc.loaded_sessions
                .lock()
                .expect("loaded_sessions lock")
                .remove(acp_session_id);
            proc.applied_configs
                .lock()
                .expect("applied_configs lock")
                .remove(acp_session_id);
        }
    }

    pub async fn load_session(&self, acp_session_id: &str) -> Result<(), String> {
        let proc = self.ensure_connected().await?;
        if proc
            .loaded_sessions
            .lock()
            .expect("loaded_sessions lock")
            .contains(acp_session_id)
        {
            return Ok(());
        }
        if !proc.supports_load_session {
            return Err("ACP server does not support session/load".to_string());
        }

        let cwd = self.config.cwd.to_string_lossy().to_string();
        let sid = acp_session_id.to_string();
        let mcp = self.config.mcp_server.as_ref();
        proc.request(
            |id| build_session_load_request(id, &sid, &cwd, mcp),
            Duration::from_secs(20),
        )
        .await?;

        proc.loaded_sessions
            .lock()
            .expect("loaded_sessions lock")
            .insert(sid);
        Ok(())
    }

    pub async fn cancel_session(&self, acp_session_id: &str) {
        let conn_opt = self.conn.lock().expect("conn lock").clone();
        if let Some(proc) = conn_opt
            && !proc.is_closed()
        {
            let payload = build_session_cancel_notification(acp_session_id);
            if let Ok(line) = serde_json::to_string(&payload) {
                let _ = proc.writer_tx.send(line);
            }
        }
    }

    pub async fn send_prompt(
        &self,
        acp_session_id: &str,
        prompt_text: String,
    ) -> Result<mpsc::UnboundedReceiver<StreamEvent>, String> {
        self.send_prompt_with_images(acp_session_id, prompt_text, Vec::new())
            .await
    }

    pub async fn send_prompt_with_images(
        &self,
        acp_session_id: &str,
        prompt_text: String,
        images: Vec<PromptImage>,
    ) -> Result<mpsc::UnboundedReceiver<StreamEvent>, String> {
        let proc = self.ensure_connected().await?;
        let (event_tx, event_rx) = mpsc::unbounded_channel();

        {
            let mut subs = proc.subscribers.lock().expect("subs lock");
            subs.insert(acp_session_id.to_string(), event_tx.clone());
        }

        let sid = acp_session_id.to_string();
        let proc_clone = Arc::clone(&proc);

        tokio::spawn(async move {
            let res = proc_clone
                .request(
                    |id| build_session_prompt_request_with_images(id, &sid, &prompt_text, &images),
                    Duration::from_secs(120),
                )
                .await;

            {
                let mut subs = proc_clone.subscribers.lock().expect("subs lock");
                subs.remove(&sid);
            }

            match res {
                Ok(val) => {
                    let stop_reason = val
                        .get("stopReason")
                        .and_then(|v| v.as_str())
                        .unwrap_or("end_turn")
                        .to_string();
                    let _ = event_tx.send(StreamEvent::Done(stop_reason));
                }
                Err(err) => {
                    let _ = event_tx.send(StreamEvent::Error(err));
                }
            }
        });

        Ok(event_rx)
    }
}
