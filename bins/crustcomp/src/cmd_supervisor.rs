use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixListener;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use crustcomp_sdk::config::{CrustRoot, StationId, write_file_atomic};
use crustcomp_sdk::ipc::{
    FLAG_ERROR, FLAG_JSON, Frame, FrameConn, Handshake, IpcError, TOPIC_CONTROL_REQ,
    TOPIC_CONTROL_RESP, connect_uds,
};
use crustcomp_sdk::marketplace::{
    InstalledPluginRecord, InstalledRegistry, load_installed_registry, validate_identifier,
    validate_plugin_name,
};
use crustcomp_sdk::plugin::{
    ControlRequest, ControlResponse, PluginSdkError, send_control_request,
    send_control_request_with_timeout,
};
use serde::{Deserialize, Serialize};

const INITIAL_BACKOFF_MS: u64 = 100;
const MAX_BACKOFF_MS: u64 = 30_000;
const BACKOFF_RESET_UPTIME_SECS: u64 = 10;
const HEALTH_POLL_INTERVAL: Duration = Duration::from_millis(250);
const STARTUP_READY_TIMEOUT: Duration = Duration::from_secs(5);
/// Per-probe bound on connect, handshake, request, and response for supervisor health polls.
const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_millis(500);
/// A Running plugin whose control socket fails every probe this long is terminated and restarted.
/// Also the grace after a start for the first `Health` answer the Plugin contract requires.
const UNRESPONSIVE_RESTART_AFTER: Duration = Duration::from_secs(30);
const DAEMON_START_BASE_TIMEOUT: Duration = Duration::from_secs(5);
const DAEMON_START_MIN_TIMEOUT: Duration = Duration::from_secs(10);
const DAEMON_START_PER_PLUGIN_MARGIN: Duration = Duration::from_secs(1);
const DEFAULT_STOP_GRACE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_STOP_GRACE_TIMEOUT_SECS: u64 = 3600;
const DAEMON_STOP_BASE_TIMEOUT: Duration = Duration::from_secs(5);
const DAEMON_STOP_MIN_TIMEOUT: Duration = Duration::from_secs(10);
const DAEMON_STOP_PER_PLUGIN_MARGIN: Duration = Duration::from_secs(1);
/// Total wall-clock budget for one CLI client's handshake plus request read; slower clients are dropped.
const CLIENT_REQUEST_BUDGET: Duration = Duration::from_millis(250);
/// Write timeout for the response to a CLI client.
const CLIENT_RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);
/// Most clients one `accept_pending_clients` call serves, so a connection flood cannot starve `tick_plugins`.
const MAX_CLIENTS_PER_ACCEPT: usize = 8;
const LOG_TAIL_CHUNK_BYTES: usize = 64 * 1024;

static DAEMON_SIGNAL_STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn handle_daemon_signal(_sig: libc::c_int) {
    DAEMON_SIGNAL_STOP.store(true, Ordering::Relaxed);
}

/// `UnixStream` whose reads and writes share one absolute deadline (re-arming the socket timeout to
/// the time left before each call) and fail early once `DAEMON_SIGNAL_STOP` is set.
struct DeadlineStream {
    stream: std::os::unix::net::UnixStream,
    deadline: Instant,
}

impl DeadlineStream {
    fn remaining(&self) -> std::io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || DAEMON_SIGNAL_STOP.load(Ordering::Relaxed) {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok(left)
    }
}

impl Read for DeadlineStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buf)
    }
}

impl Write for DeadlineStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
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
    /// Lifecycle state: `running`, `backoff`, `stopping`, `stopped`, or `crashed`.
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
    /// Running but never answered `Health` within the grace period, so the Plugin contract is unmet.
    #[serde(default)]
    pub contract_unmet: bool,
}

fn enabled_path(root: &CrustRoot) -> PathBuf {
    root.etc_dir().join("enabled.toml")
}

fn daemon_pid_path(root: &CrustRoot) -> PathBuf {
    root.var_run_dir().join("crustcompd.pid")
}

fn daemon_lock_path(root: &CrustRoot) -> PathBuf {
    root.var_run_dir().join("crustcompd.lock")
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

fn save_enabled(root: &CrustRoot, enabled: &EnabledPlugins) -> Result<(), String> {
    let rendered = toml::to_string_pretty(enabled)
        .map_err(|e| format!("failed to serialize enabled.toml: {e}"))?;
    write_file_atomic(&enabled_path(root), rendered.as_bytes()).map_err(|e| e.to_string())
}

/// Drop `name` from `enabled.toml`; the file is rewritten only if the name was listed.
pub(crate) fn remove_from_enabled(root: &CrustRoot, name: &str) -> Result<(), String> {
    let mut enabled = load_enabled(root)?;
    let before = enabled.plugins.len();
    enabled.plugins.retain(|p| p != name);
    if enabled.plugins.len() != before {
        save_enabled(root, &enabled)?;
    }
    Ok(())
}

/// `crustcomp enable <plugins...>`
pub fn run_enable(root: &CrustRoot, plugins: Vec<String>) -> Result<(), String> {
    let installed = load_installed_registry(root).map_err(|e| e.to_string())?;
    let mut enabled = load_enabled(root)?;

    for name in &plugins {
        validate_plugin_name(name).map_err(|e| e.to_string())?;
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

    let sock_path = daemon_sock_path(root);
    if !foreground {
        let start_timeout = compute_start_wait_timeout(target_plugins.len());
        match try_send_daemon_request_with_timeout(
            &sock_path,
            &DaemonRequest::StartPlugins {
                plugins: target_plugins.clone(),
            },
            start_timeout,
        ) {
            Ok(resp) => {
                if !resp.ok {
                    return Err(resp
                        .message
                        .unwrap_or_else(|| "daemon failed to start plugins".to_string()));
                }
                println!(
                    "Started plugins via running crustcompd: {}",
                    target_plugins.join(", ")
                );
                return Ok(());
            }
            Err(DaemonRpcError::Unreachable(_)) => {
                // Daemon socket is missing or stale (ConnectionRefused); proceed to cold start.
            }
            Err(DaemonRpcError::Other(err)) => {
                return Err(err);
            }
        }
    }

    // Validate dependency order up front before spawning daemon
    let installed = load_installed_registry(root).map_err(|e| e.to_string())?;
    let ordered = topo_sort_plugins(&installed, &target_plugins)?;
    let ordered_names: Vec<String> = ordered.into_iter().map(|r| r.name).collect();

    if foreground {
        return run_daemon(root, ordered_names);
    }

    spawn_detached_daemon(root, &ordered_names)?;

    let deadline = Instant::now() + compute_start_wait_timeout(ordered_names.len());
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

fn scale_plugin_timeout(
    base: Duration,
    min: Duration,
    per_plugin: Duration,
    plugin_count: usize,
) -> Duration {
    let scaled = base + per_plugin.saturating_mul(u32::try_from(plugin_count).unwrap_or(u32::MAX));
    scaled.max(min)
}

fn compute_start_wait_timeout(plugin_count: usize) -> Duration {
    scale_plugin_timeout(
        DAEMON_START_BASE_TIMEOUT,
        DAEMON_START_MIN_TIMEOUT,
        STARTUP_READY_TIMEOUT + DAEMON_START_PER_PLUGIN_MARGIN,
        plugin_count,
    )
}

fn load_toml_table(path: &Path) -> Option<toml::Table> {
    let raw = match fs::read_to_string(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == ErrorKind::NotFound => return None,
        Err(err) => {
            eprintln!(
                "WARN: failed to read supervisor config {}: {err}; ignoring layer",
                path.display()
            );
            return None;
        }
    };
    match toml::from_str::<toml::Table>(&raw) {
        Ok(table) => Some(table),
        Err(err) => {
            eprintln!(
                "WARN: failed to parse supervisor config {}: {err}; ignoring layer",
                path.display()
            );
            None
        }
    }
}

fn parse_stop_grace_secs(table: &toml::Table, context: &str) -> Option<Duration> {
    let val = table.get("stop_grace_timeout_secs")?;
    let Some(secs) = val.as_integer() else {
        eprintln!("WARN: {context}: stop_grace_timeout_secs must be an integer; ignoring override");
        return None;
    };
    if secs < 1 {
        eprintln!(
            "WARN: {context}: stop_grace_timeout_secs ({secs}) must be >= 1; ignoring override"
        );
        return None;
    }
    let secs_u64 = secs as u64;
    if secs_u64 > MAX_STOP_GRACE_TIMEOUT_SECS {
        eprintln!(
            "WARN: {context}: stop_grace_timeout_secs ({secs_u64}) exceeds max {MAX_STOP_GRACE_TIMEOUT_SECS}s; clamping to {MAX_STOP_GRACE_TIMEOUT_SECS}s"
        );
        return Some(Duration::from_secs(MAX_STOP_GRACE_TIMEOUT_SECS));
    }
    Some(Duration::from_secs(secs_u64))
}

fn child_table<'a>(
    table: &'a toml::Table,
    key: &str,
    path: &Path,
    section_label: &str,
) -> Option<&'a toml::Table> {
    let val = table.get(key)?;
    match val.as_table() {
        Some(section) => Some(section),
        None => {
            eprintln!(
                "WARN: {}: [{section_label}] must be a table; ignoring layer",
                path.display()
            );
            None
        }
    }
}

fn load_file_supervisor_grace(path: &Path) -> Option<Duration> {
    let table = load_toml_table(path)?;
    let sup = child_table(&table, "supervisor", path, "supervisor")?;
    parse_stop_grace_secs(sup, &format!("{} [supervisor]", path.display()))
}

fn resolve_stop_grace_timeout(root: &CrustRoot, plugin: &str) -> Duration {
    let mut grace = DEFAULT_STOP_GRACE_TIMEOUT;
    if let Err(err) = validate_identifier("plugin", plugin) {
        eprintln!(
            "WARN: invalid plugin identifier '{plugin}' ({err}); using default stop grace timeout ({}s)",
            grace.as_secs()
        );
        return grace;
    }

    if let Some(d) = load_file_supervisor_grace(&root.plugin_defaults_path(plugin)) {
        grace = d;
    }

    let global_path = root.global_config_path();
    if let Some(table) = load_toml_table(&global_path)
        && let Some(sup) = child_table(&table, "supervisor", &global_path, "supervisor")
    {
        if let Some(d) =
            parse_stop_grace_secs(sup, &format!("{} [supervisor]", global_path.display()))
        {
            grace = d;
        }
        if let Some(plugins_table) = child_table(sup, "plugins", &global_path, "supervisor.plugins")
            && let Some(plugin_table) = child_table(
                plugins_table,
                plugin,
                &global_path,
                &format!("supervisor.plugins.{plugin}"),
            )
            && let Some(d) = parse_stop_grace_secs(
                plugin_table,
                &format!("{} [supervisor.plugins.{plugin}]", global_path.display()),
            )
        {
            grace = d;
        }
    }

    if let Some(d) = load_file_supervisor_grace(&root.plugin_override_path(plugin)) {
        grace = d;
    }

    grace
}

fn compute_stop_wait_timeout_for(grace_timeouts: &[Duration]) -> Duration {
    let total_plugin_wait = grace_timeouts.iter().fold(Duration::ZERO, |acc, grace| {
        acc.saturating_add(grace.saturating_add(DAEMON_STOP_PER_PLUGIN_MARGIN))
    });
    DAEMON_STOP_BASE_TIMEOUT
        .saturating_add(total_plugin_wait)
        .max(DAEMON_STOP_MIN_TIMEOUT)
}

/// `crustcomp stop [plugins...]`
pub fn run_stop(root: &CrustRoot, plugins: Vec<String>) -> Result<(), String> {
    let sock_path = daemon_sock_path(root);
    let not_running = |plugins: &[String]| {
        if plugins.is_empty() {
            println!("crustcompd is not running.");
            return Ok(());
        }
        Err("crustcompd is not running".to_string())
    };
    if !sock_path.exists() {
        return not_running(&plugins);
    }

    let stop_all = plugins.is_empty();
    // The daemon only signals plugins (SIGTERM, SIGKILL at the grace deadline) from its tick
    // loop, so the request itself returns at once; the wait for exit happens below.
    // A socket file left by a crashed daemon refuses connections: same as "not running".
    let resp = match try_send_daemon_request_with_timeout(
        &sock_path,
        &DaemonRequest::StopPlugins {
            plugins: plugins.clone(),
        },
        Duration::from_secs(5),
    ) {
        Ok(resp) => resp,
        Err(DaemonRpcError::Unreachable(_)) => return not_running(&plugins),
        Err(err) => return Err(err.into_string()),
    };
    if !resp.ok {
        return Err(resp.message.unwrap_or_else(|| "stop failed".to_string()));
    }

    if stop_all {
        let grace_timeouts: Vec<Duration> = resp
            .status
            .as_ref()
            .map(|s| {
                s.plugins
                    .iter()
                    .filter(|p| p.pid.is_some() || p.state == "running")
                    .map(|p| resolve_stop_grace_timeout(root, &p.name))
                    .collect()
            })
            .unwrap_or_default();
        let deadline = Instant::now() + compute_stop_wait_timeout_for(&grace_timeouts);
        while Instant::now() < deadline {
            if !sock_path.exists() && !daemon_pid_path(root).exists() {
                println!("Stopped all plugins and crustcompd.");
                return Ok(());
            }
            thread::sleep(Duration::from_millis(25));
        }
        return Err("timed out waiting for crustcompd to shut down".to_string());
    }

    // `stop X` must still return only after X has exited (deploys swap binaries right after).
    let grace_timeouts: Vec<Duration> = plugins
        .iter()
        .map(|name| resolve_stop_grace_timeout(root, name))
        .collect();
    let deadline = Instant::now() + compute_stop_wait_timeout_for(&grace_timeouts);
    let mut status = resp.status;
    loop {
        let alive = |s: &SupervisorStatus| {
            s.plugins
                .iter()
                .any(|p| plugins.contains(&p.name) && p.pid.is_some())
        };
        if !status.as_ref().is_some_and(alive) {
            break;
        }
        if Instant::now() >= deadline {
            return Err(format!(
                "timed out waiting for plugin(s) to exit: {}",
                plugins.join(", ")
            ));
        }
        thread::sleep(Duration::from_millis(50));
        status = send_daemon_request_with_timeout(
            &sock_path,
            &DaemonRequest::Status,
            Duration::from_secs(5),
        )?
        .status;
    }

    println!("Stopped plugins: {}", plugins.join(", "));
    Ok(())
}

/// `crustcomp stop --remove-shm`: remove this root's own `/dev/shm` directory, for uninstall.
///
/// A plain stop keeps it, so that a consumer that starts before `seedcrust` still finds a ring.
pub fn run_remove_shm(root: &CrustRoot) -> Result<(), String> {
    let live = discover_live_plugins(root);
    if !live.is_empty() {
        return Err(format!(
            "not removing shared memory, still running: {}",
            live.join(", ")
        ));
    }
    let dir = root.shm_dir();
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    // Only the directory named after this root. A configured one may hold other people's files.
    let automatic = dir.parent() == Some(Path::new("/dev/shm"))
        && dir
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with(&format!("crustcomp-{uid}-")))
        && !shm_dir_is_configured(root)?;
    if !automatic {
        println!(
            "No automatic shared memory directory to remove; {} is left as it is.",
            dir.display()
        );
        return Ok(());
    }
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() && meta.uid() == uid => {
            fs::remove_dir_all(&dir)
                .map_err(|e| format!("failed to remove {}: {e}", dir.display()))?;
            println!("Removed {}", dir.display());
        }
        Ok(_) => println!("Left {}: not a directory of this user.", dir.display()),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot check {}: {e}", dir.display())),
    }
    Ok(())
}

/// Whether `CRUSTCOMP_SHM_DIR` or `[ipc].shm_dir` names the directory.
fn shm_dir_is_configured(root: &CrustRoot) -> Result<bool, String> {
    if std::env::var_os("CRUSTCOMP_SHM_DIR").is_some_and(|v| !v.is_empty()) {
        return Ok(true);
    }
    let path = root.etc_dir().join("global.toml");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(format!("failed to read {}: {e}", path.display())),
    };
    let table: toml::Table =
        toml::from_str(&text).map_err(|e| format!("failed to parse {}: {e}", path.display()))?;
    Ok(table
        .get("ipc")
        .and_then(|ipc| ipc.get("shm_dir"))
        .is_some())
}

/// `crustcomp reload [--json] [plugins...]`
///
/// Every target is tried; failures are reported together after the successes are printed.
pub fn run_reload(root: &CrustRoot, json: bool, plugins: Vec<String>) -> Result<(), String> {
    let all_live = plugins.is_empty();
    let targets = if all_live {
        discover_live_plugins(root)
    } else {
        plugins
    };
    let mut responses = Vec::new();
    let mut failed: Vec<(String, String)> = Vec::new();
    for name in targets {
        match send_plugin_control(root, &name, &ControlRequest::Reload) {
            Ok(resp) => responses.push(resp),
            Err(err) => failed.push((name, err)),
        }
    }

    if json {
        let failures: Vec<_> = failed
            .iter()
            .map(|(plugin, error)| serde_json::json!({ "plugin": plugin, "error": error }))
            .collect();
        let rendered = serde_json::to_string_pretty(&serde_json::json!({
            "reloaded": responses,
            "failed": failures,
        }))
        .map_err(|e| format!("failed to serialize reload JSON: {e}"))?;
        println!("{rendered}");
    } else if all_live && responses.is_empty() && failed.is_empty() {
        println!("No running plugins to reload.");
    } else {
        for resp in &responses {
            println!(
                "Reloaded plugin '{}' (pid={}, stations={})",
                resp.plugin, resp.pid, resp.inventory.stations
            );
        }
    }
    if failed.is_empty() {
        return Ok(());
    }
    let detail: Vec<String> = failed
        .iter()
        .map(|(plugin, error)| format!("'{plugin}' ({error})"))
        .collect();
    Err(format!("reload failed for: {}", detail.join(", ")))
}

/// Notify all currently live Plugin sockets (`var/run/<plugin>.sock`) to reload compiled
/// inventory caches (`inventory.rkyv` and optional `inventory-responses.rkyv`).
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

pub(crate) fn discover_live_plugins(root: &CrustRoot) -> Vec<String> {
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
    // Another user cannot look into var/run (0700): that is not the same as "stopped".
    let bound = sock_path
        .try_exists()
        .map_err(|e| format!("cannot check {}: {e}", sock_path.display()))?;
    let status = if bound {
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
            let contract = if p.contract_unmet {
                " contract=unmet (never answered Health)"
            } else {
                ""
            };
            println!(
                "{:<16} state={:<8} pid={:<8} uptime={}s restarts={} healthy={} inv_mapped={} stations={}{contract}",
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
    for line in read_tail_lines(&path, lines)? {
        println!("{line}");
    }
    Ok(())
}

fn read_tail_lines(path: &Path, lines: usize) -> Result<Vec<String>, String> {
    let mut file =
        File::open(path).map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    if lines == 0 {
        return Ok(Vec::new());
    }
    let file_len = file
        .metadata()
        .map_err(|e| format!("failed to stat {}: {e}", path.display()))?
        .len();
    if file_len == 0 {
        return Ok(Vec::new());
    }

    // Skip a single trailing '\n' at EOF so "a\nb\n" has 2 lines, matching str::lines().
    let mut pos = file_len;
    let mut last_byte = [0u8; 1];
    file.seek(SeekFrom::Start(file_len - 1))
        .map_err(|e| format!("failed to seek {}: {e}", path.display()))?;
    file.read_exact(&mut last_byte)
        .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    if last_byte[0] == b'\n' {
        pos -= 1;
    }

    let mut newlines_found = 0usize;
    let mut start_offset = 0u64;
    let mut buf = vec![0u8; LOG_TAIL_CHUNK_BYTES];

    while pos > 0 {
        let chunk_len =
            usize::try_from(pos.min(LOG_TAIL_CHUNK_BYTES as u64)).unwrap_or(LOG_TAIL_CHUNK_BYTES);
        let chunk_start = pos - chunk_len as u64;
        file.seek(SeekFrom::Start(chunk_start))
            .map_err(|e| format!("failed to seek {}: {e}", path.display()))?;
        file.read_exact(&mut buf[..chunk_len])
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;

        let mut found_boundary = false;
        for idx in (0..chunk_len).rev() {
            if buf[idx] == b'\n' {
                newlines_found += 1;
                if newlines_found == lines {
                    start_offset = chunk_start + idx as u64 + 1;
                    found_boundary = true;
                    break;
                }
            }
        }
        if found_boundary {
            break;
        }
        pos = chunk_start;
    }

    file.seek(SeekFrom::Start(start_offset))
        .map_err(|e| format!("failed to seek {}: {e}", path.display()))?;
    let mut reader = BufReader::new(file);
    let mut result = Vec::with_capacity(lines.min(1024));
    let mut line_buf = Vec::new();
    loop {
        line_buf.clear();
        let n = reader
            .read_until(b'\n', &mut line_buf)
            .map_err(|e| format!("failed to read {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        if line_buf.last() == Some(&b'\n') {
            line_buf.pop();
            if line_buf.last() == Some(&b'\r') {
                line_buf.pop();
            }
        }
        result.push(String::from_utf8_lossy(&line_buf).into_owned());
    }
    Ok(result)
}

fn ensure_var_run_dir(root: &CrustRoot) -> Result<(), String> {
    let run_dir = root.var_run_dir();
    fs::create_dir_all(&run_dir).map_err(|e| format!("failed to create var/run: {e}"))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("failed to set permissions on {}: {e}", run_dir.display()))?;
    }
    Ok(())
}

/// Internal `crustcomp __daemon` entrypoint.
pub fn run_daemon(root: &CrustRoot, plugins: Vec<String>) -> Result<(), String> {
    install_daemon_signal_handlers()?;
    fs::create_dir_all(root.var_log_dir()).map_err(|e| format!("failed to create var/log: {e}"))?;

    let mut supervisor = Supervisor::new(root.clone())?;
    supervisor.bind_socket()?;

    let target_plugins = resolve_target_plugins(root, plugins)?;
    let installed = load_installed_registry(root).map_err(|e| e.to_string())?;
    let ordered = topo_sort_plugins(&installed, &target_plugins)?;

    supervisor.start_ordered(&ordered)?;
    supervisor.serve_loop()
}

fn resolve_target_plugins(root: &CrustRoot, explicit: Vec<String>) -> Result<Vec<String>, String> {
    if explicit.is_empty() {
        return Ok(load_enabled(root)?.plugins);
    }
    for name in &explicit {
        validate_plugin_name(name).map_err(|e| e.to_string())?;
    }
    Ok(explicit)
}

fn topo_sort_plugins(
    installed: &InstalledRegistry,
    target_names: &[String],
) -> Result<Vec<InstalledPluginRecord>, String> {
    topo_sort_plugins_with_running(installed, target_names, &BTreeSet::new())
}

fn topo_sort_plugins_with_running(
    installed: &InstalledRegistry,
    target_names: &[String],
    running_names: &BTreeSet<&str>,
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
            if target_set.contains(dep.as_str()) {
                *in_degree.entry(name).or_insert(0) += 1;
                dependents.entry(dep.as_str()).or_default().push(name);
            } else if !running_names.contains(dep.as_str()) {
                return Err(format!(
                    "cannot start '{name}': required dependency '{dep}' is not enabled"
                ));
            }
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

enum DaemonRpcError {
    Unreachable(String),
    Other(String),
}

impl DaemonRpcError {
    fn into_string(self) -> String {
        match self {
            Self::Unreachable(msg) | Self::Other(msg) => msg,
        }
    }
}

fn send_daemon_request(sock_path: &Path, req: &DaemonRequest) -> Result<DaemonResponse, String> {
    send_daemon_request_with_timeout(sock_path, req, Duration::from_secs(5))
}

fn send_daemon_request_with_timeout(
    sock_path: &Path,
    req: &DaemonRequest,
    timeout: Duration,
) -> Result<DaemonResponse, String> {
    try_send_daemon_request_with_timeout(sock_path, req, timeout)
        .map_err(DaemonRpcError::into_string)
}

fn try_send_daemon_request_with_timeout(
    sock_path: &Path,
    req: &DaemonRequest,
    timeout: Duration,
) -> Result<DaemonResponse, DaemonRpcError> {
    let (mut conn, _peer) = match connect_uds(sock_path, &Handshake::new("crustcomp-cli")) {
        Ok(pair) => pair,
        Err(IpcError::Io(ref io_err))
            if matches!(
                io_err.kind(),
                ErrorKind::NotFound | ErrorKind::ConnectionRefused
            ) =>
        {
            return Err(DaemonRpcError::Unreachable(format!(
                "failed to connect to crustcompd at {}: {io_err}",
                sock_path.display()
            )));
        }
        Err(err) => {
            return Err(DaemonRpcError::Other(format!(
                "failed to connect to crustcompd at {}: {err}",
                sock_path.display()
            )));
        }
    };
    let _ = conn.get_ref().set_read_timeout(Some(timeout));
    let _ = conn.get_ref().set_write_timeout(Some(timeout));
    conn.send_json(TOPIC_CONTROL_REQ, req)
        .map_err(|e| DaemonRpcError::Other(format!("failed to send request to crustcompd: {e}")))?;
    let (_topic, _flags, resp): (u16, u8, DaemonResponse) = conn.recv_json().map_err(|e| {
        DaemonRpcError::Other(format!("failed to read response from crustcompd: {e}"))
    })?;
    Ok(resp)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PluginState {
    Running,
    Backoff,
    /// SIGTERM sent by an explicit stop; the tick loop reaps it or SIGKILLs after `term_deadline`.
    Stopping,
    Stopped,
    Crashed,
}

impl PluginState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Backoff => "backoff",
            Self::Stopping => "stopping",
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
    /// Start of the current run of failed control-socket probes.
    unresponsive_since: Option<Instant>,
    /// The control socket answered at least once since spawn.
    control_seen: bool,
    /// A well-formed `Health` response arrived since spawn.
    health_answered: bool,
    /// The grace period passed without one; already logged for this start.
    contract_unmet: bool,
    /// SIGKILL deadline after an unresponsive plugin was sent SIGTERM.
    term_deadline: Option<Instant>,
    /// SIGKILL already sent for this run; later ticks only reap (never resend or block).
    killed: bool,
    inventory_mapped: bool,
    inventory_stations: usize,
    fencing_generation: u64,
    assigned_stations: Vec<String>,
    scope_rules: Vec<String>,
    visible_stations: Vec<String>,
}

impl ManagedPlugin {
    /// SIGTERM the child and mark it `Stopping` without waiting; `tick_plugins` reaps it and
    /// `terminate_if_unresponsive` SIGKILLs it at the grace deadline. An earlier deadline (e.g. from
    /// an unresponsive-restart SIGTERM already in flight) is kept so the grace is never extended.
    fn begin_stop(&mut self, grace: Duration) {
        self.healthy = false;
        self.next_restart_at = None;
        let Some(child) = self.child.as_ref() else {
            self.state = PluginState::Stopped;
            return;
        };
        if self.state == PluginState::Stopping {
            return;
        }
        let deadline = Instant::now() + grace;
        self.term_deadline = Some(self.term_deadline.map_or(deadline, |d| d.min(deadline)));
        self.state = PluginState::Stopping;
        // SAFETY: the pid belongs to the live, not yet reaped `Child` owned by `self`.
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGTERM);
        }
    }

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
            unresponsive_since: None,
            control_seen: false,
            health_answered: false,
            contract_unmet: false,
            term_deadline: None,
            killed: false,
            inventory_mapped: false,
            inventory_stations: 0,
            fencing_generation: 0,
            assigned_stations: Vec::new(),
            scope_rules: Vec::new(),
            visible_stations: Vec::new(),
        }
    }

    fn schedule_backoff(&mut self, reset_on_long_uptime: bool) -> u64 {
        if reset_on_long_uptime {
            let ran_secs = self.started_at.map(|t| t.elapsed().as_secs()).unwrap_or(0);
            if ran_secs >= BACKOFF_RESET_UPTIME_SECS {
                self.backoff_ms = INITIAL_BACKOFF_MS;
            }
        }
        let delay = self.backoff_ms;
        self.backoff_ms = (self.backoff_ms.saturating_mul(2)).min(MAX_BACKOFF_MS);
        self.restart_count = self.restart_count.saturating_add(1);
        self.state = PluginState::Backoff;
        self.healthy = false;
        self.next_restart_at = Some(Instant::now() + Duration::from_millis(delay));
        delay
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
            contract_unmet: self.contract_unmet
                && !self.health_answered
                && self.state == PluginState::Running,
        }
    }
}

fn append_plugin_log_line(
    root: &CrustRoot,
    plugin: &str,
    level: &str,
    msg: &str,
) -> serde_json::Value {
    let line = serde_json::json!({
        "level": level,
        "plugin": plugin,
        "msg": msg,
    });
    if let Ok(mut f) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(plugin_log_path(root, plugin))
    {
        let _ = writeln!(f, "{line}");
    }
    line
}

struct Supervisor {
    root: CrustRoot,
    plugins: Vec<ManagedPlugin>,
    listener: Option<UnixListener>,
    _lock_file: File,
    pid_path: PathBuf,
    sock_path: PathBuf,
    last_health_poll: Instant,
    stopping: bool,
}

impl Supervisor {
    fn new(root: CrustRoot) -> Result<Self, String> {
        ensure_var_run_dir(&root)?;
        let lock_path = daemon_lock_path(&root);
        let mut lock_file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .map_err(|e| format!("failed to open lockfile {}: {e}", lock_path.display()))?;
        // SAFETY: `lock_file` is a valid open descriptor held for the lifetime of `Supervisor`.
        let flock_rc = unsafe { libc::flock(lock_file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
        if flock_rc != 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::WouldBlock {
                return Err(format!(
                    "another crustcompd instance is already running (lock held on {})",
                    lock_path.display()
                ));
            }
            return Err(format!("failed to lock {}: {err}", lock_path.display()));
        }

        let pid_str = format!("{}\n", std::process::id());
        let _ = lock_file.set_len(0);
        let _ = lock_file.write_all(pid_str.as_bytes());
        let _ = lock_file.sync_data();

        let pid_path = daemon_pid_path(&root);
        let sock_path = daemon_sock_path(&root);
        write_file_atomic(&pid_path, pid_str.as_bytes())
            .map_err(|e| format!("failed to write {}: {e}", pid_path.display()))?;
        Ok(Self {
            root,
            plugins: Vec::new(),
            listener: None,
            _lock_file: lock_file,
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
        let listener = crustcomp_sdk::ipc::bind_uds_listener(&self.sock_path)
            .map_err(|e| format!("failed to bind {}: {e}", self.sock_path.display()))?;
        self.listener = Some(listener);
        Ok(())
    }

    fn start_ordered(&mut self, ordered: &[InstalledPluginRecord]) -> Result<(), String> {
        let mut still_stopping = Vec::new();
        for rec in ordered {
            if let Some(existing) = self.plugins.iter_mut().find(|p| p.record.name == rec.name) {
                if existing.state == PluginState::Stopping {
                    still_stopping.push(format!("'{}'", rec.name));
                    continue;
                }
                existing.record = rec.clone();
                if existing.state == PluginState::Running {
                    continue;
                }
                existing.backoff_ms = INITIAL_BACKOFF_MS;
                existing.next_restart_at = None;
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
        if still_stopping.is_empty() {
            return Ok(());
        }
        Err(format!(
            "plugin(s) still stopping, not started: {}",
            still_stopping.join(", ")
        ))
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

    // Must run on the supervisor's main thread: PDEATHSIG fires when the *spawning thread* exits.
    // Callers are `start_ordered` and `tick_plugins`; the probe threads never spawn.
    fn spawn_plugin(&mut self, idx: usize) -> Result<(), String> {
        let managed = &mut self.plugins[idx];
        let name = &managed.record.name;
        validate_plugin_name(name).map_err(|e| e.to_string())?;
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

        // The previous instance is reaped, so any socket left at this path is stale; removing it
        // means a socket file seen later was bound by this instance.
        let sock = self.root.var_run_dir().join(format!("{name}.sock"));
        if let Err(err) = fs::remove_file(&sock)
            && err.kind() != ErrorKind::NotFound
        {
            return Err(format!("failed to remove stale {}: {err}", sock.display()));
        }

        // Trade-off (#38): plugins now stop with the supervisor (SIGTERM via PDEATHSIG), so a
        // SIGKILLed/OOM-killed crustcompd takes its plugins down instead of leaving a second
        // writer ingesting unsupervised. Deployments without systemd (`Restart=on-failure`) get
        // no automatic restart of either; a human or external watchdog must run `crustcomp start`.
        let supervisor_pid = std::process::id() as libc::pid_t;
        let mut cmd = Command::new(&bin_path);
        cmd.env("CRUSTCOMP_ROOT", self.root.path())
            .env("CRUSTCOMP_PLUGIN_NAME", name)
            .stdin(Stdio::null())
            .stdout(Stdio::from(stdout_file))
            .stderr(Stdio::from(stderr_file));
        // SAFETY: only async-signal-safe calls (prctl, getppid) run between fork and exec.
        unsafe {
            cmd.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM as libc::c_ulong) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // The supervisor may have died before prctl took effect; don't outlive it.
                if libc::getppid() != supervisor_pid {
                    return Err(std::io::Error::from(ErrorKind::Interrupted));
                }
                Ok(())
            });
        }
        let child = cmd
            .spawn()
            .map_err(|e| format!("failed to spawn plugin '{name}': {e}"))?;

        managed.child = Some(child);
        managed.state = PluginState::Running;
        managed.started_at = Some(Instant::now());
        managed.next_restart_at = None;
        managed.healthy = false;
        managed.unresponsive_since = None;
        managed.control_seen = false;
        managed.health_answered = false;
        managed.contract_unmet = false;
        managed.term_deadline = None;
        managed.killed = false;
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
                managed.term_deadline = None;
                if matches!(managed.state, PluginState::Stopped | PluginState::Stopping) {
                    managed.state = PluginState::Stopped;
                    return true;
                }
                let delay = managed.schedule_backoff(true);
                let name = managed.record.name.clone();
                append_plugin_log_line(
                    &self.root,
                    &name,
                    "WARN",
                    &format!("exited with status {status}; restarting in {delay}ms"),
                );
                true
            }
            Ok(None) => false,
            Err(_) => false,
        }
    }

    fn poll_plugin_health(&mut self, idx: usize) -> bool {
        self.probe_plugins(&[idx], &ControlRequest::Health, false);
        self.plugins[idx].healthy
    }

    /// Probe the control sockets of the given Running plugins concurrently, so a round costs at
    /// most one [`HEALTH_PROBE_TIMEOUT`] however many plugins are stuck.
    fn probe_plugins(
        &mut self,
        indices: &[usize],
        req: &ControlRequest,
        include_station_lists: bool,
    ) {
        let run_dir = self.root.var_run_dir();
        let targets: Vec<(usize, PathBuf)> = indices
            .iter()
            .copied()
            .filter(|&i| {
                self.plugins[i].state == PluginState::Running
                    && self.plugins[i].term_deadline.is_none()
            })
            .map(|i| {
                (
                    i,
                    run_dir.join(format!("{}.sock", self.plugins[i].record.name)),
                )
            })
            .collect();

        type Outcome = Option<Result<ControlResponse, PluginSdkError>>;
        let outcomes: Vec<(usize, Outcome)> = thread::scope(|scope| {
            let pending: Vec<_> = targets
                .iter()
                .map(|(idx, sock)| {
                    let probe = move || -> Outcome {
                        if !sock.exists() {
                            return None;
                        }
                        Some(send_control_request_with_timeout(
                            sock,
                            "crustcompd",
                            req,
                            HEALTH_PROBE_TIMEOUT,
                        ))
                    };
                    // If no thread can be created, probe inline rather than skip the plugin.
                    let pending = match thread::Builder::new().spawn_scoped(scope, probe) {
                        Ok(handle) => Ok(handle),
                        Err(_) => Err(probe()),
                    };
                    (*idx, pending)
                })
                .collect();
            pending
                .into_iter()
                .map(|(idx, handle)| {
                    let outcome = match handle {
                        Ok(handle) => handle.join().unwrap_or(None),
                        Err(inline) => inline,
                    };
                    (idx, outcome)
                })
                .collect()
        });

        let now = Instant::now();
        for (idx, outcome) in outcomes {
            let managed = &mut self.plugins[idx];
            match outcome {
                Some(Ok(resp)) => {
                    managed.healthy = resp.ok;
                    managed.control_seen = true;
                    if matches!(req, ControlRequest::Health) {
                        managed.health_answered = true;
                    }
                    managed.unresponsive_since = None;
                    managed.inventory_mapped = resp.inventory.mapped;
                    managed.inventory_stations = resp.inventory.stations;
                    managed.fencing_generation = resp.fencing_generation;
                    if include_station_lists {
                        managed.assigned_stations = resp.assigned_stations;
                        managed.scope_rules = resp.scope_rules;
                        managed.visible_stations = resp.visible_stations;
                    }
                }
                // Transport failure on a bound socket: connect refused, timeout, reset, EOF.
                Some(Err(PluginSdkError::Ipc(IpcError::Io(_)) | PluginSdkError::Io(_))) => {
                    managed.healthy = false;
                    managed.unresponsive_since.get_or_insert(now);
                }
                // The plugin answered, just not with a healthy response.
                Some(Err(err)) => {
                    managed.healthy = false;
                    managed.control_seen = true;
                    // How the SDK client returns a well-formed answer with `status: "error"`.
                    if matches!(req, ControlRequest::Health)
                        && matches!(err, PluginSdkError::Ipc(IpcError::MalformedFrame(_)))
                    {
                        managed.health_answered = true;
                    }
                    managed.unresponsive_since = None;
                }
                // No socket: never bound (socketless plugin) or removed after it once answered.
                None => {
                    managed.healthy = false;
                    if managed.control_seen {
                        managed.unresponsive_since.get_or_insert(now);
                    } else {
                        managed.unresponsive_since = None;
                    }
                }
            }
        }
    }

    /// Warn once per start about a Plugin that has not answered `Health`; it keeps running.
    fn report_unmet_contract(&mut self, idx: usize) {
        let managed = &mut self.plugins[idx];
        if managed.state != PluginState::Running
            || managed.health_answered
            || managed.contract_unmet
            || managed
                .started_at
                .is_none_or(|t| t.elapsed() < UNRESPONSIVE_RESTART_AFTER)
        {
            return;
        }
        managed.contract_unmet = true;
        let line = append_plugin_log_line(
            &self.root,
            &managed.record.name,
            "WARN",
            &format!(
                "has not answered Health within {}s of its start, so it does not meet the \
                 Plugin contract",
                UNRESPONSIVE_RESTART_AFTER.as_secs()
            ),
        );
        eprintln!("{line}");
    }

    /// SIGTERM a plugin unresponsive past [`UNRESPONSIVE_RESTART_AFTER`], then SIGKILL it once its
    /// stop grace expires, without blocking the loop; `poll_child_exit` schedules the restart.
    fn terminate_if_unresponsive(&mut self, idx: usize) {
        let managed = &mut self.plugins[idx];
        let stopping = managed.state == PluginState::Stopping;
        if managed.state != PluginState::Running && !stopping {
            return;
        }
        let Some(child) = managed.child.as_mut() else {
            return;
        };
        let pid = child.id() as libc::pid_t;
        match managed.term_deadline {
            // A stopping plugin already got its SIGTERM from `begin_stop`.
            None if stopping => {}
            None => {
                let Some(since) = managed.unresponsive_since else {
                    return;
                };
                if since.elapsed() < UNRESPONSIVE_RESTART_AFTER {
                    return;
                }
                let grace = resolve_stop_grace_timeout(&self.root, &managed.record.name);
                managed.term_deadline = Some(Instant::now() + grace);
                managed.healthy = false;
                let line = append_plugin_log_line(
                    &self.root,
                    &managed.record.name,
                    "WARN",
                    &format!(
                        "control socket unresponsive for {}s; sending SIGTERM to restart",
                        since.elapsed().as_secs()
                    ),
                );
                eprintln!("{line}");
                // SAFETY: `pid` belongs to the live, not yet reaped `Child` owned by `managed`.
                unsafe {
                    libc::kill(pid, libc::SIGTERM);
                }
            }
            Some(deadline) if Instant::now() >= deadline => {
                // Sent once; `poll_child_exit` reaps it on a later pass, however long it takes.
                if managed.killed || matches!(child.try_wait(), Ok(Some(_))) {
                    return;
                }
                let line = append_plugin_log_line(
                    &self.root,
                    &managed.record.name,
                    "WARN",
                    "plugin did not exit within its stop grace timeout; sending SIGKILL",
                );
                eprintln!("{line}");
                // SAFETY: `pid` belongs to the live, not yet reaped `Child` owned by `managed`.
                unsafe {
                    libc::kill(pid, libc::SIGKILL);
                }
                managed.killed = true;
            }
            Some(_) => {}
        }
    }

    fn serve_loop(&mut self) -> Result<(), String> {
        while !self.stopping && !DAEMON_SIGNAL_STOP.load(Ordering::Relaxed) {
            self.accept_pending_clients();
            if self.stopping || DAEMON_SIGNAL_STOP.load(Ordering::Relaxed) {
                break;
            }
            self.tick_plugins();
            thread::sleep(Duration::from_millis(25));
        }

        self.stop_all_reverse();
        Ok(())
    }

    fn accept_pending_clients(&mut self) {
        for _ in 0..MAX_CLIENTS_PER_ACCEPT {
            let accept_res = match self.listener.as_ref() {
                Some(listener) => listener.accept(),
                None => return,
            };
            match accept_res {
                Ok((stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    self.handle_client(stream);
                }
                Err(err) if err.kind() == ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }

    fn handle_client(&mut self, stream: std::os::unix::net::UnixStream) {
        if crustcomp_sdk::ipc::verify_uds_peer_cred(&stream).is_err() {
            return;
        }
        let mut conn = FrameConn::new(DeadlineStream {
            stream,
            deadline: Instant::now() + CLIENT_REQUEST_BUDGET,
        });
        if conn
            .exchange_handshake(&Handshake::new("crustcompd"))
            .is_err()
        {
            return;
        }
        let request = conn.recv_json();
        // The request is read; answering it (e.g. StartPlugins) is not bounded by the read budget.
        let mut conn = FrameConn::new(conn.into_inner().stream);
        let _ = conn
            .get_ref()
            .set_write_timeout(Some(CLIENT_RESPONSE_TIMEOUT));
        let (topic, _flags, req): (u16, u8, DaemonRequest) = match request {
            Ok(parsed) => parsed,
            // Timed out, truncated or reset: nobody is waiting for an error response.
            Err(IpcError::Io(_)) => return,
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
                self.refresh_status();
                DaemonResponse {
                    ok: true,
                    message: None,
                    status: Some(self.snapshot_status()),
                }
            }
            DaemonRequest::StartPlugins { plugins } => {
                for i in 0..self.plugins.len() {
                    self.poll_child_exit(i);
                }
                let running: BTreeSet<String> = self
                    .plugins
                    .iter()
                    .filter(|p| p.state == PluginState::Running)
                    .map(|p| p.record.name.clone())
                    .collect();
                let running_refs: BTreeSet<&str> = running.iter().map(String::as_str).collect();
                match load_installed_registry(&self.root)
                    .map_err(|e| e.to_string())
                    .and_then(|reg| topo_sort_plugins_with_running(&reg, &plugins, &running_refs))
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
                        status: Some(self.snapshot_status()),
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
            if matches!(
                self.plugins[i].state,
                PluginState::Running | PluginState::Stopping
            ) {
                self.poll_child_exit(i);
            }
        }
        if should_poll_health {
            let all: Vec<usize> = (0..self.plugins.len()).collect();
            self.probe_plugins(&all, &ControlRequest::Health, false);
            // Only right after a probe, so a long blocking start cannot report an unprobed Plugin.
            for i in all {
                self.report_unmet_contract(i);
            }
        }

        for i in 0..self.plugins.len() {
            self.terminate_if_unresponsive(i);
            if self.plugins[i].state == PluginState::Backoff
                && let Some(due) = self.plugins[i].next_restart_at
                && Instant::now() >= due
                && let Err(err) = self.spawn_plugin(i)
            {
                let delay = self.plugins[i].schedule_backoff(false);
                let name = self.plugins[i].record.name.clone();
                let msg = format!("{err}; retrying in {delay}ms");
                let line = append_plugin_log_line(&self.root, &name, "ERROR", &msg);
                eprintln!("{line}");
            }
        }
    }

    fn refresh_status(&mut self) {
        for i in 0..self.plugins.len() {
            self.poll_child_exit(i);
        }
        let all: Vec<usize> = (0..self.plugins.len()).collect();
        self.probe_plugins(&all, &ControlRequest::Status, true);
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
                let grace = if self.plugins[idx].child.is_some() {
                    resolve_stop_grace_timeout(&self.root, &self.plugins[idx].record.name)
                } else {
                    Duration::ZERO
                };
                self.plugins[idx].begin_stop(grace);
            }
        }
    }

    fn stop_all_reverse(&mut self) {
        for idx in (0..self.plugins.len()).rev() {
            let grace = if self.plugins[idx].child.is_some() {
                resolve_stop_grace_timeout(&self.root, &self.plugins[idx].record.name)
            } else {
                Duration::ZERO
            };
            stop_managed_plugin(&self.root, &mut self.plugins[idx], grace);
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

fn stop_managed_plugin(root: &CrustRoot, managed: &mut ManagedPlugin, grace_timeout: Duration) {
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

    let deadline = Instant::now() + grace_timeout;
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    if let Ok(Some(_)) = child.try_wait() {
        return;
    }

    let line = append_plugin_log_line(
        root,
        &managed.record.name,
        "WARN",
        &format!(
            "did not exit within {}s grace timeout; sending SIGKILL",
            grace_timeout.as_secs()
        ),
    );
    eprintln!("{line}");

    // SAFETY: Process did not exit within grace period; send SIGKILL and reap.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    let _ = child.wait();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crustcomp_sdk::ipc::accept_uds;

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

    #[test]
    fn topo_sort_allows_already_running_dependencies() {
        let reg = InstalledRegistry {
            plugins: vec![
                fake_record("c", &["b"]),
                fake_record("b", &["a"]),
                fake_record("a", &[]),
            ],
        };
        let running = BTreeSet::from(["a"]);
        let ordered = topo_sort_plugins_with_running(&reg, &["b".to_string()], &running)
            .expect("b allowed when a already running");
        assert_eq!(
            ordered.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            vec!["b"]
        );

        let missing = topo_sort_plugins_with_running(&reg, &["c".to_string()], &running);
        assert!(
            missing.is_err(),
            "c requires b which is neither target nor running"
        );
    }

    #[test]
    fn duplicate_supervisor_rejected_by_flock() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        let first = Supervisor::new(root.clone()).expect("first supervisor acquires flock");
        let second = Supervisor::new(root);
        let err = second
            .err()
            .expect("second supervisor must be rejected by flock");
        assert!(err.contains("already running"), "unexpected error: {err}");
        drop(first);
    }

    #[test]
    fn spawn_failure_in_tick_applies_exponential_backoff_and_advances_deadline() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        fs::create_dir_all(root.var_log_dir()).expect("var/log");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");

        let mut plug = ManagedPlugin::new(fake_record("broken", &[]));
        plug.state = PluginState::Backoff;
        plug.next_restart_at = Some(Instant::now() - Duration::from_millis(1));
        sup.plugins.push(plug);

        let before = Instant::now();
        sup.tick_plugins();
        assert_eq!(sup.plugins[0].state, PluginState::Backoff);
        assert_eq!(sup.plugins[0].restart_count, 1);
        assert_eq!(sup.plugins[0].backoff_ms, INITIAL_BACKOFF_MS * 2);
        let first_due = sup.plugins[0]
            .next_restart_at
            .expect("first next_restart_at");
        assert!(first_due > before);

        // Immediate tick before deadline must not busy-loop or increment restart_count
        sup.tick_plugins();
        assert_eq!(sup.plugins[0].restart_count, 1);
        assert_eq!(sup.plugins[0].backoff_ms, INITIAL_BACKOFF_MS * 2);

        // Force due again and ensure second failure doubles backoff again and logs errors
        sup.plugins[0].next_restart_at = Some(Instant::now() - Duration::from_millis(1));
        sup.tick_plugins();
        assert_eq!(sup.plugins[0].restart_count, 2);
        assert_eq!(sup.plugins[0].backoff_ms, INITIAL_BACKOFF_MS * 4);

        let log_txt = fs::read_to_string(plugin_log_path(&root, "broken")).expect("plugin log");
        assert!(
            log_txt.contains("missing at"),
            "expected logged spawn error, got: {log_txt}"
        );
    }

    #[test]
    fn read_tail_lines_handles_edge_cases_and_multi_chunk_files() {
        let tmp = tempfile::TempDir::new().expect("tempdir");

        let empty = tmp.path().join("empty.log");
        fs::write(&empty, b"").expect("write empty");
        assert_eq!(
            read_tail_lines(&empty, 10).expect("empty"),
            Vec::<String>::new()
        );

        let single_nl = tmp.path().join("single_nl.log");
        fs::write(&single_nl, b"\n").expect("write single nl");
        assert_eq!(read_tail_lines(&single_nl, 5).expect("single nl"), vec![""]);

        let crlf_no_trailing = tmp.path().join("crlf.log");
        fs::write(&crlf_no_trailing, b"one\r\ntwo\r\nthree").expect("write crlf");
        assert_eq!(
            read_tail_lines(&crlf_no_trailing, 2).expect("tail 2"),
            vec!["two", "three"]
        );
        assert_eq!(
            read_tail_lines(&crlf_no_trailing, 0).expect("tail 0"),
            Vec::<String>::new()
        );

        // Multi-chunk (> 256 KiB, > 4x 64 KiB chunk size)
        let big = tmp.path().join("big.log");
        let mut content = String::new();
        for idx in 0..10_000 {
            content.push_str(&format!(
                "line-{idx:05}-padding-abcdefghijklmnopqrstuvwxyz\n"
            ));
        }
        assert!(content.len() > LOG_TAIL_CHUNK_BYTES * 4);
        fs::write(&big, content.as_bytes()).expect("write big");

        let tail = read_tail_lines(&big, 3).expect("tail big");
        assert_eq!(
            tail,
            vec![
                "line-09997-padding-abcdefghijklmnopqrstuvwxyz",
                "line-09998-padding-abcdefghijklmnopqrstuvwxyz",
                "line-09999-padding-abcdefghijklmnopqrstuvwxyz",
            ]
        );
    }

    #[test]
    fn compute_stop_wait_timeout_for_scales_with_heterogeneous_timeouts() {
        assert_eq!(compute_stop_wait_timeout_for(&[]), Duration::from_secs(10));
        assert_eq!(
            compute_stop_wait_timeout_for(&[Duration::from_secs(1)]),
            Duration::from_secs(10)
        );
        assert_eq!(
            compute_stop_wait_timeout_for(&[Duration::from_secs(10)]),
            Duration::from_secs(16)
        );
        assert_eq!(
            compute_stop_wait_timeout_for(&[
                Duration::from_secs(2),
                Duration::from_secs(30),
                Duration::from_secs(10),
            ]),
            Duration::from_secs(50)
        );
    }

    #[test]
    fn resolve_stop_grace_timeout_precedence_and_validation() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");

        // 1. Default when no config overrides exist
        assert_eq!(
            resolve_stop_grace_timeout(&root, "alpha"),
            DEFAULT_STOP_GRACE_TIMEOUT
        );

        // 2. Plugin defaults.toml
        let defaults_path = root.plugin_defaults_path("alpha");
        fs::create_dir_all(defaults_path.parent().expect("defaults parent")).expect("mkdir");
        fs::write(
            &defaults_path,
            "[supervisor]\nstop_grace_timeout_secs = 15\n",
        )
        .expect("write defaults");
        assert_eq!(
            resolve_stop_grace_timeout(&root, "alpha"),
            Duration::from_secs(15)
        );

        // 3. Global [supervisor] overrides defaults.toml
        fs::write(
            root.global_config_path(),
            "[supervisor]\nstop_grace_timeout_secs = 20\n",
        )
        .expect("write global");
        assert_eq!(
            resolve_stop_grace_timeout(&root, "alpha"),
            Duration::from_secs(20)
        );

        // 4. Global [supervisor.plugins.<name>] overrides global [supervisor]
        fs::write(
            root.global_config_path(),
            "[supervisor]\nstop_grace_timeout_secs = 20\n\n[supervisor.plugins.alpha]\nstop_grace_timeout_secs = 25\n",
        )
        .expect("write global per-plugin");
        assert_eq!(
            resolve_stop_grace_timeout(&root, "alpha"),
            Duration::from_secs(25)
        );

        // 5. etc/plugins/<name>.toml overrides all other layers
        fs::write(
            root.plugin_override_path("alpha"),
            "[supervisor]\nstop_grace_timeout_secs = 35\n",
        )
        .expect("write plugin override");
        assert_eq!(
            resolve_stop_grace_timeout(&root, "alpha"),
            Duration::from_secs(35)
        );

        // Invalid values in higher-precedence layer preserve previous valid layer (25s)
        for bad in [
            "not valid toml [[[",
            "[supervisor]\nstop_grace_timeout_secs = 0\n",
            "[supervisor]\nstop_grace_timeout_secs = -5\n",
            "[supervisor]\nstop_grace_timeout_secs = \"fast\"\n",
            "supervisor = \"not-a-table\"\n",
        ] {
            fs::write(root.plugin_override_path("alpha"), bad).expect("write bad override");
            assert_eq!(
                resolve_stop_grace_timeout(&root, "alpha"),
                Duration::from_secs(25),
                "bad override should preserve previous valid layer: {bad}"
            );
        }

        // Oversized value clamps to MAX_STOP_GRACE_TIMEOUT_SECS
        fs::write(
            root.plugin_override_path("alpha"),
            "[supervisor]\nstop_grace_timeout_secs = 99999\n",
        )
        .expect("write oversized override");
        assert_eq!(
            resolve_stop_grace_timeout(&root, "alpha"),
            Duration::from_secs(MAX_STOP_GRACE_TIMEOUT_SECS)
        );

        // Invalid plugin identifier safely falls back to default
        assert_eq!(
            resolve_stop_grace_timeout(&root, "../evil"),
            DEFAULT_STOP_GRACE_TIMEOUT
        );
    }

    #[test]
    fn stop_managed_plugin_honors_grace_timeout_before_sigkill() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");

        let spawn_trapping_child = |sentinel: &Path| {
            Command::new("sh")
                .args([
                    "-c",
                    "trap 'sleep 0.3; printf flushed > \"$1\"; exit 0' TERM; while :; do sleep 1 & wait $!; done",
                    "sh",
                    sentinel.to_str().expect("utf8 sentinel"),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn trapping child")
        };

        // Short grace (50ms) sends SIGKILL before 300ms flush completes and logs WARN
        let short_sentinel = tmp.path().join("short.sentinel");
        let mut short_managed = ManagedPlugin::new(fake_record("short-plug", &[]));
        short_managed.state = PluginState::Running;
        short_managed.child = Some(spawn_trapping_child(&short_sentinel));
        thread::sleep(Duration::from_millis(100));
        stop_managed_plugin(&root, &mut short_managed, Duration::from_millis(50));
        assert!(
            !short_sentinel.exists(),
            "short grace timeout must SIGKILL before child flushes"
        );
        let short_log = fs::read_to_string(plugin_log_path(&root, "short-plug")).expect("read log");
        assert!(
            short_log.contains("sending SIGKILL"),
            "expected SIGKILL warning in log, got: {short_log}"
        );

        // Long grace (5s) allows child to flush cleanly without SIGKILL even under parallel test load
        let long_sentinel = tmp.path().join("long.sentinel");
        let mut long_managed = ManagedPlugin::new(fake_record("long-plug", &[]));
        long_managed.state = PluginState::Running;
        long_managed.child = Some(spawn_trapping_child(&long_sentinel));
        thread::sleep(Duration::from_millis(100));
        stop_managed_plugin(&root, &mut long_managed, Duration::from_secs(5));
        assert_eq!(
            fs::read_to_string(&long_sentinel).expect("read long sentinel"),
            "flushed"
        );
        assert!(
            !plugin_log_path(&root, "long-plug").exists(),
            "clean exit must not log SIGKILL warning"
        );
    }

    #[test]
    fn unresponsive_plugin_is_restarted_without_stalling_the_supervisor_loop() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");

        // Three plugins whose processes are alive but whose control loops are stuck:
        // each socket is bound (connect succeeds via the backlog) but never accepted.
        let mut hung_listeners = Vec::new();
        for name in ["hung-a", "hung-b", "hung-c"] {
            let sock = root.var_run_dir().join(format!("{name}.sock"));
            hung_listeners.push(UnixListener::bind(&sock).expect("bind hung socket"));
            let mut plug = ManagedPlugin::new(fake_record(name, &[]));
            plug.state = PluginState::Running;
            plug.started_at = Some(Instant::now());
            plug.child = Some(
                Command::new("sleep")
                    .arg("600")
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .expect("spawn sleep"),
            );
            sup.plugins.push(plug);
        }

        // One health round over all stuck plugins must stay well under the CLI's 5s timeout
        // (before the fix: one 2s handshake timeout per stuck plugin, i.e. 6s here).
        sup.last_health_poll = Instant::now() - HEALTH_POLL_INTERVAL;
        let round = Instant::now();
        sup.tick_plugins();
        assert!(
            round.elapsed() < Duration::from_secs(2),
            "health round blocked the supervisor for {:?}",
            round.elapsed()
        );
        // A status request over the same plugins must stay just as fast.
        let status_round = Instant::now();
        sup.refresh_status();
        assert!(
            status_round.elapsed() < Duration::from_secs(2),
            "status refresh blocked the supervisor for {:?}",
            status_round.elapsed()
        );
        for p in &sup.plugins {
            assert!(!p.healthy);
            assert!(
                p.unresponsive_since.is_some(),
                "{} not marked",
                p.record.name
            );
            assert_eq!(p.state, PluginState::Running, "restarted too early");
        }

        // Once unresponsive past the threshold, each is terminated and scheduled for restart.
        for p in &mut sup.plugins {
            p.unresponsive_since = Some(Instant::now() - UNRESPONSIVE_RESTART_AFTER);
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while sup.plugins.iter().any(|p| p.state != PluginState::Backoff) {
            assert!(Instant::now() < deadline, "hung plugins were not restarted");
            sup.last_health_poll = Instant::now() - HEALTH_POLL_INTERVAL;
            let tick = Instant::now();
            sup.tick_plugins();
            assert!(
                tick.elapsed() < Duration::from_secs(2),
                "termination blocked the loop"
            );
            thread::sleep(Duration::from_millis(20));
        }
        for p in &sup.plugins {
            assert_eq!(p.restart_count, 1);
            let log = fs::read_to_string(plugin_log_path(&root, &p.record.name)).expect("log");
            assert!(
                log.contains("unresponsive"),
                "missing restart reason: {log}"
            );
        }
    }

    #[test]
    fn plugin_without_control_socket_is_never_restarted_for_health() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");

        let mut plug = ManagedPlugin::new(fake_record("socketless", &[]));
        plug.state = PluginState::Running;
        plug.started_at = Some(Instant::now() - UNRESPONSIVE_RESTART_AFTER);
        plug.child = Some(
            Command::new("sleep")
                .arg("600")
                .spawn()
                .expect("spawn sleep"),
        );
        sup.plugins.push(plug);

        for _ in 0..3 {
            sup.last_health_poll = Instant::now() - HEALTH_POLL_INTERVAL;
            sup.tick_plugins();
        }
        assert_eq!(sup.plugins[0].state, PluginState::Running);
        assert!(sup.plugins[0].unresponsive_since.is_none());
        stop_managed_plugin(&root, &mut sup.plugins[0], Duration::from_secs(1));
    }

    // ---- unresponsive-plugin hardening: real children, real sockets, via tick/refresh ----

    fn push_running(sup: &mut Supervisor, name: &str, script: &str) {
        let mut plug = ManagedPlugin::new(fake_record(name, &[]));
        plug.state = PluginState::Running;
        plug.started_at = Some(Instant::now());
        plug.child = Some(
            Command::new("sh")
                .args(["-c", script])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .expect("spawn sh"),
        );
        sup.plugins.push(plug);
    }

    fn bind_stuck(root: &CrustRoot, name: &str) -> UnixListener {
        UnixListener::bind(root.var_run_dir().join(format!("{name}.sock"))).expect("bind socket")
    }

    fn set_grace_secs(root: &CrustRoot, name: &str, secs: u64) {
        let path = root.plugin_defaults_path(name);
        fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
        fs::write(
            path,
            format!("[supervisor]\nstop_grace_timeout_secs = {secs}\n"),
        )
        .expect("grace");
    }

    fn tick(sup: &mut Supervisor) {
        sup.last_health_poll = Instant::now() - HEALTH_POLL_INTERVAL;
        sup.tick_plugins();
    }

    fn make_overdue(sup: &mut Supervisor, idx: usize) {
        sup.plugins[idx].unresponsive_since = Some(Instant::now() - UNRESPONSIVE_RESTART_AFTER);
    }

    /// Answers every control request on `listener` until dropped.
    struct FakeControl {
        stop: std::sync::Arc<AtomicBool>,
        join: Option<thread::JoinHandle<()>>,
    }

    impl FakeControl {
        fn serve(listener: UnixListener, ok: bool, status: &'static str) -> Self {
            let stop = std::sync::Arc::new(AtomicBool::new(false));
            let flag = std::sync::Arc::clone(&stop);
            listener.set_nonblocking(true).expect("nonblocking");
            let join = thread::spawn(move || {
                while !flag.load(Ordering::Relaxed) {
                    let Ok((stream, _)) = listener.accept() else {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    };
                    let _ = (|| -> Result<(), IpcError> {
                        let (mut conn, _) = accept_uds(stream, &Handshake::new("fake-plugin"))?;
                        let _: (u16, u8, ControlRequest) = conn.recv_json()?;
                        let resp = ControlResponse {
                            ok,
                            plugin: "fake".to_string(),
                            status: status.to_string(),
                            pid: 0,
                            uptime_secs: 0,
                            inventory: Default::default(),
                            assigned_stations: Vec::new(),
                            fencing_generation: 0,
                            scope_rules: Vec::new(),
                            visible_stations: Vec::new(),
                            message: None,
                        };
                        conn.send_json(TOPIC_CONTROL_RESP, &resp)
                    })();
                }
            });
            Self {
                stop,
                join: Some(join),
            }
        }
    }

    impl Drop for FakeControl {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(join) = self.join.take() {
                let _ = join.join();
            }
        }
    }

    fn pid_alive(pid: u32) -> bool {
        // SAFETY: signal 0 only probes for existence.
        unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
    }

    #[test]
    fn sigterm_ignoring_plugin_is_sigkilled_after_grace_without_blocking_ticks() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");
        set_grace_secs(&root, "stubborn", 3);

        let _stuck = bind_stuck(&root, "stubborn");
        let armed = tmp.path().join("armed");
        push_running(
            &mut sup,
            "stubborn",
            &format!(
                "trap '' TERM; : > '{}'; while :; do sleep 1; done",
                armed.display()
            ),
        );
        let pid = sup.plugins[0].child.as_ref().expect("child").id();
        let wait = Instant::now() + Duration::from_secs(5);
        while !armed.exists() {
            assert!(Instant::now() < wait, "script never armed its trap");
            thread::sleep(Duration::from_millis(10));
        }

        make_overdue(&mut sup, 0);
        let term_at = Instant::now();
        let max_tick = Duration::from_secs(2); // grace is 3s: a blocking wait would exceed this
        let mut sigkilled = false;
        while sup.plugins[0].state != PluginState::Backoff {
            assert!(
                term_at.elapsed() < Duration::from_secs(15),
                "stubborn plugin was never restarted"
            );
            let t = Instant::now();
            tick(&mut sup);
            assert!(t.elapsed() < max_tick, "tick blocked for {:?}", t.elapsed());
            if sup.plugins[0].term_deadline.is_some() && !sigkilled {
                // Still inside the grace window: SIGTERM was sent but the plugin ignored it.
                if term_at.elapsed() < Duration::from_millis(2500) {
                    assert_eq!(sup.plugins[0].state, PluginState::Running);
                    assert!(pid_alive(pid), "killed before its stop grace expired");
                }
                sigkilled = true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        assert!(
            term_at.elapsed() >= Duration::from_secs(3),
            "SIGKILL arrived before the stop grace: {:?}",
            term_at.elapsed()
        );
        assert!(!pid_alive(pid));
        assert_eq!(sup.plugins[0].restart_count, 1);
        let log = fs::read_to_string(plugin_log_path(&root, "stubborn")).expect("log");
        assert!(log.contains("sending SIGKILL"), "log: {log}");
    }

    #[test]
    fn plugin_that_recovers_before_the_threshold_is_not_restarted() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");

        let listener = bind_stuck(&root, "flaky");
        push_running(&mut sup, "flaky", "sleep 600");
        let pid = sup.plugins[0].child.as_ref().expect("child").id();
        tick(&mut sup);
        assert!(sup.plugins[0].unresponsive_since.is_some());

        // Nearly overdue, then the control loop comes back.
        sup.plugins[0].unresponsive_since =
            Some(Instant::now() - (UNRESPONSIVE_RESTART_AFTER - Duration::from_secs(10)));
        let _server = FakeControl::serve(listener, true, "healthy");
        tick(&mut sup);

        let p = &sup.plugins[0];
        assert!(p.healthy);
        assert!(
            p.unresponsive_since.is_none(),
            "recovery must clear the mark"
        );
        assert!(p.term_deadline.is_none());
        assert_eq!(p.state, PluginState::Running);
        assert_eq!(p.restart_count, 0);
        assert!(pid_alive(pid));
        stop_managed_plugin(&root, &mut sup.plugins[0], Duration::from_secs(1));
    }

    #[test]
    fn plugin_that_removes_its_socket_after_answering_is_restarted() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");

        let sock = root.var_run_dir().join("vanisher.sock");
        let server = FakeControl::serve(bind_stuck(&root, "vanisher"), true, "healthy");
        push_running(&mut sup, "vanisher", "sleep 600");
        tick(&mut sup);
        assert!(sup.plugins[0].healthy && sup.plugins[0].control_seen);

        drop(server);
        fs::remove_file(&sock).expect("remove socket");
        tick(&mut sup);
        assert!(!sup.plugins[0].healthy);
        assert!(
            sup.plugins[0].unresponsive_since.is_some(),
            "a vanished socket after a first answer must count as unresponsive"
        );
        assert_eq!(sup.plugins[0].state, PluginState::Running, "too early");

        make_overdue(&mut sup, 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        while sup.plugins[0].state != PluginState::Backoff {
            assert!(Instant::now() < deadline, "plugin was not restarted");
            tick(&mut sup);
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(sup.plugins[0].restart_count, 1);
    }

    #[test]
    fn plugin_answering_unhealthy_is_marked_but_never_restarted() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");

        // One reports `ok:false` in a normal response, the other an `error` response.
        let _degraded = FakeControl::serve(bind_stuck(&root, "degraded"), false, "degraded");
        let _errored = FakeControl::serve(bind_stuck(&root, "errored"), false, "error");
        push_running(&mut sup, "degraded", "sleep 600");
        push_running(&mut sup, "errored", "sleep 600");
        for p in &mut sup.plugins {
            p.healthy = true;
        }

        for _ in 0..3 {
            tick(&mut sup);
            make_overdue(&mut sup, 0);
            make_overdue(&mut sup, 1);
        }
        tick(&mut sup);
        for p in &sup.plugins {
            let name = &p.record.name;
            assert!(!p.healthy, "{name} must be marked unhealthy");
            assert!(p.control_seen, "{name} did answer");
            assert!(p.unresponsive_since.is_none(), "{name} is responsive");
            assert!(p.term_deadline.is_none(), "{name} must not be terminated");
            assert_eq!(p.state, PluginState::Running, "{name} must not restart");
            assert_eq!(p.restart_count, 0);
        }
        for p in &mut sup.plugins {
            stop_managed_plugin(&root, p, Duration::from_secs(1));
        }
    }

    #[test]
    fn refresh_status_does_not_probe_a_plugin_being_terminated() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");
        set_grace_secs(&root, "dying", 30);

        let listener = bind_stuck(&root, "dying");
        listener.set_nonblocking(true).expect("nonblocking");
        push_running(&mut sup, "dying", "trap '' TERM; while :; do sleep 1; done");
        sup.plugins[0].term_deadline = Some(Instant::now() + Duration::from_secs(30));
        let since = Instant::now() - Duration::from_secs(31);
        sup.plugins[0].unresponsive_since = Some(since);

        sup.refresh_status();
        tick(&mut sup);

        assert!(
            listener.accept().is_err(),
            "a plugin being terminated was probed"
        );
        assert_eq!(sup.plugins[0].unresponsive_since, Some(since));
        assert_eq!(sup.plugins[0].state, PluginState::Running);
        stop_managed_plugin(&root, &mut sup.plugins[0], Duration::from_millis(100));
    }

    #[test]
    fn repeated_hang_restarts_count_once_and_reset_backoff_after_long_uptime() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");

        let _stuck = bind_stuck(&root, "hangs-again");
        push_running(&mut sup, "hangs-again", "sleep 600");
        // An earlier crash loop escalated the backoff; this run lasted well past the reset uptime.
        sup.plugins[0].backoff_ms = 8_000;
        sup.plugins[0].started_at = Some(Instant::now() - Duration::from_secs(60));
        make_overdue(&mut sup, 0);

        let deadline = Instant::now() + Duration::from_secs(5);
        while sup.plugins[0].state != PluginState::Backoff {
            assert!(Instant::now() < deadline, "plugin was not restarted");
            tick(&mut sup);
            thread::sleep(Duration::from_millis(20));
        }
        let p = &sup.plugins[0];
        assert_eq!(p.restart_count, 1, "exactly one restart per hang");
        assert_eq!(
            p.backoff_ms,
            2 * INITIAL_BACKOFF_MS,
            "a long healthy run must reset the backoff before it doubles"
        );
        let due = p.next_restart_at.expect("scheduled");
        assert!(due <= Instant::now() + Duration::from_millis(INITIAL_BACKOFF_MS));
    }

    #[test]
    fn explicit_stop_of_a_plugin_mid_termination_does_not_double_kill() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");
        set_grace_secs(&root, "stubborn", 1);

        let _stuck = bind_stuck(&root, "stubborn");
        let armed = tmp.path().join("armed");
        push_running(
            &mut sup,
            "stubborn",
            &format!(
                "trap '' TERM; : > '{}'; while :; do sleep 1; done",
                armed.display()
            ),
        );
        let pid = sup.plugins[0].child.as_ref().expect("child").id();
        let wait = Instant::now() + Duration::from_secs(5);
        while !armed.exists() {
            assert!(Instant::now() < wait, "script never armed its trap");
            thread::sleep(Duration::from_millis(10));
        }
        make_overdue(&mut sup, 0);
        tick(&mut sup);
        assert!(sup.plugins[0].term_deadline.is_some(), "SIGTERM not sent");

        sup.stop_selected(&["stubborn".to_string()]);
        assert_eq!(sup.plugins[0].state, PluginState::Stopping);
        wait_until_stopped(&mut sup, 0);
        assert!(sup.plugins[0].child.is_none());
        assert!(!pid_alive(pid));

        for _ in 0..3 {
            tick(&mut sup);
            sup.refresh_status();
        }
        assert_eq!(
            sup.plugins[0].state,
            PluginState::Stopped,
            "must stay stopped"
        );
        assert_eq!(sup.plugins[0].restart_count, 0);
    }

    /// Spawn a plugin that ignores SIGTERM and report its pid once its trap is armed.
    fn push_stubborn(sup: &mut Supervisor, armed: &Path) -> u32 {
        push_running(
            sup,
            "stubborn",
            &format!(
                "trap '' TERM; : > '{}'; while :; do sleep 1; done",
                armed.display()
            ),
        );
        let wait = Instant::now() + Duration::from_secs(5);
        while !armed.exists() {
            assert!(Instant::now() < wait, "script never armed its trap");
            thread::sleep(Duration::from_millis(10));
        }
        sup.plugins
            .last()
            .expect("plugin")
            .child
            .as_ref()
            .expect("child")
            .id()
    }

    fn wait_until_stopped(sup: &mut Supervisor, idx: usize) {
        let wait = Instant::now() + Duration::from_secs(4);
        while sup.plugins[idx].state != PluginState::Stopped {
            assert!(Instant::now() < wait, "plugin never reached Stopped");
            tick(sup);
            thread::sleep(Duration::from_millis(25));
        }
    }

    #[test]
    fn stop_selected_returns_immediately_and_tick_sigkills_after_grace() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");
        set_grace_secs(&root, "stubborn", 1);
        let pid = push_stubborn(&mut sup, &tmp.path().join("armed"));

        let t = Instant::now();
        sup.stop_selected(&["stubborn".to_string()]);
        assert!(
            t.elapsed() < Duration::from_millis(200),
            "{:?}",
            t.elapsed()
        );
        assert_eq!(sup.plugins[0].state, PluginState::Stopping);
        assert!(pid_alive(pid));

        wait_until_stopped(&mut sup, 0);
        assert!(!pid_alive(pid));
        assert!(sup.plugins[0].child.is_none());
        assert_eq!(sup.plugins[0].restart_count, 0);
    }

    #[test]
    fn start_while_stopping_does_not_spawn_a_second_copy() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");
        set_grace_secs(&root, "stubborn", 1);
        let pid = push_stubborn(&mut sup, &tmp.path().join("armed"));
        sup.stop_selected(&["stubborn".to_string()]);

        let err = sup
            .start_ordered(&[fake_record("stubborn", &[])])
            .expect_err("start must be refused while stopping");
        assert!(err.contains("stopping"), "{err}");
        assert_eq!(sup.plugins[0].child.as_ref().map(Child::id), Some(pid));
        wait_until_stopped(&mut sup, 0);
    }

    #[test]
    fn start_reports_a_stopping_plugin_but_still_starts_the_rest() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");
        set_grace_secs(&root, "stubborn", 1);
        push_stubborn(&mut sup, &tmp.path().join("armed"));
        sup.stop_selected(&["stubborn".to_string()]);

        // A real entrypoint that exits at once, so startup does not wait for readiness.
        let bin_dir = root.plugins_dir().join("later");
        fs::create_dir_all(&bin_dir).expect("mkdir");
        let bin = bin_dir.join("later");
        fs::write(&bin, "#!/bin/sh\nexit 0\n").expect("script");
        fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("chmod");

        let err = sup
            .start_ordered(&[fake_record("stubborn", &[]), fake_record("later", &[])])
            .expect_err("the stopping plugin is reported");
        assert!(
            err.contains("'stubborn'") && !err.contains("'later'"),
            "{err}"
        );
        let later = sup.plugins.iter().find(|p| p.record.name == "later");
        assert!(
            later.is_some_and(|p| p.started_at.is_some()),
            "plugins after the stopping one must still be started"
        );
        wait_until_stopped(&mut sup, 0);
    }

    #[test]
    fn sigkill_is_sent_once_and_never_waited_on() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");
        let pid = push_stubborn(&mut sup, &tmp.path().join("armed"));

        // Past its deadline and already SIGKILLed once: a later pass must neither resend SIGKILL
        // nor block; the plugin here survives (as one stuck in D state would), so any resend shows.
        sup.plugins[0].state = PluginState::Stopping;
        sup.plugins[0].term_deadline = Some(Instant::now() - Duration::from_secs(1));
        sup.plugins[0].killed = true;
        tick(&mut sup);
        assert!(pid_alive(pid), "SIGKILL was sent a second time");
        let log = fs::read_to_string(plugin_log_path(&root, "stubborn")).unwrap_or_default();
        assert!(!log.contains("sending SIGKILL"), "log: {log}");

        sup.plugins[0].killed = false;
        tick(&mut sup);
        assert!(sup.plugins[0].killed, "first SIGKILL must mark the plugin");
        wait_until_stopped(&mut sup, 0);
        assert!(!pid_alive(pid));
    }

    #[test]
    fn reload_tries_every_plugin_and_names_only_failures() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let _a = FakeControl::serve(bind_stuck(&root, "a"), false, "error");
        let _b = FakeControl::serve(bind_stuck(&root, "b"), true, "healthy");
        let _c = FakeControl::serve(bind_stuck(&root, "c"), false, "error");

        let names = ["a", "b", "c"].map(String::from).to_vec();
        let err = run_reload(&root, false, names).expect_err("a and c fail");
        assert!(err.contains("'a'") && err.contains("'c'"), "{err}");
        assert!(!err.contains("'b'"), "{err}");
    }

    #[test]
    fn restarted_hung_plugin_gets_a_fresh_run_without_the_stale_socket() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");

        // A real entrypoint that never binds a control socket.
        let bin_dir = root.plugins_dir().join("reborn");
        fs::create_dir_all(&bin_dir).expect("mkdir");
        let bin = bin_dir.join("reborn");
        fs::write(&bin, "#!/bin/sh\nexec sleep 600\n").expect("script");
        fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("chmod");

        let stuck = bind_stuck(&root, "reborn");
        let sock = root.var_run_dir().join("reborn.sock");
        push_running(&mut sup, "reborn", "sleep 600");
        let old_pid = sup.plugins[0].child.as_ref().expect("child").id();
        make_overdue(&mut sup, 0);

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            assert!(Instant::now() < deadline, "plugin was not respawned");
            tick(&mut sup);
            let p = &sup.plugins[0];
            if p.state == PluginState::Running && p.restart_count == 1 {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let p = &sup.plugins[0];
        assert_ne!(p.child.as_ref().expect("child").id(), old_pid);
        assert!(
            !sock.exists(),
            "stale socket of the killed instance remains"
        );
        assert!(p.unresponsive_since.is_none() && p.term_deadline.is_none());
        assert!(!p.control_seen);

        // The new instance (no socket yet) must not inherit the old run's unresponsive mark.
        tick(&mut sup);
        assert_eq!(sup.plugins[0].state, PluginState::Running);
        assert!(sup.plugins[0].unresponsive_since.is_none());
        drop(stuck);
        stop_managed_plugin(&root, &mut sup.plugins[0], Duration::from_secs(1));
    }

    #[test]
    fn compute_start_wait_timeout_scales_with_plugin_count() {
        assert_eq!(compute_start_wait_timeout(0), Duration::from_secs(10));
        assert_eq!(compute_start_wait_timeout(1), Duration::from_secs(11));
        assert_eq!(compute_start_wait_timeout(4), Duration::from_secs(29));
        assert!(
            compute_start_wait_timeout(4) > STARTUP_READY_TIMEOUT * 4,
            "start timeout must exceed STARTUP_READY_TIMEOUT per plugin"
        );
    }

    #[cfg(unix)]
    #[test]
    fn supervisor_bind_socket_sets_var_run_0700_and_socket_0600() {
        use std::os::unix::fs::PermissionsExt;

        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        fs::create_dir_all(root.var_run_dir()).expect("mkdir var/run");
        fs::set_permissions(root.var_run_dir(), fs::Permissions::from_mode(0o755))
            .expect("loosen var/run perms");

        let mut sup = Supervisor::new(root.clone()).expect("supervisor");
        sup.bind_socket().expect("bind_socket");

        let dir_mode = fs::metadata(root.var_run_dir())
            .expect("stat var/run")
            .permissions()
            .mode()
            & 0o777;
        let sock_mode = fs::metadata(daemon_sock_path(&root))
            .expect("stat crustcompd.sock")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(dir_mode, 0o700, "var/run must be 0o700, got {dir_mode:o}");
        assert_eq!(
            sock_mode, 0o600,
            "crustcompd.sock must be 0o600, got {sock_mode:o}"
        );
    }

    #[test]
    fn run_start_does_not_fall_through_on_live_daemon_error_or_timeout() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let sock_path = daemon_sock_path(&root);

        // 1. Live daemon returns ok=false: must return daemon error without falling through to topo_sort_plugins.
        let listener = UnixListener::bind(&sock_path).expect("bind mock daemon");
        let server1 = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept 1");
            let (mut conn, _) = accept_uds(stream, &Handshake::new("mock-daemon")).expect("uds");
            let (_topic, _flags, _req): (u16, u8, DaemonRequest) = conn.recv_json().expect("req");
            conn.send_json(
                TOPIC_CONTROL_RESP,
                &DaemonResponse {
                    ok: false,
                    message: Some("mock daemon rejected start".to_string()),
                    status: None,
                },
            )
            .expect("send resp");
        });
        let err1 = run_start(&root, false, vec!["not-installed".to_string()])
            .expect_err("must propagate daemon error");
        server1.join().expect("server1");
        assert!(
            err1.contains("mock daemon rejected start"),
            "expected daemon error directly, got: {err1}"
        );
        assert!(!err1.contains("not installed"));
        assert!(!daemon_pid_path(&root).exists());

        // 2. Live daemon handshake protocol error / EOF: must NOT fall through.
        let _ = fs::remove_file(&sock_path);
        let listener2 = UnixListener::bind(&sock_path).expect("bind mock daemon 2");
        let server2 = thread::spawn(move || {
            let (mut stream, _) = listener2.accept().expect("accept 2");
            let _ = stream.write_all(b"BAD!");
        });
        let err2 = run_start(&root, false, vec!["not-installed".to_string()])
            .expect_err("must return protocol error");
        server2.join().expect("server2");
        assert!(
            err2.contains("failed to connect to crustcompd"),
            "expected IPC error directly, got: {err2}"
        );
        assert!(!err2.contains("not installed"));
        assert!(!daemon_pid_path(&root).exists());

        // 3. Live daemon frozen during request/response: try_send_daemon_request_with_timeout returns Other(TimedOut/WouldBlock),
        // and run_start does not fall through on frozen handshake timeout either.
        let _ = fs::remove_file(&sock_path);
        let listener3 = UnixListener::bind(&sock_path).expect("bind mock daemon 3");
        let (hold_tx, hold_rx) = std::sync::mpsc::channel();
        let server3 = thread::spawn(move || {
            // Accept and hold without completing handshake (triggers connect_uds timeout in run_start).
            let (frozen_stream, _) = listener3.accept().expect("accept frozen");
            let _ = hold_rx.recv();
            drop(frozen_stream);
        });
        let err3 = run_start(&root, false, vec!["not-installed".to_string()])
            .expect_err("must return timeout error");
        let _ = hold_tx.send(());
        server3.join().expect("server3");
        assert!(
            err3.contains("failed to connect to crustcompd"),
            "expected timeout error directly, got: {err3}"
        );
        assert!(!err3.contains("not installed"));
        assert!(!daemon_pid_path(&root).exists());

        // 4. Read timeout after handshake completes also classifies as DaemonRpcError::Other (never Unreachable).
        let _ = fs::remove_file(&sock_path);
        let listener4 = UnixListener::bind(&sock_path).expect("bind mock daemon 4");
        let (hold_tx4, hold_rx4) = std::sync::mpsc::channel();
        let server4 = thread::spawn(move || {
            let (stream, _) = listener4.accept().expect("accept 4");
            let (mut conn, _) = accept_uds(stream, &Handshake::new("mock-daemon")).expect("uds 4");
            let (_topic, _flags, _req): (u16, u8, DaemonRequest) = conn.recv_json().expect("req 4");
            let _ = hold_rx4.recv();
        });
        let rpc_err = try_send_daemon_request_with_timeout(
            &sock_path,
            &DaemonRequest::StartPlugins {
                plugins: vec!["not-installed".to_string()],
            },
            Duration::from_millis(80),
        )
        .expect_err("must time out waiting for daemon response");
        let _ = hold_tx4.send(());
        server4.join().expect("server4");
        assert!(
            matches!(rpc_err, DaemonRpcError::Other(_)),
            "response timeout must classify as Other, not Unreachable"
        );

        // 5. Stale socket (ConnectionRefused) DOES fall through to topo_sort_plugins (yielding "not installed").
        let _ = fs::remove_file(&sock_path);
        let stale_listener = UnixListener::bind(&sock_path).expect("bind stale");
        drop(stale_listener);
        let err5 = run_start(&root, false, vec!["not-installed".to_string()])
            .expect_err("stale socket should fall through to topo_sort_plugins");
        assert!(
            err5.contains("not installed"),
            "expected stale socket to fall through to topo_sort_plugins, got: {err5}"
        );
    }

    fn bound_supervisor() -> (tempfile::TempDir, Supervisor, PathBuf) {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");
        sup.bind_socket().expect("bind_socket");
        (tmp, sup, daemon_sock_path(&root))
    }

    #[test]
    fn idle_clients_do_not_stall_accept_loop_or_delay_a_real_request() {
        let (_tmp, mut sup, sock_path) = bound_supervisor();
        let idle: Vec<std::os::unix::net::UnixStream> = (0..5)
            .map(|_| std::os::unix::net::UnixStream::connect(&sock_path).expect("idle connect"))
            .collect();

        let client_sock = sock_path.clone();
        let client = thread::spawn(move || {
            let started = Instant::now();
            let resp = try_send_daemon_request_with_timeout(
                &client_sock,
                &DaemonRequest::Status,
                Duration::from_secs(8),
            );
            (resp, started.elapsed())
        });
        // Let the Status client queue up behind the idle connections.
        thread::sleep(Duration::from_millis(100));

        let first_call = Instant::now();
        sup.accept_pending_clients();
        let first_call = first_call.elapsed();
        while !client.is_finished() {
            sup.accept_pending_clients();
            thread::sleep(Duration::from_millis(10));
        }
        let (resp, elapsed) = client.join().expect("client thread");

        let resp = resp
            .map_err(DaemonRpcError::into_string)
            .expect("status response");
        assert!(resp.ok, "status request must succeed");
        // Old behaviour: 5 idle clients x 2 s read timeout = 10 s before Status is served.
        assert!(
            elapsed < Duration::from_millis(4500),
            "status delayed by idle clients: {elapsed:?}"
        );
        assert!(
            first_call < Duration::from_millis(4500),
            "accept_pending_clients stalled on idle clients: {first_call:?}"
        );
        drop(idle);
    }

    #[test]
    fn trickling_client_is_dropped_after_the_budget() {
        let (_tmp, mut sup, sock_path) = bound_supervisor();
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let trickle_stop = stop.clone();
        let trickler = thread::spawn(move || {
            let mut stream =
                std::os::unix::net::UnixStream::connect(&sock_path).expect("trickle connect");
            let mut hello = Vec::new();
            Handshake::new("trickle")
                .write_to(&mut hello)
                .expect("encode handshake");
            // One valid handshake byte every 200 ms, repeated: every 2 s per-read timeout is reset.
            let started = Instant::now();
            for byte in hello.iter().cycle() {
                if trickle_stop.load(Ordering::Relaxed)
                    || started.elapsed() > Duration::from_secs(8)
                    || stream.write_all(&[*byte]).is_err()
                {
                    break;
                }
                thread::sleep(Duration::from_millis(200));
            }
        });
        thread::sleep(Duration::from_millis(100));

        let started = Instant::now();
        sup.accept_pending_clients();
        let elapsed = started.elapsed();
        stop.store(true, Ordering::Relaxed);
        trickler.join().expect("trickler");

        assert!(
            elapsed < Duration::from_millis(2500),
            "trickling client held the accept loop for {elapsed:?}"
        );
    }

    /// True once the supervisor has accepted and dropped this idle client's connection.
    fn dropped_by_supervisor(stream: &mut std::os::unix::net::UnixStream) -> bool {
        stream.set_nonblocking(true).expect("nonblocking");
        let mut buf = [0u8; 64];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => return true,
                Ok(_) => continue,
                Err(err) if err.kind() == ErrorKind::WouldBlock => return false,
                Err(_) => return true,
            }
        }
    }

    #[test]
    fn accept_call_serves_a_bounded_number_of_clients_then_returns_to_the_tick() {
        let (_tmp, mut sup, sock_path) = bound_supervisor();
        let mut idle: Vec<std::os::unix::net::UnixStream> = (0..50)
            .map(|_| std::os::unix::net::UnixStream::connect(&sock_path).expect("idle connect"))
            .collect();

        sup.accept_pending_clients();
        let served = idle
            .iter_mut()
            .filter_map(|s| dropped_by_supervisor(s).then_some(()))
            .count();
        assert!(
            (1..=8).contains(&served),
            "one accept call must serve at most 8 clients before returning to the tick, served {served}"
        );

        for _ in 0..20 {
            sup.accept_pending_clients();
        }
        let drained = idle
            .iter_mut()
            .filter_map(|s| dropped_by_supervisor(s).then_some(()))
            .count();
        assert_eq!(drained, 50, "all pending clients drain over later calls");
    }

    #[test]
    fn cli_round_trips_still_work_through_the_accept_loop() {
        let (_tmp, mut sup, sock_path) = bound_supervisor();
        let call = |req: DaemonRequest| {
            let path = sock_path.clone();
            thread::spawn(move || {
                try_send_daemon_request_with_timeout(&path, &req, Duration::from_secs(8))
                    .map_err(DaemonRpcError::into_string)
            })
        };
        let serve = |sup: &mut Supervisor, client: thread::JoinHandle<_>| {
            while !client.is_finished() {
                sup.accept_pending_clients();
                thread::sleep(Duration::from_millis(10));
            }
            client.join().expect("client thread")
        };

        let ping = serve(&mut sup, call(DaemonRequest::Ping)).expect("ping");
        assert!(ping.ok && ping.message.as_deref() == Some("pong"));

        let status = serve(&mut sup, call(DaemonRequest::Status)).expect("status");
        assert!(status.ok && status.status.is_some());

        assert!(!sup.stopping);
        let stop = serve(
            &mut sup,
            call(DaemonRequest::StopPlugins {
                plugins: Vec::new(),
            }),
        )
        .expect("stop");
        assert!(
            stop.ok && sup.stopping,
            "empty StopPlugins stops the supervisor"
        );
    }

    // ---- Plugin contract: a Plugin that never answers Health is reported, never restarted ----

    fn end_grace(sup: &mut Supervisor) {
        sup.plugins[0].started_at = Some(Instant::now() - UNRESPONSIVE_RESTART_AFTER);
    }

    fn contract_warnings(root: &CrustRoot, name: &str) -> usize {
        fs::read_to_string(plugin_log_path(root, name))
            .unwrap_or_default()
            .matches("does not meet the Plugin contract")
            .count()
    }

    #[test]
    fn plugin_that_never_answers_health_is_reported_once_per_start() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");
        // A real entrypoint, so the Supervisor can start it again.
        let bin = root.plugins_dir().join("mute").join("mute");
        fs::create_dir_all(bin.parent().expect("parent")).expect("mkdir");
        fs::write(&bin, "#!/bin/sh\nexec sleep 600\n").expect("write bin");
        fs::set_permissions(&bin, std::os::unix::fs::PermissionsExt::from_mode(0o755))
            .expect("chmod");
        sup.plugins
            .push(ManagedPlugin::new(fake_record("mute", &[])));
        sup.spawn_plugin(0).expect("spawn");

        tick(&mut sup);
        assert!(!sup.plugins[0].status().contract_unmet, "still starting");

        end_grace(&mut sup);
        for _ in 0..3 {
            tick(&mut sup);
        }
        let status = sup.plugins[0].status();
        assert!(status.contract_unmet);
        assert_eq!(status.state, "running");
        assert_eq!(status.restart_count, 0);
        assert_eq!(contract_warnings(&root, "mute"), 1);

        for state in [
            PluginState::Stopped,
            PluginState::Stopping,
            PluginState::Backoff,
        ] {
            sup.plugins[0].state = state;
            assert!(!sup.plugins[0].status().contract_unmet, "{state:?}");
        }

        // Restart: the new start begins clean and may warn once again.
        let _ = sup.plugins[0].child.as_mut().expect("child").kill();
        let _ = sup.plugins[0].child.take().expect("child").wait();
        sup.spawn_plugin(0).expect("respawn");
        assert!(!sup.plugins[0].status().contract_unmet);
        end_grace(&mut sup);
        tick(&mut sup);
        assert_eq!(contract_warnings(&root, "mute"), 2);

        // A late answer clears it.
        let _server = FakeControl::serve(bind_stuck(&root, "mute"), true, "healthy");
        tick(&mut sup);
        assert!(!sup.plugins[0].status().contract_unmet);
        stop_managed_plugin(&root, &mut sup.plugins[0], Duration::from_secs(1));
    }

    #[test]
    fn unhealthy_health_answer_meets_the_contract() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");

        for status in ["degraded", "error"] {
            let mut sup = Supervisor::new(root.clone()).expect("supervisor");
            let _server = FakeControl::serve(bind_stuck(&root, status), false, status);
            push_running(&mut sup, status, "sleep 600");
            end_grace(&mut sup);
            tick(&mut sup);

            assert!(!sup.plugins[0].healthy);
            assert!(!sup.plugins[0].status().contract_unmet, "{status}");
            assert_eq!(contract_warnings(&root, status), 0, "{status}");
            stop_managed_plugin(&root, &mut sup.plugins[0], Duration::from_secs(1));
        }
    }

    #[test]
    fn malformed_health_answer_does_not_meet_the_contract() {
        let tmp = tempfile::TempDir::new().expect("tempdir");
        let root = CrustRoot::from_path(tmp.path()).expect("root");
        crustcomp_sdk::config::init_root(&root).expect("init_root");
        let mut sup = Supervisor::new(root.clone()).expect("supervisor");

        let listener = bind_stuck(&root, "garbled");
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept");
            let (mut conn, _) =
                accept_uds(stream, &Handshake::new("fake-plugin")).expect("handshake");
            let _: (u16, u8, ControlRequest) = conn.recv_json().expect("request");
            conn.send_json(TOPIC_CONTROL_RESP, &"nonsense")
                .expect("reply");
        });
        push_running(&mut sup, "garbled", "sleep 600");
        end_grace(&mut sup);
        tick(&mut sup);
        server.join().expect("server");

        assert!(sup.plugins[0].control_seen, "it did write an answer");
        assert!(sup.plugins[0].status().contract_unmet);
        stop_managed_plugin(&root, &mut sup.plugins[0], Duration::from_secs(1));
    }
}
