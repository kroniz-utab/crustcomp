# Supervisor & Plugin Lifecycle Hardening Research (#37, #38, #39, #50)

This research note grounds the design for CrustComP Issues [#37](https://github.com/kroniz-utab/crustcomp/issues/37), [#38](https://github.com/kroniz-utab/crustcomp/issues/38), [#39](https://github.com/kroniz-utab/crustcomp/issues/39), and [#50](https://github.com/kroniz-utab/crustcomp/issues/50) (arising from the `bcc4141` audit [#35](https://github.com/kroniz-utab/crustcomp/issues/35)) in:
1. Exact verified behavior in this repository (`bins/crustcomp/src/cmd_supervisor.rs`, `crates/crust-marketplace/src/store.rs`, `crates/crust-marketplace/src/manifest.rs`, `crates/crust-ipc/src/transport.rs`).
2. Behavioral comparison against SeisComP (`/home/utabdev/seis-project/seiscomp` and `/home/utabdev/seiscomp_work/seiscomp-6.9.2` used strictly as a black-box behavioral oracle per ADR [0005](../adr/0005-apache2-clean-room-linux-x86_64.md); no AGPL code is reproduced).
3. Primary Linux kernel/man-page semantics (`prctl(2)`, `PR_SET_PDEATHSIG(2const)`, `signal-safety(7)`), Rust `std::os::unix::process::CommandExt::pre_exec` safety contracts (`rustc 1.100.0`), and non-blocking stop state machines in `systemd`, `s6`, and `runit`.

---

## 1. Issue #37 (Q1): `plugin remove` Leaves Stale Entries in `enabled.toml` and Orphans Dependents

### 1.1 Confirmed Current Behavior in CrustComP

- **`remove_plugin` ignores `etc/enabled.toml` and dependency edges:** In `crates/crust-marketplace/src/store.rs:317-336`, `remove_plugin(root, name)` validates `"plugin"`, loads `$CRUSTCOMP_ROOT/plugins/installed.toml` (`load_installed_registry`), filters `reg.plugins.retain(|p| p.name != name)`, deletes `$CRUSTCOMP_ROOT/plugins/<name>/` via `fs::remove_dir_all`, and saves `installed.toml`. It never reads or updates `etc/enabled.toml` and never checks whether any remaining `InstalledPluginRecord::dependencies` (`crates/crust-marketplace/src/manifest.rs:290-291`) lists `name`.
- **Single-writer `EnabledPlugins` helpers are private to the supervisor:** `EnabledPlugins`, `enabled_path`, `load_enabled`, and `save_enabled` (`write_file_atomic`) live as private items in `bins/crustcomp/src/cmd_supervisor.rs:118-122, 184-186, 208-222`. (`crates/crust-plugin-sdk/src/event.rs:650, 777-785` also has a separate read-only scanner `parse_enabled_plugins_toml` for event-store provider discovery.)
- **Global startup failure on missing enabled or depended-on plugins:** `run_start` (`bins/crustcomp/src/cmd_supervisor.rs:261-303`) and `run_daemon` (`cmd_supervisor.rs:994-996`) resolve target plugins via `resolve_target_plugins` (`cmd_supervisor.rs:1002-1010`), which loads `etc/enabled.toml` when no explicit names are passed, and pass them to `topo_sort_plugins` -> `topo_sort_plugins_with_running` (`cmd_supervisor.rs:1012-1054`). Because `topo_sort_plugins_with_running` fails with `"plugin '{name}' is not installed"` (`cmd_supervisor.rs:1035-1037`) or `"cannot start '{name}': required dependency '{dep}' is not installed"` (`cmd_supervisor.rs:1040-1044`) before launching *any* plugin, a single stale entry in `enabled.toml` or a removed dependency prevents `crustcomp start` from starting anything.
- **Note on `run_disable` contrast:** `run_disable` (`cmd_supervisor.rs:247-258`) removes names from `etc/enabled.toml` without checking whether other *enabled* plugins depend on them (which causes `topo_sort_plugins_with_running` to fail later at line `1049-1051` with `"required dependency '{dep}' is not enabled"`). That is separate from #37's scope, which targets `plugin remove`.

### 1.2 SeisComP Behavioral Oracle

SeisComP (`src/system/apps/seiscomp/seiscomp-control.py`, `src/system/libs/python/seiscomp/kernel.py`) handles enablement and module sets differently:
- **Marker files instead of a central manifest:** `Environment.enableModule`, `disableModule`, and `isModuleEnabled` (`kernel.py:132-162`) manage per-module zero-byte marker files at `$SEISCOMP_ROOT/etc/init/<name>.auto`.
- **Enable/disable guards:** `on_enable` (`seiscomp-control.py:411-431`) verifies the module exists in the discovered `etc/init/*.py` list (`get_module(name)`) and rejects `CoreModule` instances (`"is a kernel module and is enabled automatically"`). `on_disable` (`seiscomp-control.py:442-455`) rejects `CoreModule` (`"cannot be disabled"`) and unlinks `<name>.auto`.
- **No package-remove or dependency graph:** SeisComP has no `plugin remove` command (only `alias remove` at `seiscomp-control.py:1147-1299`, which deletes the alias entry and symlinks in `bin/`/`etc/init/`/`etc/defaults/`). Dependencies are approximated by numeric `Module.order` (`kernel.py:300`, `seiscomp-control.py:166-167`), and `on_start` (`seiscomp-control.py:470-477`) iterates over discovered `etc/init/*.py` scripts, starting those with `.auto` present—so a stray `.auto` file for a deleted module does not abort startup of unrelated modules, unlike CrustComP's explicit `enabled.toml` + `topo_sort_plugins` validation.

### 1.3 Recommended Design, Edge Cases, and Brief Risk Review

#### Shared `EnabledPlugins` Location
- `crust-marketplace` already depends on `crust-config` (`crates/crust-marketplace/Cargo.toml:8`), and `bins/crustcomp` depends on both `crust-config` and `crust-marketplace` (`bins/crustcomp/Cargo.toml:9-12`). `crust-plugin-sdk` also depends on `crust-config` (`crates/crust-plugin-sdk/Cargo.toml:8`).
- **Recommendation:** Place `EnabledPlugins`, `enabled_plugins_path(root: &CrustRoot)`, `load_enabled_plugins(root: &CrustRoot)`, and `save_enabled_plugins(root: &CrustRoot, enabled: &EnabledPlugins)` in `crust-config` (alongside `CrustRoot::etc_dir` and `write_file_atomic`, `crates/crust-config/src/root.rs:169, 346`), and re-export or call them from both `crust-marketplace::remove_plugin` and `bins/crustcomp/src/cmd_supervisor.rs`. (Alternatively, exposing them from `crust-marketplace` works without new crate edges because `cmd_supervisor.rs:18-20` already imports `crust_marketplace`, though `crust-config` is the natural home for `etc/` config schemas.)

#### Concrete Algorithm for `remove_plugin(root, name)`
1. **Validate identifier:** `validate_identifier("plugin", name)?` (path-safety check; see #38 below regarding reserved names so `remove_plugin` can still remove legacy entries).
2. **Load `installed.toml` and check presence:** Load `reg = load_installed_registry(root)?`. Let `plugin_dir = root.plugins_dir().join(name)`. If `!reg.plugins.iter().any(|p| p.name == name) && !plugin_dir.exists()`, return `MarketplaceError::PluginNotInstalled(name.to_string())`.
3. **Refuse if any *other* installed plugin depends on `name`:**
   - Collect sorted `dependents: Vec<String>` from `reg.plugins.iter().filter(|p| p.name != name && p.dependencies.iter().any(|d| d == name)).map(|p| p.name.clone())`.
   - If `!dependents.is_empty()`, return a new `MarketplaceError::PluginHasDependents { plugin: name.to_string(), dependents }` (message naming `name` and all dependents) **before touching any file on disk**.
4. **Load `etc/enabled.toml` before mutating disk:**
   - Read `enabled_path = enabled_plugins_path(root)` via the shared loader (returning default empty if missing, or propagating parse/IO errors before deleting `plugins/<name>/`).
   - Compute `was_enabled = enabled.plugins.iter().any(|p| p == name)`.
5. **Mutate registries and directory without half-removed state:**
   - If `plugin_dir.exists()`, rename `plugin_dir` to a temporary `.removing-<name>-*` directory inside `root.plugins_dir()` (matching the backup pattern in `crates/crust-marketplace/src/store.rs:738-760`) rather than deleting immediately.
   - Update `installed.toml` (`reg.plugins.retain(|p| p.name != name); save_installed_registry(root, &reg)?`).
   - **Only if `was_enabled`:** remove `name` from `enabled.plugins` and call `save_enabled_plugins(root, &enabled)?`. If `was_enabled == false`, **do not write or create `etc/enabled.toml`** (satisfies AC3: *"leaves `enabled.toml` untouched"*).
   - On error during either save, rename the temporary backup directory back to `plugin_dir` and roll back `installed.toml` if already written; on success, delete the temporary backup directory.

#### Edge Cases & Brief Review
- **Brief check (#37):** The brief is sound. Watch out for two subtle cases:
  1. **Unenabled plugin with no `etc/enabled.toml`:** `remove_plugin` must not create `etc/enabled.toml` when the plugin was never enabled. Checking `was_enabled` before calling `save_enabled_plugins` avoids creating or bumping `mtime` on `enabled.toml`.
  2. **Orphan directory without an `installed.toml` entry:** `store.rs:324` supports removing `plugins/<name>/` even when `installed.toml` lacks a record for `name`. Checking `p.name != name` in the dependent scan and pruning `enabled.toml` if `was_enabled` handles this case cleanly too.
  3. **Duplicate entries in `enabled.toml`:** `retain(|p| p != name)` removes all occurrences if a hand-edited `enabled.toml` listed `name` twice.

---

## 2. Issue #38 (Q4 + Info): Plugins Outlive `SIGKILL`ed Supervisor & Name `crustcompd` Unreserved

### 2.1 Confirmed Current Behavior in CrustComP

- **Plugin spawn sets no parent-death signal:** In `bins/crustcomp/src/cmd_supervisor.rs:1448-1455`, `Supervisor::spawn_plugin` builds `Command::new(&bin_path)` with `CRUSTCOMP_ROOT`, `CRUSTCOMP_PLUGIN_NAME`, `stdin(Stdio::null())`, and redirected stdout/stderr, then calls `.spawn()` with no `pre_exec` hook.
- **What happens when `crustcompd` receives `SIGKILL`:**
  - `Drop for Supervisor` (`cmd_supervisor.rs:1872-1880`) does not run, so `stop_all_reverse()` is skipped and `var/run/crustcompd.sock` / `var/run/crustcompd.pid` remain on disk.
  - The kernel automatically releases `crustcompd.lock` (`flock`, `cmd_supervisor.rs:1331`), while child plugins continue running reparented to PID 1 / subreaper.
  - On the next `crustcomp start`, `try_send_daemon_request_with_timeout` (`cmd_supervisor.rs:272-293, 1154-1164`) classifies `ConnectionRefused` on `crustcompd.sock` as `DaemonRpcError::Unreachable`, cold-starts a new `crustcompd`, reclaims `crustcompd.sock` (`bind_uds_listener` -> `reclaim_stale_socket_path`, `crates/crust-ipc/src/transport.rs:439-463`), and in `spawn_plugin` (`cmd_supervisor.rs:1441-1446`) unconditionally executes `fs::remove_file(&sock)` on `var/run/<name>.sock`, unlinking the *live* orphaned plugin's socket and spawning a duplicate writer process on the same single-writer SHM ringbuffer.
- **`crustcompd` is not reserved:**
  - Supervisor-owned files under `var/run/` and `var/log/` (`cmd_supervisor.rs:188-206`) are `var/run/crustcompd.pid`, `var/run/crustcompd.lock`, `var/run/crustcompd.sock`, and `var/log/crustcompd.log`.
  - `validate_identifier` (`crates/crust-marketplace/src/manifest.rs:9-25`) only checks empty, `.`, `..`, `/`, `\`, `\0`, `@`, and whitespace. A plugin named `crustcompd` passes install, `enable`, `start`, and reaches `spawn_plugin` (`cmd_supervisor.rs:1441`), where `fs::remove_file(&sock)` deletes `var/run/crustcompd.sock`—the supervisor's own listening control socket—and appends plugin stdout/stderr to `var/log/crustcompd.log`.

### 2.2 SeisComP Behavioral Oracle

- **Intentional detachment, not parent-death:** SeisComP has no persistent supervisor daemon. `Environment.start` (`kernel.py:184-188, 311-323`) launches modules via `os.system("nohup <binary> -D -l var/run/<mod>.pid > var/log/<mod>.log 2>&1 &")`, intentionally detaching them from the short-lived `seiscomp` CLI process.
- **Liveness and duplicate prevention via `fcntl` advisory locks:** Before starting a module, `Module.start` (`kernel.py:328-334`) calls `self.isRunning()`, which invokes `trylock var/run/<mod>.pid` (`kernel.py:193-195, 325-326`). `trylock.c:29-55` opens the `.pid` file `O_WRONLY` (treating `ENOENT` as unlocked / not running) and attempts a non-blocking `fcntl(fd, F_SETLK, &lock)` with `F_WRLCK`. The launched daemon itself acquires the same `F_WRLCK` via `acquire_lock` (`lockutil.c:16-61`). Because the kernel releases `fcntl` locks when all file descriptors referring to the inode close on process death (including `SIGKILL`), stale `.pid` files do not cause false positives, and live orphans block duplicate launches even if a previous CLI invocation crashed.

### 2.3 Primary Linux & Rust Semantics

#### `prctl(PR_SET_PDEATHSIG, sig)` (`prctl(2)`, `PR_SET_PDEATHSIG(2const)`, Linux man-pages 6.17)
1. **Parent-thread-exit pitfall (`PR_SET_PDEATHSIG(2const)` CAVEATS):** The kernel delivers `PDEATHSIG` when the **parent thread** that called `fork()`/`clone()` terminates (e.g., via `pthread_exit(3)`), *not* when the entire parent process exits.
   - *Verification in CrustComP:* `Supervisor::serve_loop` (`cmd_supervisor.rs:1660-1672`) is single-threaded; `spawn_plugin` is only called on the main `run_daemon` thread (`start_ordered` at `1392` and `tick_plugins` at `1820`), while `probe_plugins` (`1526-1559`) joins all scoped threads before returning. This invariant (spawning only on the long-lived daemon main thread) must be preserved if `crustcompd` ever adds worker threads.
2. **Fork-to-`prctl` race (`PR_SET_PDEATHSIG(2const)` DESCRIPTION):** If the parent thread (and all ancestor subreapers) has *already* terminated by the time the child invokes `prctl(PR_SET_PDEATHSIG, sig)`, **no signal is sent** and `prctl` still returns `0`.
   - *Required mitigation:* Capture `let parent_pid: libc::pid_t = unsafe { libc::getpid() };` in the parent *before* `Command::spawn()`, pass it by value into the `pre_exec` closure, and immediately *after* `prctl(PR_SET_PDEATHSIG, SIGTERM)` check `if libc::getppid() != parent_pid` — if the parent already died (reparented to PID 1 or a subreaper), exit/abort immediately before `execve` (returning `Err(std::io::Error::from_raw_os_error(libc::ECHILD))` or calling `libc::_exit(1)`). Note: if a subreaper happens to die and re-reparent during `fork`, checking `getppid() != parent_pid` catches every case where the original supervisor thread died before `prctl` armed.
3. **Cleared on `fork` and setuid/`execve` credential changes (`PR_SET_PDEATHSIG(2const)` DESCRIPTION):**
   - `PR_SET_PDEATHSIG` is cleared in children created by `fork(2)` (so plugin-spawned grandchildren do not inherit it) and is cleared across `execve(2)` of set-user-ID, set-group-ID, or file-capability-bearing binaries, or when effective/filesystem UID/GID changes. CrustComP plugins are unprivileged `0755` binaries (`extract_plugin_archive` strips setuid bits per `#35`).
4. **Signal choice (`SIGTERM` vs `SIGKILL`):** Sending `SIGTERM` lets `crust-plugin-sdk` (`crates/crust-plugin-sdk/src/lib.rs:713`) flush buffers and clean up `var/run/<plugin>.sock` cleanly, whereas `SIGKILL` would leave sockets and potentially half-written state behind. Trade-off: a plugin that blocks or ignores `SIGTERM` can still survive a `SIGKILL`ed supervisor (handled only if per-plugin lock files or socket liveness checks are added later).

#### `std::os::unix::process::CommandExt::pre_exec` Safety Rules (`std/os/unix/process.rs`, Rust `1.100.0`)
- `pre_exec` executes in the child process *after `fork()`* and *before `execve()`* while other threads in the parent may have held allocator, stdio, or `libc` locks.
- The closure **must only call async-signal-safe operations** (`signal-safety(7)`):
  - **Allowed:** raw syscalls / async-signal-safe wrappers (`libc::prctl`, `libc::getppid`, `libc::_exit`), `std::io::Error::last_os_error()` (stack-only OS error code wrapper).
  - **Forbidden:** heap allocation (`String`, `Box`, `format!`, `std::io::Error::new`, `std::io::Error::other`), mutexes, `std::env`, `println!`/`eprintln!`, or panicking with formatted arguments.

### 2.4 Recommended Algorithm, Edge Cases, and Brief Risk Review

#### Part 1: `PR_SET_PDEATHSIG` on Plugin Spawn (`cmd_supervisor.rs:1448`)
1. Wrap under `#[cfg(target_os = "linux")]` (matching CrustComP's Linux `x86_64` target in ADR [0005](../adr/0005-apache2-clean-room-linux-x86_64.md)).
2. Before configuring `Command`, record `let parent_pid = unsafe { libc::getpid() };`.
3. Attach `unsafe { cmd.pre_exec(move || { ... }) }`:
   - Call `if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 { return Err(std::io::Error::last_os_error()); }`
   - Check `if libc::getppid() != parent_pid { libc::_exit(1); }` (or return `Err(std::io::Error::from_raw_os_error(libc::ECHILD))`, which causes `std` to report the failure to the parent if still alive or `_exit` on broken pipe if dead).
   - Zero heap allocations, zero formatting, zero locks.
4. *(Residual fast-restart note)*: If `crustcompd` is `SIGKILL`ed and immediately restarted (e.g., `systemd` `Restart=on-failure`) before the old plugin finishes its `SIGTERM` shutdown, `spawn_plugin` (`cmd_supervisor.rs:1442`) will still unlink `<name>.sock`. Per-plugin lock files are explicitly out of scope for #38, so document this residual window as a future hardening candidate (or guard with `reclaim_stale_socket_path` semantics).

#### Part 2: Reserving `crustcompd` (and Supervisor Names)
- **Risk in the #38 brief:** The brief suggests modifying `validate_identifier("plugin", ..)` in `crates/crust-marketplace/src/manifest.rs:9-25` to reject `crustcompd`. Checking all call sites reveals two traps if this is done naively inside `validate_identifier`:
  1. `parse_at_target` (`crates/crust-marketplace/src/store.rs:359`) passes `kind = "target"` (not `"plugin"`), while `store.rs:103, 138, 207, 360` pass `kind = "marketplace"`, and `cmd_scaffold.rs:108` passes `kind = "version"`. A marketplace named `crustcompd` is harmless, and `"target"` should still reject `crustcompd@mkt` early.
  2. `remove_plugin` (`store.rs:318`) and `run_disable` (`cmd_supervisor.rs:250`) call `validate_identifier("plugin", name)`. If `validate_identifier("plugin", "crustcompd")` rejects `"crustcompd"`, an operator with a pre-existing broken `"crustcompd"` entry in `installed.toml` or `enabled.toml` could **never remove or disable it**!
- **Recommended design:**
  - Keep `validate_identifier(kind, value)` focused on path-traversal / syntax safety.
  - Add a dedicated `pub fn validate_plugin_name(name: &str) -> Result<(), MarketplaceError>` (e.g., in `crates/crust-marketplace/src/manifest.rs`) that calls `validate_identifier("plugin", name)?` and rejects `RESERVED_PLUGIN_NAMES` (`"crustcompd"`, and consider `"crustcomp"` for CLI clarity) via a dedicated `MarketplaceError::ReservedPluginName(String)` (or clear error variant).
  - Call `validate_plugin_name` at all creation/install/activation/startup sites: `install_from_marketplace` (`store.rs:439`), `stage_marketplace_plugin` (`store.rs:392`), `extract_plugin_archive` (`archive.rs:368`), `build_plugin_archive_bytes` (`archive.rs:98`), `scaffold_project`/`pack_plugin` (`cmd_scaffold.rs:52, 107`), `run_enable` (`cmd_supervisor.rs:230`), `resolve_target_plugins` (`cmd_supervisor.rs:1007` — note `run_start` / `run_daemon`), and defensively inside `Supervisor::spawn_plugin` (`cmd_supervisor.rs:1415`) before touching `var/run/<name>.sock` or `var/log/<name>.log`.
  - Keep `remove_plugin` (`store.rs:318`) and `run_disable` (`cmd_supervisor.rs:250`) using `validate_identifier("plugin", name)` so legacy entries remain removable/disableable.

---

## 3. Issue #39 (Q3 + Q5): Blocking `StopPlugins` in Main Loop & `reload` Stopping at First Failure

### 3.1 Confirmed Current Behavior in CrustComP

#### Q3: Blocking `StopPlugins`
- **`stop_all` (`plugins.is_empty()`) vs. selective stop (`!plugins.is_empty()`):**
  - When `plugins.is_empty()`, `DaemonRequest::StopPlugins` (`bins/crustcomp/src/cmd_supervisor.rs:1777-1783`) sets `self.stopping = true` and replies immediately; `serve_loop` (`1661-1670`) exits and runs `stop_all_reverse()`. Client-side `run_stop` (`508-529`) sends `StopPlugins` with a 5s RPC timeout (`489`), then polls `!sock_path.exists() && !daemon_pid_path(root).exists()` up to `compute_stop_wait_timeout_for(&grace_timeouts)`.
  - When `!plugins.is_empty()`, `DaemonRequest::StopPlugins` (`1784-1791`) calls `self.stop_selected(&plugins)` (`1847-1858`), which iterates in reverse and calls `stop_managed_plugin(&self.root, &mut self.plugins[idx], grace)` (`1882-1922`) **synchronously inside `handle_client`**.
  - `stop_managed_plugin` sends `SIGTERM` and runs a blocking `while Instant::now() < deadline { child.try_wait() ... thread::sleep(25ms) }` loop for up to `grace_timeout` (default 10s, configurable up to `MAX_STOP_GRACE_TIMEOUT_SECS = 3600s` at line `40`), then sends `SIGKILL` and calls `child.wait()`. During that entire period, `serve_loop` cannot accept `Status`/`Ping`/`StartPlugins` connections, probe health, or trigger backoff restarts.
  - Client-side `run_stop` (`490-503`) currently sets `req_timeout` to `compute_stop_wait_timeout_for(&grace_timeouts)` and blocks on the single `StopPlugins` RPC.

#### Q5: `run_reload` Early-Return on First Failure
- In `bins/crustcomp/src/cmd_supervisor.rs:536-585`:
  - Both the auto-discovered branch (`plugins.is_empty()`, line `541`) and the explicit-plugin branch (`!plugins.is_empty()`, line `566`) call `send_plugin_control(root, &name, &ControlRequest::Reload)?`.
  - The `?` operator aborts `run_reload` on the first failing plugin, leaving all remaining targets un-reloaded.
  - By contrast, `notify_live_plugins_reload` (`cmd_supervisor.rs:591-611`) and `update_marketplaces` (`crates/crust-marketplace/src/store.rs:145-166`) iterate every target and accumulate failures/warnings instead of aborting.

### 3.2 SeisComP Behavioral Oracle

- **`seiscomp stop` (`seiscomp-control.py:250-285, 498-520`, `kernel.py:190-229`, `waitlock.c:18-77`):**
  - Because SeisComP has no persistent daemon, `seiscomp stop` stops modules sequentially in reverse `mods` order (`seiscomp-control.py:501-515`), then `CoreModule`s last.
  - `Environment.killWait` (`kernel.py:204-229`) reads the PID from `var/run/<mod>.pid`, runs `kill <pid>` (`SIGTERM`), then blocks in `waitlock <timeout> <lockfile>` (`waitlock.c:56-74` sets `SIGALRM` for `killTimeout` = 10s default and blocks on `fcntl(F_SETLKW, F_WRLCK)`). On `SIGALRM` (`exit(2)`), `killWait` sends `kill -9 <pid>` (`SIGKILL`) and removes the `.pid` file. `stop_module` (`seiscomp-control.py:250-285`) catches per-module exceptions, continues stopping remaining modules, and removes `.run`/`.pid` files.
- **`seiscomp reload` (`seiscomp-control.py:548-563`, `kernel.py:345-347`):**
  - `on_reload` loops over all running modules (`shouldModuleRun(mod.name)`) or all named modules, calling `mod.reload()` on each **without aborting the loop** if an individual module's `reload()` returns `1` (e.g., default `Module.reload` at `kernel.py:345-347` logs `"reload not supported"` and returns `1`, and `on_reload` continues to the next module and always returns `0`).

### 3.3 Non-Blocking Stop Patterns in Modern Supervisors (`systemd`, `s6`, `runit`)

| Supervisor | Non-Blocking Daemon Loop Mechanism | Escalation (`SIGTERM` -> `SIGKILL`) | Client Wait / Poll Mechanism | Primary Source |
| :--- | :--- | :--- | :--- | :--- |
| **`systemd`** | PID 1's event loop sends `KillSignal=` (`SIGTERM`) + `SIGCONT`, records a per-unit timer for `TimeoutStopSec=`, and continues servicing D-Bus and other units | When `TimeoutStopSec=` expires without unit exit, sends `FinalKillSignal=` (`SIGKILL`, unless `SendSIGKILL=no`) | `systemctl stop` submits a stop job and waits on job completion notifications (unless `--no-block`), never stalling PID 1 | `systemd.kill(5)`, `systemd.service(5)` |
| **`s6`** | `s6-svc -d` writes `'d'` to `supervise/control` FIFO; `s6-supervise` sends `SIGTERM` + `SIGCONT`, arms an `iopause` deadline from `./timeout-kill` (ms), and stays responsive to `s6-svstat` | If child has not exited when `./timeout-kill` expires, `s6-supervise` sends `SIGKILL` | `s6-svc -wD` / `s6-svwait -d` watches state-change notifications separately from the supervisor's control pipe | [skarnet `s6-supervise`](https://skarnet.org/software/s6/s6-supervise.html), [skarnet `s6-svc`](https://skarnet.org/software/s6/s6-svc.html) |
| **`runit`** | `sv down` writes `'d'` to `supervise/control`; `runsv` sends `SIGTERM` + `SIGCONT` asynchronously and clears want-up without blocking supervision | `runsv` itself does not auto-escalate on `down`; client-side `sv -w <sec> force-stop` escalates to `'k'` (`SIGKILL`) on timeout | `sv` polls `supervise/stat` up to `-w` seconds (default 7s) | [smarden `runsv(8)`](https://smarden.org/runit/runsv.8.html), [smarden `sv(8)`](https://smarden.org/runit/sv.8.html) |

### 3.4 Recommended Algorithms, Edge Cases, and Brief Risk Review

#### Critical Bug Found in Issue #39 Brief's Suggested Implementation
The #39 brief states:
> *"On `StopPlugins`, the daemon sends SIGTERM, records `term_deadline`, sets the plugin state to `Stopped` so it is not restarted, and replies right away. The existing `terminate_if_unresponsive` and `poll_child_exit` steps of the loop finish the stop (SIGKILL after the deadline)."*

Inspecting `bins/crustcomp/src/cmd_supervisor.rs` shows **three places where setting `state = PluginState::Stopped` alone would break**:
1. **`terminate_if_unresponsive` skips non-`Running` plugins:** Line `1606` returns immediately `if managed.state != PluginState::Running { return; }`. If `state` is set to `Stopped` when `SIGTERM` is sent, `terminate_if_unresponsive` will **never send `SIGKILL`** after `term_deadline` expires!
2. **`tick_plugins` skips `poll_child_exit` for non-`Running` plugins:** Line `1806` only calls `self.poll_child_exit(i)` when `self.plugins[i].state == PluginState::Running`. A `Stopped` plugin exiting cleanly after `SIGTERM` would remain an unreaped zombie in `managed.child` until `Status` (`refresh_status` at line `1833`) happened to run!
3. **`start_ordered` could double-spawn a stopping plugin:** Line `1378` only skips spawning if `existing.state == PluginState::Running`. If a user runs `crustcomp start foo` while `foo` is `Stopped` with `child.is_some()` (still draining during its 10s `SIGTERM` grace window), `start_ordered` would delete `foo.sock` and spawn a second overlapping `foo` process while dropping the old `Child` handle!

#### Concrete Algorithm for #39 (Q3: Non-Blocking `StopPlugins`)
1. **Explicit `Stopping` state vs `Stopped` + `term_deadline`:**
   - Option A (minimal external API impact): Keep `PluginState::Stopped` (`"stopped"` in `PluginRuntimeStatus`, matching `cmd_supervisor.rs:156` and `cli_supervisor_ipc.rs:306`), and distinguish "terminating" by `managed.child.is_some()` (and `managed.term_deadline.is_some()`).
   - Option B (cleaner state machine): Add `PluginState::Stopping` (`"stopping"` -> transitions to `"stopped"` in `poll_child_exit`). Note that because CLI `crustcomp stop <plugins...>` waits until exit/reap, `crustcomp status --json` after `stop` completes still observes `"stopped"`, while concurrent `status` during shutdown observes `"stopping"`. Option A avoids changing the documented 4-value `PluginRuntimeStatus::state` string set (`running`, `backoff`, `stopped`, `crashed`); either works cleanly once the three guards below are fixed.
2. **Non-blocking `begin_stop_managed_plugin` (used by `stop_selected`):**
   - Set `managed.state = PluginState::Stopped` (or `Stopping`) and `managed.healthy = false; managed.next_restart_at = None;`.
   - If `managed.child.is_none()`, return immediately.
   - **Idempotency guard:** If `managed.term_deadline.is_some()` already (either from an earlier `StopPlugins` or an in-flight unresponsive-plugin restart), **do NOT send a second `SIGTERM` and do NOT reset `term_deadline`** (preserve the existing countdown).
   - Otherwise, compute `grace = resolve_stop_grace_timeout(&self.root, &managed.record.name)`, set `managed.term_deadline = Some(Instant::now() + grace)`, and send `libc::kill(pid, libc::SIGTERM)`. Return immediately without sleeping or waiting.
   - Keep blocking `stop_managed_plugin` (or a drain loop in `stop_all_reverse`) for daemon shutdown (`self.stopping == true` and `Drop`), where the supervisor is tearing down all plugins before exiting.
3. **Update `tick_plugins` (`1805-1816`) and `terminate_if_unresponsive` (`1604-1658`):**
   - In `tick_plugins`: call `self.poll_child_exit(i)` whenever `self.plugins[i].child.is_some()` (not only `Running`).
   - In `terminate_if_unresponsive`: allow execution when `managed.child.is_some() && (managed.state == PluginState::Running || managed.term_deadline.is_some())`. When `Instant::now() >= deadline`: send `SIGKILL`, `let _ = child.wait();`, and clear `managed.child = None; managed.term_deadline = None; managed.healthy = false;` (or call `poll_child_exit`, noting that if `state == Stopped`, `poll_child_exit` at line `1478` must still clear `child`, `healthy`, `term_deadline`, and NOT schedule backoff; if `state == Running`, it schedules backoff!). Note: keep `"sending SIGKILL"` in the warning log (`1647`) so existing test assertions (`2242, 2524`) stay satisfied.
4. **Guard `start_ordered` (`1376-1393`):**
   - If `existing.child.is_some()` and `existing.state != PluginState::Running`, return `Err(format!("plugin '{}' is still stopping; try again once it exits", rec.name))` instead of double-spawning over a live draining child.
5. **Update existing unit test `explicit_stop_of_a_plugin_mid_termination_does_not_double_kill` (`2687-2729`):**
   - That test currently calls `sup.stop_selected(&["stubborn"])` and immediately asserts `child.is_none()` and `!pid_alive(pid)`. With non-blocking `stop_selected`, update the test to verify `stop_selected` returns immediately without resetting `term_deadline` or sending a second `SIGTERM`, then drive `tick(&mut sup)` past `term_deadline` and assert `SIGKILL` + `child.is_none()` + `PluginState::Stopped` + `restart_count == 0`.
6. **Client-side `run_stop` (`477-533`) for `!stop_all`:**
   - Send `DaemonRequest::StopPlugins { plugins: plugins.clone() }` with a short RPC timeout (e.g. `Duration::from_secs(5)`, matching `stop_all` at `489`).
   - Compute `deadline = Instant::now() + compute_stop_wait_timeout_for(&grace_timeouts)`.
   - Poll `DaemonRequest::Status` every ~25ms (starting immediately using `resp.status` from `StopPlugins` so already-stopped/absent plugins return in 0ms without an extra round-trip).
   - Done when, for every `name` in `plugins`, `status.plugins.iter().find(|p| p.name == *name)` is either `None` or has `p.pid.is_none() && p.state != "running"` (and `!= "stopping"` if `Stopping` is used).
   - If `Instant::now() >= deadline`, return `Err(format!("timed out waiting for plugins to stop: {}", still_running.join(", ")))`.

#### Concrete Algorithm for #39 (Q5: `run_reload` Continues Past Failures)
1. **Resolve target list:**
   - If `plugins.is_empty()`: `targets = discover_live_plugins(root)` (when `targets.is_empty()`, print `"No running plugins to reload."` or empty JSON `{"reloaded": []}` and return `Ok(())`).
   - Otherwise: deduplicate `plugins` preserving order (or validate each with `validate_identifier("plugin", name)`).
2. **Iterate all targets without `?`:**
   - Maintain `responses: Vec<ControlResponse>` and `failures: Vec<(String, String)>`.
   - For each `name` in `targets`:
     - `match send_plugin_control(root, &name, &ControlRequest::Reload)`:
       - `Ok(resp) => responses.push(resp)`
       - `Err(err) => failures.push((name, err))`
3. **Render output & error:**
   - If `json`:
     - When `failures.is_empty()`: print `{"reloaded": responses}` (preserves existing schema).
     - When `!failures.is_empty()`: print JSON including `"reloaded"` and `"failed"` (e.g., `[{"plugin": name, "error": err}, ...]`) OR print successful reloads, then return `Err(...)` listing only the failed plugin names and their errors so exit code is non-zero (`main.rs:242-245`).
   - If plain text: print `"Reloaded plugin '...' ..."` for each item in `responses`.
   - If `!failures.is_empty()`: return `Err(...)` formatted with every failed plugin name (e.g., `failures.iter().map(|(n, e)| format!("{n}: {e}")).collect::<Vec<_>>().join("; ")` -> `"reload failed for plugin(s): ..."`), guaranteeing every failing plugin is named and no healthy plugin appears in the error.

---

## 4. Issue #50: `crustcomp stop` Reports `Connection refused` on a Stale Daemon Socket

### 4.1 Confirmed Current Behavior in CrustComP

- In `bins/crustcomp/src/cmd_supervisor.rs:477-506`:
  - `run_stop` only checks `if !sock_path.exists()` (`479`) before assuming `crustcompd` is running.
  - When `crustcompd` was killed via `SIGKILL` (or crashed), `var/run/crustcompd.sock` stays on disk.
  - `run_stop` calls `send_daemon_request_with_timeout` (`497`), which maps `DaemonRpcError::Unreachable` identically to `DaemonRpcError::Other` (`1138-1145`), returning `"failed to connect to crustcompd at .../crustcompd.sock: Connection refused"`.
- By contrast, `run_start` (`272-296`) already calls `try_send_daemon_request_with_timeout` (`1147-1180`), which maps `ErrorKind::NotFound | ErrorKind::ConnectionRefused` on `connect_uds` (`1154-1164`) to `DaemonRpcError::Unreachable`, while timeouts, resets after connect, and protocol errors map to `DaemonRpcError::Other`.

### 4.2 SeisComP Behavioral Oracle

- In SeisComP, liveness never trusts the mere existence of a `.pid` or `.run` file. `Module.isRunning` (`kernel.py:325-326`) runs `trylock var/run/<mod>.pid` (`trylock.c:29-55`): if the lock file is missing (`ENOENT`) OR exists but no live process holds `F_WRLCK`, `trylock` returns `0` (`isRunning() == False`), and `Module.stop` (`kernel.py:337-339`) reports `"<name> is not running"` rather than failing on the stale file.

### 4.3 Recommended Algorithm, Edge Cases, and Brief Risk Review

1. **Unify `run_stop` onto `try_send_daemon_request_with_timeout`:**
   - Remove (or bypass) the `if !sock_path.exists()` branch and call `try_send_daemon_request_with_timeout(&sock_path, &DaemonRequest::StopPlugins { plugins: plugins.clone() }, req_timeout)`.
   - On `Err(DaemonRpcError::Unreachable(_))` (covers both `NotFound` and `ConnectionRefused`):
     - If `plugins.is_empty()`: print `"crustcompd is not running."` and return `Ok(())`.
     - If `!plugins.is_empty()`: return `Err("crustcompd is not running".to_string())`.
   - On `Err(DaemonRpcError::Other(err))` (timeouts, handshake errors, connection resets after connect): return `Err(err)`.
2. **Stale socket cleanup race (important caution):**
   - The #50 brief notes *"Whether `stop` also removes the stale socket file is up to the implementer, but it must not remove a socket that a live daemon is listening on."*
   - **Do NOT blindly call `fs::remove_file(&sock_path)` after `ConnectionRefused`:** a concurrent `crustcomp start` could launch a new `crustcompd` and bind a fresh socket inode at `sock_path` between `stop`'s failed `connect()` and `fs::remove_file()`, deleting the live daemon's socket.
   - Either leave cleanup to `bind_uds_listener` -> `reclaim_stale_socket_path` on the next `start` (`crates/crust-ipc/src/transport.rs:439-463`), OR only unlink `crustcompd.sock` / `crustcompd.pid` after acquiring a non-blocking `flock(LOCK_EX | LOCK_NB)` on `var/run/crustcompd.lock` (since `Supervisor::new` at `cmd_supervisor.rs:1331` acquires `crustcompd.lock` *before* `bind_socket`, holding `LOCK_EX` proves no `Supervisor` is alive) AND re-probing `connect_uds` = `ConnectionRefused`. Leaving the stale socket for `reclaim_stale_socket_path` (or guarding with `crustcompd.lock`) is race-free; note that a unit test creating only a bare stale socket without `crustcompd.lock` won't crash either way if cleanup is skipped or lock-file-existence-checked safely.
3. **Interaction with #39 `Status` polling loop in `run_stop`:**
   - During `!stop_all` `Status` polling (added by #39), if a `Status` poll returns `Err(DaemonRpcError::Unreachable(_))` *after* `StopPlugins` already returned `Ok` (e.g., a concurrent `crustcomp stop` stopped the whole daemon while selective `stop <plugin>` was polling), treat the daemon as gone and verify the plugin socket is unreachable or return an explicit error rather than silently hanging until deadline; `Err(DaemonRpcError::Other(err))` remains an error.

---

## 5. Fix Plan & Implementation Order

### Dependency Order
1. **#37 (standalone crate boundary, touches `crates/crust-config`, `crates/crust-marketplace`, `bins/crustcomp/src/cmd_supervisor.rs`):** Moves `EnabledPlugins` load/save out of `cmd_supervisor.rs` first so later edits to `cmd_supervisor.rs` rebase cleanly.
2. **#38 (isolated to `spawn_plugin` + `validate_plugin_name`):** Can proceed before or right after #39; doing it before #39 avoids merge conflicts around `cmd_supervisor.rs` imports and `spawn_plugin`.
3. **#39 (rewrites `run_stop`, `run_reload`, `stop_selected`, `tick_plugins`, `terminate_if_unresponsive`, `start_ordered` in `cmd_supervisor.rs`):** Must land **before #50**.
4. **#50 (blocked by #39):** Updates the rewritten `run_stop` path in `cmd_supervisor.rs` to handle `DaemonRpcError::Unreachable` cleanly.

### Per-Issue Fix Plan

| Issue | Size | Files | Concrete Steps | Required Tests |
| :--- | :--- | :--- | :--- | :--- |
| **#37** | **S** | `crates/crust-config/src/lib.rs`, `crates/crust-config/src/root.rs` (or `enabled.rs`), `crates/crust-marketplace/src/error.rs`, `crates/crust-marketplace/src/store.rs`, `bins/crustcomp/src/cmd_supervisor.rs` | 1. Move `EnabledPlugins`, `enabled_plugins_path`, `load_enabled_plugins`, `save_enabled_plugins` into `crust-config` (`write_file_atomic`).<br>2. Add `MarketplaceError::PluginHasDependents { plugin, dependents }`.<br>3. In `remove_plugin`: validate id -> load `installed.toml` & check installed -> check dependents before disk mutation -> load `enabled.toml` -> stage `plugins/<name>/` move to backup -> save `installed.toml` -> if `was_enabled`, save `enabled.toml` -> commit/rollback.<br>4. Reuse shared `load/save_enabled_plugins` in `cmd_supervisor.rs`. | 1. CLI test: `init` -> `install` -> `enable` -> `remove` -> verify `enabled.toml` drops plugin & `crustcomp start` does not fail on it.<br>2. Unit/CLI test: install `a` and `b` (depends on `a`), `remove a` fails naming `b` and leaves `plugins/a/`, `installed.toml`, and `enabled.toml` unchanged.<br>3. Remove unenabled plugin leaves `enabled.toml` absent/byte-identical. |
| **#38** | **S–M** | `crates/crust-marketplace/src/manifest.rs`, `crates/crust-marketplace/src/error.rs`, `crates/crust-marketplace/src/store.rs`, `crates/crust-marketplace/src/archive.rs`, `bins/crustcomp/src/cmd_scaffold.rs`, `bins/crustcomp/src/cmd_supervisor.rs` | 1. Add `validate_plugin_name` rejecting `RESERVED_PLUGIN_NAMES` (`"crustcompd"`, `"crustcomp"`); wire into install, archive extract/build, scaffold/pack, `enable`, `start`, and `spawn_plugin` (keep `validate_identifier` on `remove_plugin` & `run_disable`).<br>2. In `spawn_plugin` (`#[cfg(target_os = "linux")]`): capture `parent_pid = libc::getpid()` before `spawn()`, add async-signal-safe `pre_exec` calling `prctl(PR_SET_PDEATHSIG, SIGTERM)` + `getppid() != parent_pid` check. | 1. Integration test: spawn a child supervisor process that spawns a grandchild child (trapping/logging `SIGTERM` or exiting on `SIGTERM`), `SIGKILL` the supervisor process, assert grandchild exits with `SIGTERM` within deadline.<br>2. Tests: `plugin install`, `enable`, `start`, and `spawn_plugin` reject `"crustcompd"`. |
| **#39** | **M** | `bins/crustcomp/src/cmd_supervisor.rs`, `bins/crustcomp/tests/cli_supervisor_ipc.rs` | 1. Add non-blocking `begin_stop_managed_plugin` (sets `Stopped` + `term_deadline` idempotently, sends `SIGTERM`, returns immediately) and call from `stop_selected`.<br>2. Fix `tick_plugins` (`poll_child_exit` when `child.is_some()`), `terminate_if_unresponsive` (run when `term_deadline.is_some()`, clear `child` after `SIGKILL`+`wait`), and `start_ordered` (reject `StartPlugins` while `child.is_some()`).<br>3. Update `run_stop` (`!stop_all`) to send fast `StopPlugins` then poll `DaemonRequest::Status` until targets exit/reap.<br>4. Rewrite `run_reload` to try all targets, collect `(name, err)`, print successes, and return combined error naming only failed plugins. | 1. Daemon test: stop a `SIGTERM`-ignoring plugin via `StopPlugins { plugins: ["stubborn"] }`; verify `Status` answers in `< 1s`, `SIGKILL` fires after grace, and CLI `stop stubborn` returns afterwards.<br>2. Update `explicit_stop_of_a_plugin_mid_termination_does_not_double_kill` for non-blocking `stop_selected`.<br>3. Test `StartPlugins` rejected while plugin is still draining.<br>4. CLI/unit test: `reload` with `A` failing and `B` healthy reloads `B` and returns error naming only `A`. |
| **#50** | **S** | `bins/crustcomp/src/cmd_supervisor.rs`, `bins/crustcomp/tests/cli_supervisor_ipc.rs` | 1. Replace `send_daemon_request_with_timeout` in `run_stop` with `try_send_daemon_request_with_timeout` (removing/unifying `!sock_path.exists()`).<br>2. Map `DaemonRpcError::Unreachable` to `"crustcompd is not running."` + `Ok(())` when `plugins.is_empty()`, and `Err("crustcompd is not running")` when `!plugins.is_empty()`.<br>3. Preserve `DaemonRpcError::Other` errors; avoid racy unguarded `remove_file` on `crustcompd.sock`. | 1. CLI test: bind UDS listener at `var/run/crustcompd.sock` and drop it (stale socket), run `crustcomp stop` -> exits `0`, stdout contains `"not running"`.<br>2. Same stale socket with `crustcomp stop plug-a` -> exits non-zero, stderr contains `"not running"` and not `"Connection refused"`.<br>3. Verify `DaemonRpcError::Other` (frozen handshake/timeout) still errors; existing `stop` tests pass. |

---

## 6. Primary Sources Cited

- **Linux man-pages 6.17 (host Linux `7.0.0-30-generic`, glibc `2.43`):**
  - `prctl(2)` / `PR_SET_PDEATHSIG(2const)` (`PR_SET_PDEATHSIG` semantics, parent-thread-exit caveat, `fork` + setuid/setgid/capabilities reset, already-dead-parent race)
  - `signal-safety(7)` (async-signal-safe functions permitted between `fork()` and `execve()`, including `getppid(2)` and `_exit(2)`)
- **Rust standard library (`rustc 1.100.0`):**
  - `/home/utabdev/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/share/doc/rust/html/src/std/os/unix/process.rs.html:36-130` (`std::os::unix::process::CommandExt::pre_exec` async-signal-safety, allocator/mutex restrictions, `Error::new` vs `last_os_error`, panic abort caveat)
- **External supervisor references:**
  - `systemd.kill(5)` & `systemd.service(5)` (systemd `259.5` local man pages: `KillSignal=`, `TimeoutStopSec=`, `SendSIGKILL=`, `FinalKillSignal=`)
  - skarnet `s6`: <https://skarnet.org/software/s6/s6-supervise.html>, <https://skarnet.org/software/s6/s6-svc.html>
  - `runit`: <https://smarden.org/runit/runsv.8.html>, <https://smarden.org/runit/sv.8.html>
- **SeisComP behavioral oracle (AGPL-3.0, cited by path:line only):**
  - `/home/utabdev/seis-project/seiscomp/src/system/apps/seiscomp/seiscomp-control.py:166-167, 236-300, 411-587, 784-788, 1147-1299, 1601-1623`
  - `/home/utabdev/seis-project/seiscomp/src/system/libs/python/seiscomp/kernel.py:132-229, 295-387`
  - `/home/utabdev/seis-project/seiscomp/src/system/apps/utils/trylock.c:17-56`, `waitlock.c:18-77`, `run_with_lock.c:38-118`, `lockutil.c:16-67`
- **CrustComP repository files:**
  - `/home/utabdev/seis-project/crustcomp/bins/crustcomp/src/cmd_supervisor.rs:118-258, 261-329, 421-611, 714-800, 987-1180, 1182-1922, 2687-2729, 2822-2928, 3063-3098`
  - `/home/utabdev/seis-project/crustcomp/crates/crust-marketplace/src/store.rs:75-95, 145-166, 317-362, 383-440, 719-812`
  - `/home/utabdev/seis-project/crustcomp/crates/crust-marketplace/src/manifest.rs:9-25, 267-306`
  - `/home/utabdev/seis-project/crustcomp/crates/crust-marketplace/src/archive.rs:98, 368`
  - `/home/utabdev/seis-project/crustcomp/crates/crust-marketplace/src/error.rs:7-248`
  - `/home/utabdev/seis-project/crustcomp/crates/crust-ipc/src/transport.rs:335-463`
  - `/home/utabdev/seis-project/crustcomp/crates/crust-plugin-sdk/src/lib.rs:657-730`
  - `/home/utabdev/seis-project/crustcomp/crates/crust-plugin-sdk/src/event.rs:650, 774-785`
  - `/home/utabdev/seis-project/crustcomp/bins/crustcomp/src/cmd_scaffold.rs:51-52, 107-108`
  - `/home/utabdev/seis-project/crustcomp/bins/crustcomp/tests/cli_supervisor_ipc.rs:106-143, 289-348`
