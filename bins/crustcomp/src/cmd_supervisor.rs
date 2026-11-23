use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crust_config::{CrustRoot, StationId};
use crust_ipc::{
    FLAG_ERROR, FLAG_JSON, Frame, Handshake, IpcError, TOPIC_CONTROL_REQ, TOPIC_CONTROL_RESP,
    accept_uds, connect_uds,
};
use crust_marketplace::{
    InstalledPluginRecord, InstalledRegistry, load_installed_registry, validate_identifier,
};
use crust_plugin_sdk::{ControlRequest, ControlResponse, PluginSdkError, send_control_request};
use serde::{Deserialize, Serialize};

const INITIAL_BACKOFF_MS: u64 = 100;
const MAX_BACKOFF_MS: u64 = 30_000;
const BACKOFF_RESET_UPTIME_SECS: u64 = 10;
const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(250);
const STARTUP_READY_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_GRACE_TIMEOUT: Duration = Duration::from_secs(3);

static DAEMON_SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_daemon_signal(_sig: libc::c_int) {
    DAEMON_SIGNAL_STOP.store(true, Ordering::Relaxed);
}

fn install_daemon_signal_handlers() -> Result<(), String> {
    DAEMON_SIGNAL_STOP.store(false, Ordering::Relaxed);
    // SAFETY: `sigaction` is zero-initialized with an async-signal-safe handler
    // that only writes to an `AtomicBool`.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = handle_daemon_signal as *const () as usize;
        libc::sigemptyset(&mut action.sa_mask);
        action.sa_flags = 0;
        if libc::sigaction(libc::SIGTERM, &action, std::ptr::null_mut()) != 0 {
            return Err(format!(
                "failed to install SIGTERM handler: {}",
                std::io::Error::last_os_error()
            ));
        }
        if libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut()) != 0 {
            return Err(format!(
                "failed to install SIGINT handler: {}",
                std::io::Error::last_os_error()
            ));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct EnabledPlugins {
    #[serde(default)]
    plugins: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum DaemonRequest {
    Ping,
    Status,
    StartPlugins { plugins: Vec<String> },
    StopPlugins { plugins: Vec<String> },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DaemonResponse {
    ok: bool,
    message: Option<String>,
    status: Option<SupervisorStatus>,
}

/// JSON-serializable snapshot returned by `crustcomp status --json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SupervisorStatus {
    /// Whether `crustcompd` is currently alive and answering IPC requests.
    pub daemon_running: bool,
    /// OS PID of `crustcompd`, if running.
    pub daemon_pid: Option<u32>,
    /// Per-plugin runtime state.
    pub plugins: Vec<PluginRuntimeStatus>,
}

/// Runtime status of one supervised Plugin.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PluginRuntimeStatus {
    /// Plugin name.
    pub name: String,
    /// Lifecycle state: `running`, `backoff`, `stopped`, or `crashed`.
    pub state: String,
    /// OS PID when running.
    pub pid: Option<u32>,
    /// Seconds since current process launch.
    pub uptime_secs: u64,
    /// Total crash-restart attempts since supervisor start.
    pub restart_count: u32,
    /// Whether the Plugin's control socket (`var/run/<plugin>.sock`) reports healthy.
    pub healthy: bool,
    /// Whether `var/cache/inventory.rkyv` is mapped inside the Plugin.
    pub inventory_mapped: bool,
    /// Station count reported by the Plugin's mapped `inventory.rkyv`.
    pub inventory_stations: usize,
    /// Active Orchestrator fencing generation.
    #[serde(default)]
    pub fencing_generation: u64,
    /// Currently assigned stations (`NET.STA`).
    #[serde(default)]
    pub assigned_stations: Vec<String>,
    /// Active `Scope` visibility filter rules.
    #[serde(default)]
    pub scope_rules: Vec<String>,
    /// Visible stations computed by the Plugin.
    #[serde(default)]
    pub visible_stations: Vec<String>,
}

fn enabled_path(root: &CrustRoot) -> PathBuf {
    root.etc_dir().join("enabled.toml")
}

fn daemon_pid_path(root: &CrustRoot) -> PathBuf {
    root.var_run_dir().join("crustcompd.pid")
}

fn daemon_sock_path(root: &CrustRoot) -> PathBuf {
    root.var_run_dir().join("crustcompd.sock")
}

fn daemon_log_path(root: &CrustRoot) -> PathBuf {
    root.var_log_dir().join("crustcompd.log")
}

fn plugin_log_path(root: &CrustRoot, plugin: &str) -> PathBuf {
    root.var_log_dir().join(format!("{plugin}.log"))
}

fn load_enabled(root: &CrustRoot) -> Result<EnabledPlugins, String> {
    let path = enabled_path(root);
    if !path.is_file() {
        return Ok(EnabledPlugins::default());
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    toml::from_str(&raw).map_err(|e| format!("failed to parse {}: {e}", path.display()))
}

fn write_file_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("failed to create {}: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("toml.tmp");
    {
        let mut f =
            File::create(&tmp).map_err(|e| format!("failed to create {}: {e}", tmp.display()))?;
        f.write_all(bytes)
            .map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
        f.sync_all()
            .map_err(|e| format!("failed to sync {}: {e}", tmp.display()))?;
    }
    fs::rename(&tmp, path).map_err(|e| {
        format!(
            "failed to rename {} -> {}: {e}",
            tmp.display(),
            path.display()
        )
    })
}

fn save_enabled(root: &CrustRoot, enabled: &EnabledPlugins) -> Result<(), String> {
    let rendered = toml::to_string_pretty(enabled)
        .map_err(|e| format!("failed to serialize enabled.toml: {e}"))?;
    write_file_atomic(&enabled_path(root), rendered.as_bytes())
}

/// `crustcomp enable <plugins...>`
pub fn run_enable(root: &CrustRoot, plugins: Vec<String>) -> Result<(), String> {
    let installed = load_installed_registry(root).map_err(|e| e.to_string())?;
    let mut enabled = load_enabled(root)?;

    for name in &plugins {
        validate_identifier("plugin", name).map_err(|e| e.to_string())?;
        if !installed.plugins.iter().any(|p| p.name == *name) {
            return Err(format!("plugin '{name}' is not installed"));
        }
        if !enabled.plugins.iter().any(|p| p == name) {
            enabled.plugins.push(name.clone());
        }
    }

    save_enabled(root, &enabled)?;
    for name in plugins {
        println!("Enabled plugin '{name}'");
    }
    Ok(())
}

/// `crustcomp disable <plugins...>`
pub fn run_disable(root: &CrustRoot, plugins: Vec<String>) -> Result<(), String> {
    let mut enabled = load_enabled(root)?;
    for name in &plugins {
        validate_identifier("plugin", name).map_err(|e| e.to_string())?;
    }
    enabled.plugins.retain(|p| !plugins.contains(p));
    save_enabled(root, &enabled)?;
    for name in plugins {
        println!("Disabled plugin '{name}'");
    }
    Ok(())
}

/// `crustcomp start [--foreground] [plugins...]`
pub fn run_start(root: &CrustRoot, foreground: bool, plugins: Vec<String>) -> Result<(), String> {
    let target_plugins = resolve_target_plugins(root, plugins)?;
    if target_plugins.is_empty() {
        return Err(
            "no enabled plugins to start (run 'crustcomp enable <plugin>' first)".to_string(),
        );
    }
    // Validate dependency order up front before spawning daemon
    let installed = load_installed_registry(root).map_err(|e| e.to_string())?;
    let ordered = topo_sort_plugins(&installed, &target_plugins)?;
    let ordered_names: Vec<String> = ordered.into_iter().map(|r| r.name).collect();

    if foreground {
        return run_daemon(root, ordered_names);
    }

    let sock_path = daemon_sock_path(root);
    if sock_path.exists()
        && let Ok(resp) = send_daemon_request(
            &sock_path,
            &DaemonRequest::StartPlugins {
                plugins: ordered_names.clone(),
            },
        )
    {
        if !resp.ok {
            return Err(resp
                .message
                .unwrap_or_else(|| "daemon failed to start plugins".to_string()));
        }
        println!(
            "Started plugins via running crustcompd: {}",
            ordered_names.join(", ")
        );
        return Ok(());
    }

    spawn_detached_daemon(root, &ordered_names)?;

    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if let Ok(resp) = send_daemon_request(&sock_path, &DaemonRequest::Ping)
            && resp.ok
        {
            println!(
                "Started crustcompd with plugins: {}",
                ordered_names.join(", ")
            );
            return Ok(());
        }
        thread::sleep(Duration::from_millis(50));
    }

    Err(format!(
        "timed out waiting for crustcompd control socket at {}",
        sock_path.display()
    ))
}

/// `crustcomp stop [plugins...]`
pub fn run_stop(root: &CrustRoot, plugins: Vec<String>) -> Result<(), String> {
    let sock_path = daemon_sock_path(root);
    if !sock_path.exists() {
        if plugins.is_empty() {
            println!("crustcompd is not running.");
            return Ok(());
        }
        return Err("crustcompd is not running".to_string());
    }

    let stop_all = plugins.is_empty();
    let resp = send_daemon_request(
        &sock_path,
        &DaemonRequest::StopPlugins {
            plugins: plugins.clone(),
        },
    )?;
    if !resp.ok {
        return Err(resp.message.unwrap_or_else(|| "stop failed".to_string()));
    }

    if stop_all {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if !sock_path.exists() && !daemon_pid_path(root).exists() {
                println!("Stopped all plugins and crustcompd.");
                return Ok(());
            }
            thread::sleep(Duration::from_millis(25));
        }
        return Err("timed out waiting for crustcompd to shut down".to_string());
    }

    println!("Stopped plugins: {}", plugins.join(", "));
    Ok(())
}

/// `crustcomp reload [--json] [plugins...]`
pub fn run_reload(root: &CrustRoot, json: bool, plugins: Vec<String>) -> Result<(), String> {
    let mut responses = Vec::new();
    if plugins.is_empty() {
        let targets = discover_live_plugins(root);
        for name in targets {
            let resp = send_plugin_control(root, &name, &ControlRequest::Reload)?;
            responses.push(resp);
        }
        refresh_daemon_status(root);
        if json {
            let rendered = serde_json::to_string_pretty(&serde_json::json!({
                "reloaded": responses,
            }))
            .map_err(|e| format!("failed to serialize reload JSON: {e}"))?;
            println!("{rendered}");
            return Ok(());
        }
        if responses.is_empty() {
            println!("No running plugins to reload.");
            return Ok(());
        }
        for resp in &responses {
            println!(
                "Reloaded plugin '{}' (pid={}, stations={})",
                resp.plugin, resp.pid, resp.inventory.stations
            );
        }
        return Ok(());
    }

    for name in &plugins {
        let resp = send_plugin_control(root, name, &ControlRequest::Reload)?;
        responses.push(resp);
    }
    refresh_daemon_status(root);

    if json {
        let rendered = serde_json::to_string_pretty(&serde_json::json!({
            "reloaded": responses,
        }))
        .map_err(|e| format!("failed to serialize reload JSON: {e}"))?;
        println!("{rendered}");
    } else {
        for resp in &responses {
            println!(
                "Reloaded plugin '{}' (pid={}, stations={})",
                resp.plugin, resp.pid, resp.inventory.stations
            );
        }
    }
    Ok(())
}

/// Notify all currently live Plugin sockets (`var/run/<plugin>.sock`) to reload `inventory.rkyv`.
///
/// Stopped or stale sockets that cannot be reached are ignored gracefully.
pub fn notify_live_plugins_reload(root: &CrustRoot) -> Vec<String> {
    let mut reloaded = Vec::new();
    for (name, sock_path) in scan_plugin_sockets(root) {
        match send_control_request(&sock_path, "crustcomp-cli", &ControlRequest::Reload) {
            Ok(resp) if resp.ok => reloaded.push(name),
            Ok(resp) => {
                eprintln!(
                    "warning: plugin '{name}' failed live reload after inventory sync: {}",
                    resp.message.unwrap_or(resp.status)
                );
            }
            Err(err) if is_unreachable_socket_error(&err) => {
                // Ignore stopped/stale socket files gracefully.
            }
            Err(err) => {
                eprintln!("warning: failed to notify plugin '{name}' on inventory sync: {err}");
            }
        }
    }
    if !reloaded.is_empty() {
        refresh_daemon_status(root);
    }
    reloaded
}

/// `crustcomp plugin assign-stations <plugin> --generation <N> [stations...]`
pub fn run_plugin_assign_stations(
    root: &CrustRoot,
    plugin: &str,
    generation: u64,
    stations: Vec<String>,
    json: bool,
) -> Result<(), String> {
    let canonical = parse_station_args(&stations)?;
    let resp = send_plugin_control(
        root,
        plugin,
        &ControlRequest::AssignStations {
            generation,
            stations: canonical,
        },
    )?;
    render_control_response(&resp, json, || {
        println!(
            "Assigned {} station(s) to '{}' at generation {}",
            resp.assigned_stations.len(),
            resp.plugin,
            resp.fencing_generation
        );
    })
}

/// `crustcomp plugin unassign-stations <plugin> --generation <N> [stations...]`
pub fn run_plugin_unassign_stations(
    root: &CrustRoot,
    plugin: &str,
    generation: u64,
    stations: Vec<String>,
    json: bool,
) -> Result<(), String> {
    let canonical = parse_station_args(&stations)?;
    let resp = send_plugin_control(
        root,
        plugin,
        &ControlRequest::UnassignStations {
            generation,
            stations: canonical,
        },
    )?;
    render_control_response(&resp, json, || {
        println!(
            "Updated assignments for '{}' at generation {} ({} remaining)",
            resp.plugin,
            resp.fencing_generation,
            resp.assigned_stations.len()
        );
    })
}

/// `crustcomp plugin set-scope <plugin> [rules...]`
pub fn run_plugin_set_scope(
    root: &CrustRoot,
    plugin: &str,
    rules: Vec<String>,
    json: bool,
) -> Result<(), String> {
    let resp = send_plugin_control(root, plugin, &ControlRequest::SetScope { rules })?;
    render_control_response(&resp, json, || {
        println!(
            "Updated scope on '{}' ({} rule(s), {} visible station(s))",
            resp.plugin,
            resp.scope_rules.len(),
            resp.visible_stations.len()
        );
    })
}

/// `crustcomp plugin visible-stations <plugin>`
pub fn run_plugin_visible_stations(
    root: &CrustRoot,
    plugin: &str,
    json: bool,
) -> Result<(), String> {
    let resp = send_plugin_control(root, plugin, &ControlRequest::VisibleStations)?;
    render_control_response(&resp, json, || {
        if resp.visible_stations.is_empty() {
            println!("No visible stations for '{}'.", resp.plugin);
        } else {
            for sta in &resp.visible_stations {
                println!("{sta}");
            }
        }
    })
}

fn parse_station_args(stations: &[String]) -> Result<Vec<String>, String> {
    stations
        .iter()
        .map(|s| {
            StationId::parse(s)
                .map(|id| id.to_string())
                .map_err(|e| e.to_string())
        })
        .collect()
}

fn send_plugin_control(
    root: &CrustRoot,
    plugin: &str,
    request: &ControlRequest,
) -> Result<ControlResponse, String> {
    validate_identifier("plugin", plugin).map_err(|e| e.to_string())?;
    let sock_path = root.var_run_dir().join(format!("{plugin}.sock"));
    if !sock_path.exists() {
        return Err(format!(
            "plugin '{plugin}' is not running (missing {})",
            sock_path.display()
        ));
    }
    let resp = send_control_request(&sock_path, "crustcomp-cli", request).map_err(|e| {
        format!(
            "failed to send control request to plugin '{plugin}' at {}: {e}",
            sock_path.display()
        )
    })?;
    if !resp.ok {
        let detail = resp.message.unwrap_or_else(|| resp.status.clone());
        return Err(format!("{}: {detail}", resp.status));
    }
    Ok(resp)
}

fn render_control_response(
    resp: &ControlResponse,
    json: bool,
    plain: impl FnOnce(),
) -> Result<(), String> {
    if json {
        let rendered = serde_json::to_string_pretty(resp)
            .map_err(|e| format!("failed to serialize control response JSON: {e}"))?;
        println!("{rendered}");
    } else {
        plain();
    }
    Ok(())
}

fn scan_plugin_sockets(root: &CrustRoot) -> Vec<(String, PathBuf)> {
    let run_dir = root.var_run_dir();
    let Ok(entries) = fs::read_dir(&run_dir) else {
        return Vec::new();
    };
    let mut sockets = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("sock") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if stem == "crustcompd" {
            continue;
        }
        sockets.push((stem.to_string(), path));
    }
    sockets.sort_by(|a, b| a.0.cmp(&b.0));
    sockets
}

fn discover_live_plugins(root: &CrustRoot) -> Vec<String> {
    let mut live = BTreeSet::new();
    let daemon_sock = daemon_sock_path(root);
    if daemon_sock.exists()
        && let Ok(resp) = send_daemon_request(&daemon_sock, &DaemonRequest::Status)
        && let Some(status) = resp.status
    {
        for p in status.plugins {
            if p.state == "running" {
                live.insert(p.name);
            }
        }
    }
    for (name, sock_path) in scan_plugin_sockets(root) {
        if !live.contains(&name)
            && send_control_request(&sock_path, "crustcomp-cli", &ControlRequest::Ping)
                .is_ok_and(|r| r.ok)
        {
            live.insert(name);
        }
    }
    live.into_iter().collect()
}

fn refresh_daemon_status(root: &CrustRoot) {
    let daemon_sock = daemon_sock_path(root);
    if daemon_sock.exists() {
        let _ = send_daemon_request(&daemon_sock, &DaemonRequest::Status);
    }
}

fn is_unreachable_socket_error(err: &PluginSdkError) -> bool {
    match err {
        PluginSdkError::Ipc(IpcError::Io(io_err)) | PluginSdkError::Io(io_err) => matches!(
            io_err.kind(),
            ErrorKind::NotFound
                | ErrorKind::ConnectionRefused
                | ErrorKind::ConnectionReset
                | ErrorKind::BrokenPipe
        ),
        _ => false,
    }
}

/// `crustcomp status [--json]`
pub fn run_status(root: &CrustRoot, json: bool) -> Result<(), String> {
    let sock_path = daemon_sock_path(root);
    let status = if sock_path.exists() {
        match send_daemon_request(&sock_path, &DaemonRequest::Status) {
            Ok(resp) => resp.status.unwrap_or(SupervisorStatus {
                daemon_running: true,
                daemon_pid: None,
                plugins: Vec::new(),
            }),
            Err(_) => SupervisorStatus {
                daemon_running: false,
                daemon_pid: None,
                plugins: Vec::new(),
            },
        }
    } else {
        SupervisorStatus {
            daemon_running: false,
            daemon_pid: None,
            plugins: Vec::new(),
        }
    };

    if json {
        let rendered = serde_json::to_string_pretty(&status)
            .map_err(|e| format!("failed to serialize status JSON: {e}"))?;
        println!("{rendered}");
        return Ok(());
    }

    if !status.daemon_running {
        println!("crustcompd: stopped");
        return Ok(());
    }

    println!(
        "crustcompd: running (pid={})",
        status
            .daemon_pid
            .map(|p| p.to_string())
            .unwrap_or_else(|| "unknown".to_string())
    );
    if status.plugins.is_empty() {
        println!("No supervised plugins.");
    } else {
        for p in &status.plugins {
            let pid_str = p
                .pid
                .map(|id| id.to_string())
                .unwrap_or_else(|| "-".to_string());
            println!(
                "{:<16} state={:<8} pid={:<8} uptime={}s restarts={} healthy={} inv_mapped={} stations={}",
                p.name,
                p.state,
                pid_str,
                p.uptime_secs,
                p.restart_count,
                p.healthy,
                p.inventory_mapped,
                p.inventory_stations
            );
        }
    }
    Ok(())
}

/// `crustcomp logs <plugin> [--lines <N>]`
pub fn run_logs(root: &CrustRoot, plugin: &str, lines: usize) -> Result<(), String> {
    validate_identifier("plugin", plugin).map_err(|e| e.to_string())?;
    let path = plugin_log_path(root, plugin);
    if !path.is_file() {
        return Err(format!("log file not found at {}", path.display()));
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let all_lines: Vec<&str> = raw.lines().collect();
    let start = all_lines.len().saturating_sub(lines);
    for line in &all_lines[start..] {
        println!("{line}");
    }
    Ok(())
}

/// Internal `crustcomp __daemon` entrypoint.
pub fn run_daemon(root: &CrustRoot, plugins: Vec<String>) -> Result<(), String> {
    install_daemon_signal_handlers()?;
    fs::create_dir_all(root.var_run_dir()).map_err(|e| format!("failed to create var/run: {e}"))?;
    fs::create_dir_all(root.var_log_dir()).map_err(|e| format!("failed to create var/log: {e}"))?;

    let target_plugins = resolve_target_plugins(root, plugins)?;
    let installed = load_installed_registry(root).map_err(|e| e.to_string())?;
    let ordered = topo_sort_plugins(&installed, &target_plugins)?;

    let mut supervisor = Supervisor::new(root.clone())?;
    supervisor.start_ordered(&ordered)?;
    supervisor.bind_socket()?;
    supervisor.serve_loop()
}

fn resolve_target_plugins(root: &CrustRoot, explicit: Vec<String>) -> Result<Vec<String>, String> {
    if explicit.is_empty() {
        return Ok(load_enabled(root)?.plugins);
    }
    for name in &explicit {
        validate_identifier("plugin", name).map_err(|e| e.to_string())?;
    }
    Ok(explicit)
}

fn topo_sort_plugins(
    installed: &InstalledRegistry,
    target_names: &[String],
) -> Result<Vec<InstalledPluginRecord>, String> {
    let by_name: BTreeMap<&str, &InstalledPluginRecord> = installed
        .plugins
        .iter()
        .map(|r| (r.name.as_str(), r))
        .collect();

    let target_set: BTreeSet<&str> = target_names.iter().map(String::as_str).collect();
    let mut in_degree: BTreeMap<&str, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<&str, Vec<&str>> = BTreeMap::new();

    for name in &target_set {
        let rec = by_name
            .get(name)
            .ok_or_else(|| format!("plugin '{name}' is not installed"))?;
        in_degree.entry(name).or_insert(0);
        for dep in &rec.dependencies {
            if !by_name.contains_key(dep.as_str()) {
                return Err(format!(
                    "cannot start '{name}': required dependency '{dep}' is not installed"
                ));
            }
            if !target_set.contains(dep.as_str()) {
                return Err(format!(
                    "cannot start '{name}': required dependency '{dep}' is not enabled"
                ));
            }
            *in_degree.entry(name).or_insert(0) += 1;
            dependents.entry(dep.as_str()).or_default().push(name);
        }
    }

    let mut queue: VecDeque<&str> = in_degree
        .iter()
        .filter_map(|(&name, &deg)| if deg == 0 { Some(name) } else { None })
        .collect();
    let mut ordered = Vec::with_capacity(target_set.len());

    while let Some(name) = queue.pop_front() {
        if let Some(rec) = by_name.get(name) {
            ordered.push((*rec).clone());
        }
        if let Some(children) = dependents.get(name) {
            for child in children {
                if let Some(deg) = in_degree.get_mut(child) {
                    *deg -= 1;
                    if *deg == 0 {
                        queue.push_back(child);
                    }
                }
            }
        }
    }

    if ordered.len() != target_set.len() {
        return Err("dependency cycle detected among enabled plugins".to_string());
    }
    Ok(ordered)
}

fn spawn_detached_daemon(root: &CrustRoot, ordered_plugins: &[String]) -> Result<(), String> {
    fs::create_dir_all(root.var_log_dir()).map_err(|e| format!("failed to create var/log: {e}"))?;
    let exe = std::env::current_exe()
        .map_err(|e| format!("failed to resolve current crustcomp executable: {e}"))?;
    let log_file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(daemon_log_path(root))
        .map_err(|e| format!("failed to open crustcompd.log: {e}"))?;
    let err_file = log_file
        .try_clone()
        .map_err(|e| format!("failed to clone crustcompd.log handle: {e}"))?;

    let mut cmd = Command::new(exe);
    cmd.arg("--root")
        .arg(root.path())
        .arg("__daemon")
        .args(ordered_plugins)
        .stdin(Stdio::null())
        .stdout(Stdio::from(log_file))
        .stderr(Stdio::from(err_file));

    // SAFETY: `setsid()` is async-signal-safe and detaches the child daemon from the CLI session.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    cmd.spawn()
        .map_err(|e| format!("failed to spawn crustcompd daemon: {e}"))?;
    Ok(())
}

fn send_daemon_request(sock_path: &Path, req: &DaemonRequest) -> Result<DaemonResponse, String> {
    let (mut conn, _peer) =
        connect_uds(sock_path, &Handshake::new("crustcomp-cli")).map_err(|e| {
            format!(
                "failed to connect to crustcompd at {}: {e}",
                sock_path.display()
            )
        })?;
    let _ = conn
        .get_ref()
        .set_read_timeout(Some(Duration::from_secs(5)));
    let _ = conn
        .get_ref()
        .set_write_timeout(Some(Duration::from_secs(5)));
    conn.send_json(TOPIC_CONTROL_REQ, req)
        .map_err(|e| format!("failed to send request to crustcompd: {e}"))?;
    let (_topic, _flags, resp): (u16, u8, DaemonResponse) = conn
        .recv_json()
        .map_err(|e| format!("failed to read response from crustcompd: {e}"))?;
    Ok(resp)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PluginState {
    Running,
    Backoff,
    Stopped,
    Crashed,
}

impl PluginState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Backoff => "backoff",
            Self::Stopped => "stopped",
            Self::Crashed => "crashed",
        }
    }
}

struct ManagedPlugin {
    record: InstalledPluginRecord,
    state: PluginState,
    child: Option<Child>,
    started_at: Option<Instant>,
    restart_count: u32,
    backoff_ms: u64,
    next_restart_at: Option<Instant>,
    healthy: bool,
    inventory_mapped: bool,
    inventory_stations: usize,
    fencing_generation: u64,
    assigned_stations: Vec<String>,
    scope_rules: Vec<String>,
    visible_stations: Vec<String>,
}

impl ManagedPlugin {
    fn new(record: InstalledPluginRecord) -> Self {
        Self {
            record,
            state: PluginState::Stopped,
            child: None,
            started_at: None,
            restart_count: 0,
            backoff_ms: INITIAL_BACKOFF_MS,
            next_restart_at: None,
            healthy: false,
            inventory_mapped: false,
            inventory_stations: 0,
            fencing_generation: 0,
            assigned_stations: Vec::new(),
            scope_rules: Vec::new(),
            visible_stations: Vec::new(),
        }
    }

    fn status(&self) -> PluginRuntimeStatus {
        let pid = self.child.as_ref().map(Child::id);
        let uptime_secs = if self.state == PluginState::Running {
            self.started_at.map(|t| t.elapsed().as_secs()).unwrap_or(0)
        } else {
            0
        };
        PluginRuntimeStatus {
            name: self.record.name.clone(),
            state: self.state.as_str().to_string(),
            pid,
            uptime_secs,
            restart_count: self.restart_count,
            healthy: self.healthy,
            inventory_mapped: self.inventory_mapped,
            inventory_stations: self.inventory_stations,
            fencing_generation: self.fencing_generation,
            assigned_stations: self.assigned_stations.clone(),
            scope_rules: self.scope_rules.clone(),
            visible_stations: self.visible_stations.clone(),
        }
    }
}

struct Supervisor {
    root: CrustRoot,
    plugins: Vec<ManagedPlugin>,
    listener: Option<UnixListener>,
    pid_path: PathBuf,
    sock_path: PathBuf,
    last_health_poll: Instant,
    stopping: bool,
}

impl Supervisor {
    fn new(root: CrustRoot) -> Result<Self, String> {
        let pid_path = daemon_pid_path(&root);
        let sock_path = daemon_sock_path(&root);
        fs::write(&pid_path, format!("{}\n", std::process::id()))
            .map_err(|e| format!("failed to write {}: {e}", pid_path.display()))?;
        Ok(Self {
            root,
            plugins: Vec::new(),
            listener: None,
            pid_path,
            sock_path,
            last_health_poll: Instant::now(),
            stopping: false,
        })
    }

    fn bind_socket(&mut self) -> Result<(), String> {
        if self.listener.is_some() {
            return Ok(());
        }
        match fs::remove_file(&self.sock_path) {
            Ok(()) => {}
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "failed to remove stale {}: {err}",
                    self.sock_path.display()
                ));
            }
        }
        let listener = UnixListener::bind(&self.sock_path)
            .map_err(|e| format!("failed to bind {}: {e}", self.sock_path.display()))?;
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("failed to configure nonblocking socket: {e}"))?;
        self.listener = Some(listener);
        Ok(())
    }

    fn start_ordered(&mut self, ordered: &[InstalledPluginRecord]) -> Result<(), String> {
        for rec in ordered {
            if let Some(existing) = self.plugins.iter_mut().find(|p| p.record.name == rec.name) {
                existing.record = rec.clone();
                if existing.state == PluginState::Running {
                    continue;
                }
            } else {
                self.plugins.push(ManagedPlugin::new(rec.clone()));
            }

            let idx = self
                .plugins
                .iter()
                .position(|p| p.record.name == rec.name)
                .ok_or_else(|| format!("missing plugin slot for '{}'", rec.name))?;
            self.spawn_and_wait_ready(idx)?;
        }
        Ok(())
    }

    fn spawn_and_wait_ready(&mut self, idx: usize) -> Result<(), String> {
        self.spawn_plugin(idx)?;
        let deadline = Instant::now() + STARTUP_READY_TIMEOUT;
        while Instant::now() < deadline {
            if self.poll_child_exit(idx) {
                // Crashed during startup; scheduled for exponential backoff restart
                return Ok(());
            }
            if self.poll_plugin_health(idx) {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Ok(())
    }

    fn spawn_plugin(&mut self, idx: usize) -> Result<(), String> {
        let managed = &mut self.plugins[idx];
        let name = &managed.record.name;
        let bin_path = self
            .root
            .plugins_dir()
            .join(name)
            .join(&managed.record.entrypoint);
        if !bin_path.is_file() {
            managed.state = PluginState::Crashed;
            return Err(format!(
                "entrypoint binary for plugin '{name}' missing at {}",
                bin_path.display()
            ));
        }

        let log_path = plugin_log_path(&self.root, name);
        let stdout_file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(|e| format!("failed to open {}: {e}", log_path.display()))?;
        let stderr_file = stdout_file
            .try_clone()
            .map_err(|e| format!("failed to clone {}: {e}", log_path.display()))?;

        let child = Command::new(&bin_path)
            .env("CRUSTCOMP_ROOT", self.root.path())
            .env("CRUSTCOMP_PLUGIN_NAME", name)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file))
            .spawn()
            .map_err(|e| format!("failed to spawn plugin '{name}': {e}"))?;

        managed.child = Some(child);
        managed.state = PluginState::Running;
        managed.started_at = Some(Instant::now());
        managed.next_restart_at = None;
        managed.healthy = false;
        Ok(())
    }

    fn poll_child_exit(&mut self, idx: usize) -> bool {
        let managed = &mut self.plugins[idx];
        let Some(child) = managed.child.as_mut() else {
            return false;
        };
        match child.try_wait() {
            Ok(Some(status)) => {
                managed.child = None;
                managed.healthy = false;
                if managed.state == PluginState::Stopped {
                    return true;
                }
                let ran_secs = managed
                    .started_at
                    .map(|t| t.elapsed().as_secs())
                    .unwrap_or(0);
                if ran_secs >= BACKOFF_RESET_UPTIME_SECS {
                    managed.backoff_ms = INITIAL_BACKOFF_MS;
                }
                let delay = managed.backoff_ms;
                managed.backoff_ms = (managed.backoff_ms.saturating_mul(2)).min(MAX_BACKOFF_MS);
                managed.restart_count = managed.restart_count.saturating_add(1);
                managed.state = PluginState::Backoff;
                managed.next_restart_at = Some(Instant::now() + Duration::from_millis(delay));

                if let Ok(mut f) = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(plugin_log_path(&self.root, &managed.record.name))
                {
                    let _ = writeln!(
                        f,
                        "{{\"level\":\"WARN\",\"plugin\":\"{}\",\"msg\":\"exited with status {}; restarting in {}ms\"}}",
                        managed.record.name, status, delay
                    );
                }
                true
            }
            Ok(None) => false,
            Err(_) => false,
        }
    }

    fn poll_plugin_health(&mut self, idx: usize) -> bool {
        let managed = &mut self.plugins[idx];
        if managed.state != PluginState::Running {
            return false;
        }
        let sock = self
            .root
            .var_run_dir()
            .join(format!("{}.sock", managed.record.name));
        if !sock.exists() {
            managed.healthy = false;
            return false;
        }
        match send_control_request(&sock, "crustcompd", &ControlRequest::Status) {
            Ok(resp) => {
                managed.healthy = resp.ok;
                managed.inventory_mapped = resp.inventory.mapped;
                managed.inventory_stations = resp.inventory.stations;
                managed.fencing_generation = resp.fencing_generation;
                managed.assigned_stations = resp.assigned_stations;
                managed.scope_rules = resp.scope_rules;
                managed.visible_stations = resp.visible_stations;
                resp.ok
            }
            Err(_) => {
                managed.healthy = false;
                false
            }
        }
    }

    fn serve_loop(&mut self) -> Result<(), String> {
        while !self.stopping && !DAEMON_SIGNAL_STOP.load(Ordering::Relaxed) {
            self.accept_pending_clients();
            self.tick_plugins();
            thread::sleep(Duration::from_millis(25));
        }

        self.stop_all_reverse();
        Ok(())
    }

    fn accept_pending_clients(&mut self) {
        loop {
            let accept_res = match self.listener.as_ref() {
                Some(listener) => listener.accept(),
                None => return,
            };
            match accept_res {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    self.handle_client(stream);
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }

    fn handle_client(&mut self, stream: std::os::unix::net::UnixStream) {
        let (mut conn, _peer) = match accept_uds(stream, &Handshake::new("crustcompd")) {
            Ok(pair) => pair,
            Err(_) => return,
        };
        let (topic, _flags, req): (u16, u8, DaemonRequest) = match conn.recv_json() {
            Ok(parsed) => parsed,
            Err(err) => {
                let resp = DaemonResponse {
                    ok: false,
                    message: Some(err.to_string()),
                    status: None,
                };
                let _ = conn.send_frame(&Frame {
                    topic_id: TOPIC_CONTROL_RESP,
                    flags: FLAG_JSON | FLAG_ERROR,
                    payload: serde_json::to_vec(&resp).unwrap_or_default(),
                });
                return;
            }
        };
        if topic != TOPIC_CONTROL_REQ {
            return;
        }

        let resp = match req {
            DaemonRequest::Ping => DaemonResponse {
                ok: true,
                message: Some("pong".to_string()),
                status: None,
            },
            DaemonRequest::Status => {
                for i in 0..self.plugins.len() {
                    self.poll_child_exit(i);
                    self.poll_plugin_health(i);
                }
                DaemonResponse {
                    ok: true,
                    message: None,
                    status: Some(self.snapshot_status()),
                }
            }
            DaemonRequest::StartPlugins { plugins } => {
                match load_installed_registry(&self.root)
                    .map_err(|e| e.to_string())
                    .and_then(|reg| topo_sort_plugins(&reg, &plugins))
                    .and_then(|ordered| self.start_ordered(&ordered))
                {
                    Ok(()) => DaemonResponse {
                        ok: true,
                        message: None,
                        status: Some(self.snapshot_status()),
                    },
                    Err(err) => DaemonResponse {
                        ok: false,
                        message: Some(err),
                        status: None,
                    },
                }
            }
            DaemonRequest::StopPlugins { plugins } => {
                if plugins.is_empty() {
                    self.stopping = true;
                    DaemonResponse {
                        ok: true,
                        message: Some("stopping supervisor".to_string()),
                        status: None,
                    }
                } else {
                    self.stop_selected(&plugins);
                    DaemonResponse {
                        ok: true,
                        message: None,
                        status: Some(self.snapshot_status()),
                    }
                }
            }
        };

        let _ = conn.send_json(TOPIC_CONTROL_RESP, &resp);
    }

    fn tick_plugins(&mut self) {
        let now = Instant::now();
        let should_poll_health = now.duration_since(self.last_health_poll) >= HEALTH_POLL_INTERVAL;
        if should_poll_health {
            self.last_health_poll = now;
        }

        for i in 0..self.plugins.len() {
            if self.plugins[i].state == PluginState::Running {
                self.poll_child_exit(i);
                if should_poll_health && self.plugins[i].state == PluginState::Running {
                    self.poll_plugin_health(i);
                }
            }
            if self.plugins[i].state == PluginState::Backoff
                && let Some(due) = self.plugins[i].next_restart_at
                && Instant::now() >= due
            {
                let _ = self.spawn_plugin(i);
            }
        }
    }

    fn snapshot_status(&self) -> SupervisorStatus {
        SupervisorStatus {
            daemon_running: true,
            daemon_pid: Some(std::process::id()),
            plugins: self.plugins.iter().map(ManagedPlugin::status).collect(),
        }
    }

    fn stop_selected(&mut self, names: &[String]) {
        for idx in (0..self.plugins.len()).rev() {
            if names.contains(&self.plugins[idx].record.name) {
                stop_managed_plugin(&mut self.plugins[idx]);
            }
        }
    }

    fn stop_all_reverse(&mut self) {
        for idx in (0..self.plugins.len()).rev() {
            stop_managed_plugin(&mut self.plugins[idx]);
        }
    }
}

impl Drop for Supervisor {
    fn drop(&mut self) {
        self.stop_all_reverse();
        if self.listener.take().is_some() {
            let _ = fs::remove_file(&self.sock_path);
        }
        let _ = fs::remove_file(&self.pid_path);
    }
}

fn stop_managed_plugin(managed: &mut ManagedPlugin) {
    managed.state = PluginState::Stopped;
    managed.healthy = false;
    managed.next_restart_at = None;
    let Some(mut child) = managed.child.take() else {
        return;
    };
    let pid = child.id() as libc::pid_t;
    // SAFETY: `pid` belongs to the live `Child` owned by `managed`.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }

    let deadline = Instant::now() + STOP_GRACE_TIMEOUT;
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }

    // SAFETY: Process did not exit within grace period; send SIGKILL and reap.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_record(name: &str, deps: &[&str]) -> InstalledPluginRecord {
        InstalledPluginRecord {
            name: name.to_string(),
            version: "0.1.0".to_string(),
            marketplace: None,
            source_archive: "local".to_string(),
            sha256: "00".to_string(),
            entrypoint: name.to_string(),
            crustcomp_api: "^0.1.0".to_string(),
            ipc_proto: "1.0".to_string(),
            os: "linux".to_string(),
            arch: "x86_64".to_string(),
            dependencies: deps.iter().map(|s| (*s).to_string()).collect(),
            provides: Vec::new(),
            consumes: Vec::new(),
        }
    }

    #[test]
    fn topo_sort_orders_dependencies_and_detects_cycles() {
        let reg = InstalledRegistry {
            plugins: vec![
                fake_record("c", &["b"]),
                fake_record("b", &["a"]),
                fake_record("a", &[]),
            ],
        };
        let ordered = topo_sort_plugins(&reg, &["c".to_string(), "b".to_string(), "a".to_string()])
            .expect("topo sort");
        let names: Vec<&str> = ordered.iter().map(|r| r.name.as_str()).collect();
        assert_eq!(names, vec!["a", "b", "c"]);

        let missing_dep = topo_sort_plugins(&reg, &["b".to_string()]);
        assert!(missing_dep.is_err());

        let cyclic = InstalledRegistry {
            plugins: vec![fake_record("x", &["y"]), fake_record("y", &["x"])],
        };
        let cycle_err = topo_sort_plugins(&cyclic, &["x".to_string(), "y".to_string()]);
        assert!(cycle_err.is_err());
    }
}
