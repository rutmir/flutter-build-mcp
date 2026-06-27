//! Minimal MCP server: line-delimited JSON-RPC over stdin/stdout.
//!
//! Transport: per the MCP spec, each message is a single JSON object on
//! its own line (no Content-Length headers — unlike LSP). Server reads
//! requests from stdin, writes responses to stdout, and ALL logging goes
//! to stderr. Writing anything else to stdout silently breaks the client.
//!
//! Concurrency model (mirrors code-search-mcp):
//!   - A dedicated reader task pumps stdin lines into an mpsc channel —
//!     stdin lives in one place so we don't get cancel-safety footguns
//!     on `read_line`.
//!   - The main loop selects on (incoming line, outgoing response). It
//!     spawns `tools/call` into its own task and tracks each by request
//!     id; the task races its tool against a oneshot cancellation
//!     receiver and sends the result back through the outgoing channel.
//!   - `notifications/cancelled` looks the id up in the in-flight map
//!     and fires the oneshot. Runner subprocesses are spawned with
//!     `kill_on_drop(true)`, so when the task is dropped the underlying
//!     `flutter` child gets SIGKILL — no zombie gradle / dart processes.
//!   - On stdin EOF the loop exits; the runtime drops the spawned tasks
//!     and the same kill_on_drop teardown fires.
//!
//! Streaming progress: when the client passes
//! `params._meta.progressToken`, the runner is handed a [`ProgressSink`]
//! that emits `notifications/progress` messages through the same
//! outgoing channel. These notifications don't enter the LLM's
//! conversation context — they only update Claude Code's UI status line.

use anyhow::Result;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, oneshot};
use tracing::{debug, error, info, warn};

use crate::config::Config;
use crate::runner;

type InFlight = Arc<std::sync::Mutex<HashMap<String, oneshot::Sender<()>>>>;

const PROTOCOL_VERSION: &str = "2024-11-05";
const SERVER_NAME: &str = "flutter-build-mcp";
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

const ERR_PARSE: i32 = -32700;
const ERR_INVALID_REQUEST: i32 = -32600;
const ERR_METHOD_NOT_FOUND: i32 = -32601;
const ERR_INVALID_PARAMS: i32 = -32602;
const ERR_INTERNAL: i32 = -32603;

/// Handle a runner gets if the client wants progress notifications.
/// `.emit()` is fire-and-forget — channel-send failures (receiver gone
/// because the task was cancelled) are silently dropped.
#[derive(Clone)]
pub struct ProgressSink {
    token: Value,
    tx: mpsc::UnboundedSender<Value>,
}

impl ProgressSink {
    pub fn emit(&self, message: &str) {
        let notif = json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": {
                "progressToken": self.token.clone(),
                "message": message,
            }
        });
        let _ = self.tx.send(notif);
    }
}

pub async fn run(config: &Config) -> Result<()> {
    info!(
        server = SERVER_NAME,
        version = SERVER_VERSION,
        protocol = PROTOCOL_VERSION,
        "MCP serve starting (global mode; project resolved per-call from project_dir)"
    );

    let (line_tx, mut line_rx) = mpsc::unbounded_channel::<String>();
    let _reader_task = tokio::spawn(async move {
        let stdin = tokio::io::stdin();
        let mut reader = BufReader::new(stdin);
        let mut line = String::new();
        loop {
            line.clear();
            match reader.read_line(&mut line).await {
                Ok(0) => return, // EOF — receiver sees channel close
                Ok(_) => {
                    let trimmed = line.trim().to_string();
                    if !trimmed.is_empty() && line_tx.send(trimmed).is_err() {
                        return;
                    }
                }
                Err(e) => {
                    error!(error = %e, "stdin read error");
                    return;
                }
            }
        }
    });

    let mut stdout = tokio::io::stdout();
    let (resp_tx, mut resp_rx) = mpsc::unbounded_channel::<Value>();
    let in_flight: InFlight = Arc::new(std::sync::Mutex::new(HashMap::new()));

    loop {
        tokio::select! {
            biased;
            // Drain outgoing responses first so wire ordering stays close
            // to request order.
            Some(out) = resp_rx.recv() => {
                send(&mut stdout, &out).await?;
            }
            maybe_line = line_rx.recv() => {
                let Some(trimmed) = maybe_line else {
                    info!("stdin closed; aborting in-flight tasks via cancel oneshots");
                    // Fire every in-flight cancel oneshot. The spawned task
                    // races its tool against the receiver; on signal it drops
                    // the runner future (and via kill_on_drop the flutter
                    // subprocess) and exits.
                    let cancels: Vec<oneshot::Sender<()>> =
                        in_flight.lock().unwrap().drain().map(|(_, tx)| tx).collect();
                    for tx in cancels {
                        let _ = tx.send(());
                    }
                    return Ok(());
                };
                debug!(line = %trimmed, "<- received");

                let msg: Value = match serde_json::from_str(&trimmed) {
                    Ok(v) => v,
                    Err(e) => {
                        error!(error = %e, line = %trimmed, "JSON parse error");
                        let r = error_response(Value::Null, ERR_PARSE, &format!("parse error: {}", e));
                        send(&mut stdout, &r).await?;
                        continue;
                    }
                };

                let id = msg.get("id").cloned().unwrap_or(Value::Null);
                let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
                let is_notification = msg.get("id").is_none();

                if is_notification {
                    handle_notification(method, &msg, &in_flight);
                    continue;
                }

                match method {
                    "initialize" => {
                        let r = ok_response(id, handle_initialize());
                        send(&mut stdout, &r).await?;
                    }
                    "tools/list" => {
                        let r = ok_response(id, handle_tools_list());
                        send(&mut stdout, &r).await?;
                    }
                    "tools/call" => {
                        spawn_tools_call(config, id, msg, Arc::clone(&in_flight), resp_tx.clone());
                    }
                    "ping" => {
                        let r = ok_response(id, json!({}));
                        send(&mut stdout, &r).await?;
                    }
                    "" => {
                        let r = error_response(id, ERR_INVALID_REQUEST, "missing 'method'");
                        send(&mut stdout, &r).await?;
                    }
                    other => {
                        let r = error_response(id, ERR_METHOD_NOT_FOUND, &format!("unknown method: {}", other));
                        send(&mut stdout, &r).await?;
                    }
                }
            }
        }
    }
}

/// Spawn a `tools/call` task: registers a oneshot cancel sender keyed
/// by the request id, runs the tool, and sends the result (or a
/// cancelled marker) back through `resp_tx`.
fn spawn_tools_call(
    config: &Config,
    id: Value,
    msg: Value,
    in_flight: InFlight,
    resp_tx: mpsc::UnboundedSender<Value>,
) {
    let id_key = id_to_key(&id);
    let (cancel_tx, cancel_rx) = oneshot::channel::<()>();
    {
        let mut guard = in_flight.lock().unwrap();
        guard.insert(id_key.clone(), cancel_tx);
    }

    let config_clone = config.clone();
    let in_flight_clone = Arc::clone(&in_flight);
    let id_clone = id.clone();
    let id_key_clone = id_key.clone();
    let resp_tx_clone = resp_tx.clone();

    tokio::spawn(async move {
        let progress = extract_progress_sink(&msg, &resp_tx_clone);
        let response: Value = tokio::select! {
            result = handle_tools_call(&config_clone, &msg, progress) => match result {
                Ok(r) => ok_response(id_clone.clone(), r),
                Err((code, m)) => error_response(id_clone.clone(), code, &m),
            },
            _ = cancel_rx => {
                info!(id = %id_key_clone, "tools/call cancelled by client");
                json!({
                    "jsonrpc": "2.0",
                    "id": id_clone,
                    "result": {
                        "content": [{ "type": "text", "text": "Cancelled by client." }],
                        "isError": true
                    }
                })
            }
        };
        in_flight_clone.lock().unwrap().remove(&id_key_clone);
        let _ = resp_tx_clone.send(response);
    });
}

fn extract_progress_sink(
    msg: &Value,
    resp_tx: &mpsc::UnboundedSender<Value>,
) -> Option<ProgressSink> {
    let token = msg.pointer("/params/_meta/progressToken")?.clone();
    Some(ProgressSink {
        token,
        tx: resp_tx.clone(),
    })
}

fn handle_notification(method: &str, msg: &Value, in_flight: &InFlight) {
    match method {
        "notifications/initialized" => info!("client confirmed initialized"),
        "notifications/cancelled" => {
            let Some(req_id) = msg.pointer("/params/requestId") else {
                warn!("notifications/cancelled without params.requestId — ignoring");
                return;
            };
            let id_key = id_to_key(req_id);
            let removed = in_flight.lock().unwrap().remove(&id_key);
            match removed {
                Some(tx) => {
                    let _ = tx.send(());
                    info!(id = %id_key, "cancellation forwarded to in-flight task");
                }
                None => debug!(id = %id_key, "cancellation for unknown / done task"),
            }
        }
        other => debug!(method = other, "unhandled notification"),
    }
}

fn id_to_key(id: &Value) -> String {
    serde_json::to_string(id).unwrap_or_else(|_| "null".to_string())
}

fn handle_initialize() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION }
    })
}

fn handle_tools_list() -> Value {
    json!({
        "tools": [
            {
                "name": "fb_info",
                "description": "Return metadata about a Flutter project: name, root, available `fb_build` targets, and detected `flutter --version`. Pass `project_dir` (absolute path) to target a specific project. Call this first to learn what targets are available.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project_dir": { "type": "string", "description": "Absolute path to the Flutter project directory (the dir containing pubspec.yaml). Defaults to the server's working directory if omitted." }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "fb_build",
                "description": "Run `flutter build <target>` and return a structured BuildReport with parsed errors (file:line:category) and warnings. PREFER this over Bash(flutter build ...) — output is 10-50x smaller and machine-typed.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project_dir": { "type": "string", "description": "Absolute path to the Flutter project directory. Defaults to the server's working directory if omitted." },
                        "target": { "type": "string", "description": "Build target identifier (e.g. \"apk-debug\", \"web-release\"). See fb_info.available_targets. Defaults to apk-debug." },
                        "mode": { "type": "string", "enum": ["debug", "release", "profile"], "description": "Flutter build mode flag. Optional; if omitted, target identifier carries the mode." },
                        "dart_defines": {
                            "type": "object",
                            "description": "Compile-time string constants passed as `--dart-define=K=V`. Keys must match `[A-Za-z_][A-Za-z0-9_]*`. Example: { \"API_URL\": \"https://api.example.com\", \"BUILD_FLAVOR\": \"staging\" }.",
                            "additionalProperties": { "type": "string" }
                        }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "fb_test",
                "description": "Run `flutter test --reporter=json` and return a TestReport with passed/skipped counts plus failed tests carrying file:line and a truncated stack trace. PREFER this over Bash(flutter test).",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project_dir": { "type": "string", "description": "Absolute path to the Flutter project directory. Defaults to the server's working directory if omitted." },
                        "filter": { "type": "string", "description": "Path or glob filter passed to flutter test; restricts which test files run." },
                        "name_pattern": { "type": "string", "description": "Substring matched against test names (Flutter --plain-name)." }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "fb_analyze",
                "description": "Run `flutter analyze --machine` and return an AnalyzeReport with errors, warnings, and infos as structured Diagnostic records. Cheap pre-flight before fb_build.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project_dir": { "type": "string", "description": "Absolute path to the Flutter project directory. Defaults to the server's working directory if omitted." }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "fb_errors_diff",
                "description": "Compare two sets of diagnostics (from earlier fb_build / fb_analyze reports) and return which were ADDED and REMOVED, ignoring line/column shifts. Pass the `errors`/`warnings`/`infos` arrays from a baseline report as `base` and from the current report as `head`. Useful to answer 'did my edit introduce new problems?' without re-reasoning over two long lists — matching is a deterministic multiset diff keyed on (file, severity, code, message). Pure: needs no project_dir.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "base": {
                            "type": "array",
                            "description": "Baseline diagnostics. Each item: { file, line?, severity?, code?, message }.",
                            "items": { "type": "object" }
                        },
                        "head": {
                            "type": "array",
                            "description": "Current diagnostics, same item shape as base.",
                            "items": { "type": "object" }
                        }
                    },
                    "required": ["base", "head"],
                    "additionalProperties": false
                }
            },
            {
                "name": "fb_doctor",
                "description": "Run `flutter doctor` and return a structured DoctorReport listing each environment check (Flutter SDK, Android toolchain, Chrome, Linux toolchain, devices) with status Pass / Warning / Fail / Unknown. Use to diagnose why a build fails because of a missing toolchain or misconfigured SDK without parsing free-form text.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project_dir": { "type": "string", "description": "Absolute path to a Flutter project directory (used as the working dir; doctor itself is host-global). Defaults to the server's working directory if omitted." }
                    },
                    "additionalProperties": false
                }
            },
            {
                "name": "fb_pub_get",
                "description": "Run `flutter pub get` (or `flutter pub upgrade` if upgrade=true) and return a PubGetReport. Errors are classified as PackageNotFound / ConflictResolution / Network with the implicated package extracted when possible. PREFER this over Bash(flutter pub get) — failure cases produce structured records the agent can fix instead of a wall of resolver text.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "project_dir": { "type": "string", "description": "Absolute path to the Flutter project directory. Defaults to the server's working directory if omitted." },
                        "upgrade": { "type": "boolean", "description": "Use `flutter pub upgrade` instead of `flutter pub get`. Default false." }
                    },
                    "additionalProperties": false
                }
            }
        ]
    })
}

/// Dispatch one `tools/call`. Returns `Ok(result_value)` for tool
/// outcomes (including code-level failures like compile errors —
/// those use `success: false` inside the report body). Returns
/// `Err((code, msg))` for protocol-level errors (bad params, unknown
/// tool).
async fn handle_tools_call(
    config: &Config,
    msg: &Value,
    progress: Option<ProgressSink>,
) -> Result<Value, (i32, String)> {
    let name = msg
        .pointer("/params/name")
        .and_then(|v| v.as_str())
        .ok_or((ERR_INVALID_PARAMS, "missing 'params.name'".to_string()))?;
    let args = msg
        .pointer("/params/arguments")
        .cloned()
        .unwrap_or(Value::Null);

    info!(tool = %name, "tools/call");

    // Resolve the effective project config for this call. The optional
    // `project_dir` argument (absolute path Claude Code already has)
    // overrides the cwd default. `fb_errors_diff` is pure — it touches no
    // filesystem and skips resolution so it works even outside a project.
    let project_dir = args.get("project_dir").and_then(|v| v.as_str());
    let resolved = if name == "fb_errors_diff" {
        None
    } else {
        match config.with_project_dir(project_dir) {
            Ok(c) => Some(c),
            Err(e) => return Err((ERR_INVALID_PARAMS, format!("{:#}", e))),
        }
    };
    let cfg = resolved.as_ref().unwrap_or(config);

    let result: anyhow::Result<Value> = match name {
        "fb_info" => runner::run_info(cfg)
            .await
            .and_then(|r| serde_json::to_value(r).map_err(Into::into)),
        "fb_build" => {
            let target = args
                .get("target")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let mode = args
                .get("mode")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let dart_defines: Vec<(String, String)> = args
                .get("dart_defines")
                .and_then(|v| v.as_object())
                .map(|obj| {
                    obj.iter()
                        .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_string())))
                        .collect()
                })
                .unwrap_or_default();
            runner::run_build(
                cfg,
                target.as_deref(),
                mode.as_deref(),
                &dart_defines,
                progress,
            )
            .await
            .and_then(|r| serde_json::to_value(r).map_err(Into::into))
        }
        "fb_test" => {
            let filter = args
                .get("filter")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            let name_pattern = args
                .get("name_pattern")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            runner::run_test(cfg, filter.as_deref(), name_pattern.as_deref(), progress)
                .await
                .and_then(|r| serde_json::to_value(r).map_err(Into::into))
        }
        "fb_analyze" => runner::run_analyze(cfg, progress)
            .await
            .and_then(|r| serde_json::to_value(r).map_err(Into::into)),
        "fb_doctor" => runner::run_doctor(cfg, progress)
            .await
            .and_then(|r| serde_json::to_value(r).map_err(Into::into)),
        "fb_errors_diff" => {
            // Pure, synchronous: no subprocess. Deserialize both arrays,
            // run the multiset diff, serialize the report.
            let parse_arr = |key: &str| -> Result<Vec<crate::diff::DiagInput>, anyhow::Error> {
                let arr = args.get(key).cloned().unwrap_or(Value::Array(vec![]));
                serde_json::from_value(arr)
                    .map_err(|e| anyhow::anyhow!("invalid '{}' array: {}", key, e))
            };
            (|| {
                let base = parse_arr("base")?;
                let head = parse_arr("head")?;
                let report = crate::diff::diff(&base, &head);
                serde_json::to_value(report).map_err(Into::into)
            })()
        }
        "fb_pub_get" => {
            let upgrade = args
                .get("upgrade")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            runner::run_pub_get(cfg, upgrade, progress)
                .await
                .and_then(|r| serde_json::to_value(r).map_err(Into::into))
        }
        other => return Err((ERR_METHOD_NOT_FOUND, format!("unknown tool: {}", other))),
    };

    match result {
        Ok(value) => Ok(json!({
            "content": [{ "type": "text", "text": serde_json::to_string(&value).unwrap_or_default() }],
            "isError": false,
            "structuredContent": value
        })),
        Err(e) => {
            warn!(tool = %name, error = ?e, "tool runner failed");
            Err((ERR_INTERNAL, format!("{:#}", e)))
        }
    }
}

fn ok_response(id: Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn error_response(id: Value, code: i32, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": { "code": code, "message": message }
    })
}

async fn send(stdout: &mut tokio::io::Stdout, value: &Value) -> Result<()> {
    let mut buf = serde_json::to_vec(value)?;
    buf.push(b'\n');
    stdout.write_all(&buf).await?;
    stdout.flush().await?;
    Ok(())
}
