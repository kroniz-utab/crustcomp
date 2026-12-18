# Marketplace Target Resolution, Terminal Output Escaping, and Redirect Downgrade Hardening

This research note grounds CrustComP Issues [#36](https://github.com/kroniz-utab/crustcomp/issues/36), [#41](https://github.com/kroniz-utab/crustcomp/issues/41), and [#49](https://github.com/kroniz-utab/crustcomp/issues/49) (parent audit [#35](https://github.com/kroniz-utab/crustcomp/issues/35) and transport/trust umbrella [#40](https://github.com/kroniz-utab/crustcomp/issues/40)) in the current workspace code, primary upstream documentation/implementations, and SeisComP behavioral oracle checks (`docs/adr/0005-apache2-clean-room-linux-x86_64.md`).

---

## 1. Issue #36 (S1): Syntax-Only Target Classification (`<plugin>@<marketplace>` vs. Local Tarball)

### 1.1 Current Behavior in CrustComP

In `crates/crust-marketplace/src/store.rs`, both `install_target` (`store.rs:267-290`) and `upgrade_target` (`store.rs:297-312`) classify a positional `target: &str` before checking `<plugin>@<marketplace>`:

- When `bundle == true` in `install_target` (`store.rs:273-276`), the function calls `parse_at_target(target)?` directly and routes to `install_bundle`.
- Otherwise, `install_target` (`store.rs:278-282`) and `upgrade_target` (`store.rs:302-305`) both execute:
  - Construct `let tarball_path = Path::new(target);`
  - Branch to `install_from_local_tarball` if `target.ends_with(".tar.zst") || tarball_path.is_file()`
  - Only if that condition is `false` do they call `try_parse_at_target(target)?` (`store.rs:345-350`), which delegates to `parse_at_target(target)` (`store.rs:352-362`) and `install_from_marketplace` (`store.rs:432-479`).
  - Otherwise, return `MarketplaceError::InvalidTarget(target.to_string())` (`crates/crust-marketplace/src/error.rs:18-19`).

**Security consequence:** Because `tarball_path.is_file()` probes the current working directory (`cwd`) **before** `@` syntax is checked, placing a file named `seedcrust@official` in `cwd` causes `crustcomp plugin install seedcrust@official` (and `plugin upgrade seedcrust@official`) to invoke `install_from_local_tarball` (`store.rs:481-545`) instead of `install_from_marketplace`. `install_from_local_tarball` never calls `verify_catalog_archive_integrity` (`crates/crust-marketplace/src/gate.rs:25-64`, SHA-256 + Ed25519) or `verify_catalog_matches_manifest` (`gate.rs:70-93`), silently installing an unverified local archive when the user explicitly requested a marketplace target.

### 1.2 Established Package Manager Precedent & SeisComP Oracle

| Tool | How "Local Path vs. Registry Name" Is Decided | Primary Source |
| :--- | :--- | :--- |
| **Cargo** (`cargo install`) | Positional `[CRATE[@<VER>]]` **always** resolves against a registry; local filesystem installs require an explicit `--path <PATH>` flag. Never inspects `cwd`. | `cargo install --help` (`rustc 1.100.0` / Cargo CLI) |
| **APT** (`apt install`) | Positional package names never match local files in `cwd`, even if a `.deb` file with that name exists. Local `.deb` installs require a path prefix (`/`, `./`, or `../`, e.g., `apt install ./pkg.deb`); otherwise `apt` treats the argument as a repository package name. | `apt(8)`, `apt-get(8)`; Debian `apt-team/apt` `apt-private/private-install.cc` |
| **npm** (`npm install`) | `npm-package-arg` distinguishes registry specs (`pkg`, `pkg@1.2.3`, `@scope/pkg`) from local filesystem targets purely by syntax: local paths must start with `/`, `./`, `../`, or `file:`. | npm docs (`docs.npmjs.com` `package-spec`, `npm-install`) |
| **pip** (`pip install`) | Evaluates URLs, local project/archive paths, and requirement specifiers in order. In `pip/_internal/req/constructors.py`, local path handling is gated on path-like syntax (`_looks_like_path` / `os.path.sep` / archive extensions) rather than letting arbitrary bare names in `cwd` shadow PyPI packages. | PyPA `pip install` docs (`pip.pypa.io`); `pypa/pip` `src/pip/_internal/req/constructors.py` |
| **SeisComP** (`seiscomp install-deps`) | **None (no analogous mechanism).** `seiscomp install-deps PKG1 [PKG2 ...]` (`src/system/apps/seiscomp/seiscomp-control.py:850-925`, identical behavior in `seiscomp-6.9.2`) maps fixed OS dependency group names (`base`, `gui`, `mariadb-server`, etc.) to bundled shell scripts under `share/deps/<distro>/<ver>/install-<pkg>.sh`. SeisComP has no plugin marketplace, no `<name>@<source>` target syntax, and no local-archive vs. registry target disambiguation. | Behavioral oracle: `/home/utabdev/seis-project/seiscomp/src/system/apps/seiscomp/seiscomp-control.py:850-925` |

### 1.3 Recommended Fix, Edge Cases, and Brief Ambiguities

**Recommended approach:** Extract a single private classifier in `crates/crust-marketplace/src/store.rs` shared by `install_target` (when `!bundle`) and `upgrade_target`:

```text
enum TargetSpec<'a> {
    LocalTarball(&'a Path),
    Marketplace { plugin: &'a str, marketplace: &'a str },
}

classify_target(target: &str) -> Result<TargetSpec<'_>, MarketplaceError>:
  1. If target.ends_with(".tar.zst") || target.contains('/'):
       return Ok(TargetSpec::LocalTarball(Path::new(target)))
  2. If let Some((plugin, marketplace)) = try_parse_at_target(target)?:
       return Ok(TargetSpec::Marketplace { plugin, marketplace })
  3. Else:
       return Err(MarketplaceError::InvalidTarget(target.to_string()))
```

Never call `Path::exists()` or `Path::is_file()` during target classification. Keep `if bundle { ... }` at the top of `install_target` (`store.rs:273-276`) so `--bundle <name>@<mkt>` continues to skip local tarball matching entirely (even if a file named `<name>@<mkt>` exists in `cwd`).

**Edge cases:**
- `seedcrust@official` with a file `seedcrust@official` in `cwd`: no `.tar.zst`, no `/` -> `TargetSpec::Marketplace` -> `MarketplaceNotFound("official")` (or verified install if registered). Local file is never read.
- `./seedcrust@official` or `subdir/seedcrust@official`: contains `/` -> `TargetSpec::LocalTarball`.
- `seedcrust@official.tar.zst`: ends in `.tar.zst` (checked before `@`) -> `TargetSpec::LocalTarball`.
- `foo.tar.zst` in `cwd` (no `/`): ends in `.tar.zst` -> `TargetSpec::LocalTarball`.
- Extensionless bare filename `my-plugin` in `cwd` (no `/`, no `.tar.zst`, no `@`): classified as `InvalidTarget` (consistent with `apt` and `npm`; users pass `./my-plugin`).
- Empty `target`, `.`, `..`, `a@`, `@b`, `a@b@c`, or whitespace/control characters around `@`: `try_parse_at_target` -> `parse_at_target` rejects with `InvalidTarget` or `InvalidIdentifier`.
- Directory path with trailing slash (`dir/` or `./`): contains `/` -> enters `install_from_local_tarball` -> `fs::read` fails with `EISDIR` mapped to `MarketplaceError::FetchFailed`.

**Brief notes / minor ambiguities:**
- Issue #36 lists `try_parse_at_target: unchanged`. Keeping `try_parse_at_target` intact (`store.rs:345-350`) and calling it in step 2 of `classify_target` satisfies this literally.
- Checking `target.contains('/')` matches the Linux `x86_64` scope (`docs/adr/0005-apache2-clean-room-linux-x86_64.md`); `validate_identifier` (`manifest.rs:14`) also rejects `\\`.
- Existing workspace tests in `crates/crust-marketplace/src/store.rs` and `bins/crustcomp/tests/` all pass full temp paths ending in `.tar.zst` (no test relies on extensionless bare filenames in `cwd`).

**Tests to write:**
- Unit tests in `crates/crust-marketplace/src/store.rs` (changing `cwd` safely or using a helper/subprocess, though note Rust tests run in parallel in one process so **do not** mutate process-global `std::env::set_current_dir` in unit tests! Use a CLI integration test in `bins/crustcomp/tests/cli_marketplace_plugin.rs` with `Command::current_dir(temp.path())` for `cwd`-relative tests, plus unit tests in `store.rs` for `classify_target` directly on `"x@y"`, `"./x@y"`, `"foo.tar.zst"`, `"foo@bar.tar.zst"`, `"bare"`, `"a@b@c"`!):
  - **Crucial testing pitfall:** `std::env::set_current_dir` affects the entire `cargo test` process and races with parallel unit tests. Put the `cwd` file-shadowing regression tests (`x@y` file in `cwd`, `./x@y`, `foo.tar.zst`, for both `plugin install` and `plugin upgrade`) in `bins/crustcomp/tests/cli_marketplace_plugin.rs` using `Command::current_dir(temp.path())`, and test `classify_target` syntactically in `store.rs` unit tests (or test `install_target`/`upgrade_target` on `./<dir>/x@y` vs `x@y`).

---

## 2. Issue #41 (S5): Control-Character Rejection and Terminal-Safe Escaping

### 2.1 Current Behavior in CrustComP

1. **`validate_identifier` (`crates/crust-marketplace/src/manifest.rs:9-25`):**
   Rejects empty strings, `.`, `..`, `/`, `\`, `\0`, `@`, and `char::is_whitespace`. It does **not** reject C0 control characters (`\x01..=\x1f` except `\t`, `\n`, `\r`, `\x0b`, `\x0c` covered by `is_whitespace`), DEL (`\x7f`), or C1 control characters (`U+0080..=U+009F` except `U+0085` NEL covered by `is_whitespace`). Notably, ESC (`\x1b`), BEL (`\x07`, OSC terminator), BS (`\x08`), and C1 CSI (`\u{009b}`) all pass `validate_identifier`.
2. **Unvalidated catalog & manifest fields:**
   - `sync_marketplace_catalog` (`crates/crust-marketplace/src/source.rs:98-168`) parses `marketplace.toml` and validates `public_key` (`144-151`), but never calls `validate_identifier` on `catalog.marketplace.name`, `entry.name`, `entry.version`, or bundle names.
   - `search_plugins` (`crates/crust-marketplace/src/store.rs:227-260`) reads the cached `marketplace.toml` and returns `PluginSearchHit` values verbatim without calling `validate_identifier`. (`validate_identifier("plugin", &entry.name)` is only called later during `stage_marketplace_plugin` at `store.rs:392` and `extract_plugin_archive` at `archive.rs:368`; `manifest.version` is validated in `cmd_scaffold.rs:108` during `pack`, not in `extract_plugin_archive`.)
3. **CLI printers (`bins/crustcomp/src/cmd_marketplace.rs`):**
   All user-facing output lines interpolate strings directly with `println!`:
   - `PluginCommands::Search` (`cmd_marketplace.rs:191-204`): prints `hit.entry.name`, `hit.marketplace`, `hit.entry.version`, and `hit.entry.description`.
   - `PluginCommands::List` (`cmd_marketplace.rs:242-245`): prints `plugin.name`, `plugin.version`, and `plugin.marketplace`.
   - `PluginCommands::Install` / `Upgrade` / `Remove` (`cmd_marketplace.rs:220-235`): prints `record.name`, `record.version`, `name`.
   - `MarketplaceCommands::Add` / `List` / `Update` / `Remove` (`cmd_marketplace.rs:148-178`): prints `entry.name`, `entry.source`, `mkt`, `name`.
4. **Error printing (`crates/crust-marketplace/src/error.rs` and `bins/crustcomp/src/main.rs:243`):**
   `MarketplaceError::InvalidIdentifier` (`error.rs:9-15`) formats `value` verbatim (`"invalid {kind} identifier '{value}'"`) and `main.rs:243` prints `eprintln!("error: {err}")`. Even if `validate_identifier` rejects `\x1b[2J`, printing the raw `InvalidIdentifier` error emits `\x1b[2J` to `stderr`.

### 2.2 Primary Sources & Established Practices

- **Rust `char::is_control` and `char::escape_default` (`std::primitive::char`, https://doc.rust-lang.org/std/primitive.char.html):**
  - `char::is_control(self) -> bool` returns `true` iff the code point has Unicode General Category `Cc` (Control), defined as `'\0'..='\x1f'` and `'\x7f'..='\u{9f}'`. This covers all C0 controls (NUL, BEL, BS, TAB, LF, VT, FF, CR, ESC `\x1b`, etc.), DEL (`\x7f`), and all C1 controls (including CSI `\u{9b}`, DCS `\u{90}`, OSC `\u{9d}`, ST `\u{9c}`).
  - `char::escape_default(self)` escapes `\t`, `\r`, `\n`, `'`, `"`, `\`, leaves printable ASCII `0x20..=0x7e` unchanged, and applies `escape_unicode()` (`\u{...}`) to **all other characters** — including non-ASCII UTF-8 letters such as `'ü'` (`\u{fc}`), `'地'` (`\u{5730}`), and `'震'` (`\u{9707}`).
  - **Critical implication:** Calling `str::escape_default()` or `c.escape_default()` unconditionally violates #41's acceptance criterion (*"Non-ASCII descriptions (e.g. `Gempa ü 地震`) print unchanged"*) and unnecessarily escapes quotes/backslashes. `escape_default()` must be called **only when `c.is_control()` is true**.
- **systemd (`systemd/systemd`, `src/basic/escape.c`, `string-util.h`, `src/shared/logs-show.c`):**
  Uses `string_has_cc()` to detect control characters in untrusted metadata (device strings, environment entries, `os-release` fields) and `cescape()` to render control/non-printable sequences visibly before logging or terminal display.
- **Git (`git-config(1)`, https://git-scm.com/docs/git-config `core.quotePath`):**
  Escapes control characters (`\t`, `\n`, etc.) using C-style backslash sequences before writing paths to terminal output (`core.quotePath = true` by default; `false` passes non-ASCII UTF-8 bytes >= `0x80` through unquoted).
- **SeisComP behavioral oracle:**
  **None.** `seiscomp-control.py` (`on_list` at `617-703`, `on_status` at `718-752` in `/home/utabdev/seis-project/seiscomp/src/system/apps/seiscomp/seiscomp-control.py`) inspects only local installed modules and has no remote catalog search or terminal-control-character escaping.

### 2.3 Recommended Fix, Edge Cases, and Brief Ambiguities

1. **Identifier validation (`crates/crust-marketplace/src/manifest.rs:9-25`):**
   Add `|| value.chars().any(char::is_control)` to `validate_identifier`. Keep `char::is_whitespace` so non-control spaces (`' '`, `\u{00a0}`, etc.) remain rejected.
2. **Terminal-safe escaping helper (e.g., `pub fn escape_control_chars(input: &str) -> String` in `crates/crust-marketplace/src/manifest.rs` and re-exported in `lib.rs`, or `Cow<'_, str>`):**
   ```text
   for ch in input.chars():
     if ch.is_control() -> out.extend(ch.escape_default())
     else                -> out.push(ch)
   ```
   Wait-free of regex/allocation overhead when wrapped with an early `if !input.chars().any(char::is_control)` fast path (if returning `Cow<'_, str>`).
   - `\x1b[2J` -> `\u{1b}[2J` (no raw `0x1b` byte)
   - `\u{009b}2J` (C1 CSI) -> `\u{9b}2J` (no raw `0xc2 0x9b`)
   - `\x07` (BEL) -> `\u{7}`
   - `\n`, `\r`, `\t` -> `\n`, `\r`, `\t` (prevents multi-line fake-row injection in `plugin search` / `plugin list`)
   - `"Gempa ü 地震"` -> `"Gempa ü 地震"` (unchanged)
   - Quotes/backslashes in descriptions (e.g., `"foo \"bar\" \\ baz"`) -> unchanged
3. **Apply escaping at CLI print sites (`bins/crustcomp/src/cmd_marketplace.rs`):**
   Escape **all** catalog-, manifest-, and registry-derived fields before `println!`:
   - `PluginCommands::Search` (`191-204`): `hit.entry.name`, `hit.marketplace`, `hit.entry.version`, and `desc`
   - `PluginCommands::List` (`242-245`): `plugin.name`, `plugin.version`, `origin`
   - `PluginCommands::Install` / `Upgrade` / `Remove` (`220-235`): `name`, `version`
   - `MarketplaceCommands::Add` / `List` / `Update` / `Remove` (`148-178`): `name`, `source`
   Why escape `hit.entry.name` too? Because `search_plugins` (`store.rs:236-256`) does not call `validate_identifier` on `entry.name` when reading `marketplace.toml`. Escaping on print guarantees zero raw control bytes reach `stdout` even from a crafted `marketplace.toml` during `plugin search`, without breaking `search` for other valid entries in the same catalog.
4. **Error-path hardening (recommended, low-cost):**
   In `crates/crust-marketplace/src/error.rs`, escape `value` in `MarketplaceError::InvalidIdentifier`'s `#[error(...)]` format (or via a `#[error("invalid {kind} identifier '{}'", escape_control_chars(.value))]` / custom helper, which `thiserror 2` supports in format args, or passing escaped value) so `eprintln!("error: {err}")` in `main.rs:243` does not echo raw `\x1b` to `stderr` when `validate_identifier` rejects a bad identifier. (Check whether any test inspects `InvalidIdentifier { value }` directly — keeping the field raw and escaping in the `#[error(...)]` display expression preserves structural equality while hardening terminal output.)

**Risk / ambiguity notes:**
- Unicode Format characters (`Cf`, such as `U+202E` RLO bidirectional override) are **not** matched by `char::is_control` (`Cc`). Out of scope for #41's explicit `char::is_control` requirement, but worth noting if bidi spoofing becomes a future concern.
- `validate_identifier` is also used by `cmd_supervisor.rs` and `cmd_scaffold.rs`; rejecting `char::is_control` there is strictly beneficial and breaks no valid plugin/marketplace/version identifier.

**Tests to write:**
- Unit tests in `crates/crust-marketplace/src/manifest.rs`:
  - `validate_identifier` rejects `\x1b`, `\x07`, `\x7f`, `\u{009b}`, `\n`, `\r`, `\t`, while accepting `"seedcrust"`, `"seed-crust_1"`, and non-ASCII non-control text if allowed (or standard identifiers).
  - `escape_control_chars` escapes `\x1b[2J` -> `\\u{1b}[2J`, `\u{009b}2J` -> `\\u{9b}2J`, `\n`/`\r`/`\t` -> `\\n`/`\\r`/`\\t`, and leaves `"Gempa ü 地震"` and `"a \"b\" \\ c"` completely unchanged.
- CLI integration test in `bins/crustcomp/tests/cli_marketplace_plugin.rs`:
  - Serve/register a catalog containing a plugin whose `description` (and `version`, and a sibling entry's `name`) contains `\x1b[2J` and `"Gempa ü 地震"`, run `crustcomp plugin search`, assert `stdout` contains no `0x1b` byte (`!out.stdout.contains(&0x1b)`), contains `\\u{1b}[2J`, and contains `"Gempa ü 地震"` verbatim.

---

## 3. Issue #49 (S2 Redirect-Downgrade): `--proto-redir =https`

### 3.1 Current Behavior in CrustComP

In `crates/crust-marketplace/src/source.rs:278-295`, `build_curl_args(url: &str, max_bytes: u64)` constructs:

```text
-fsSL --globoff --proto =http,https --proto-redir =http,https --max-filesize <max_bytes> --connect-timeout 10 --max-time 60 -- <url>
```

- `build_curl_args` is used by `fetch_http_bytes_with_limit` (`source.rs:323-377`), which backs both `sync_marketplace_catalog` (`source.rs:123`) and `fetch_archive_bytes` (`source.rs:231, 273`).
- `curl_args_harden_protocols_redirects_globbing_and_filesize` (`source.rs:564-576`) asserts `["--proto-redir", "=http,https"]`.
- `fetch_http_bytes_rejects_oversized_and_unsafe_redirect_responses` (`source.rs:592-685`) tests `/redirect-file` (`Location: file:///etc/passwd`) against a plain HTTP `TcpListener` on `127.0.0.1:0`.

Because `--proto-redir =http,https` permits HTTP redirects, a fetch beginning at `https://...` follows a `301`/`302`/`303`/`307`/`308` `Location: http://...` redirect over unencrypted, unauthenticated HTTP. Combined with an unsigned marketplace or initial TOFU key-pinning at `marketplace add` time (parent issue `#40`), an on-path attacker can tamper with `marketplace.toml` or inject a malicious `public_key`.

### 3.2 Primary Sources (`curl` Man Page & Empirical Verification) & SeisComP Oracle

- **`curl(1)` man page (`--proto` and `--proto-redir`, https://curl.se/docs/manpage.html; verified locally on `curl 8.18.0`):**
  - `--proto =http,https`: resets the permitted initial transfer protocols to `http` and `https` only (`=` means "permit only this protocol, ignoring the list already permitted").
  - `--proto-redir =https`: limits protocols permitted when following redirects (`-L` / `--location`) strictly to `https`. Per `curl(1)`: *"Protocols denied by `--proto` are not overridden by this option."*
  - Underlying libcurl option: `CURLOPT_REDIR_PROTOCOLS_STR` (`https://curl.se/libcurl/c/CURLOPT_REDIR_PROTOCOLS_STR.html`, replacing the earlier bitmask `CURLOPT_REDIR_PROTOCOLS`; CLI `--proto-redir` syntax has been stable since curl 7.19.4).
  - **Empirical check on host `curl 8.18.0`:** Running `curl -fsSL --globoff --proto =http,https --proto-redir =https -- http://127.0.0.1:<port>/r` where `/r` returns `302 Found` with `Location: http://127.0.0.1:1/target` fails immediately without connecting to port 1, exiting with status **`1`** (`CURLE_UNSUPPORTED_PROTOCOL`, https://curl.se/libcurl/c/libcurl-errors.html) and stderr:
    `curl: (1) Protocol "http" disabled (in redirect)`
- **SeisComP behavioral oracle:**
  **None.** SeisComP's dependency script `src/system/apps/seiscomp/share/deps/{debian/13,rhel/10}/install-iloc.sh:6,42` invokes `wget -O ...` without redirect protocol restrictions.

### 3.3 Recommended Fix, Edge Cases, and Brief Ambiguities

1. **Change `build_curl_args` (`crates/crust-marketplace/src/source.rs:285`):**
   Replace `"=http,https".to_string()` with `"=https".to_string()` for `--proto-redir`. Leave `--proto =http,https` unchanged (`#40` scope).
2. **Error diagnostic for the accepted `http:// -> http://` side effect (`source.rs:364-374`):**
   - Note: This repository has **no** `CHANGELOG.md` or release notes file.
   - In `fetch_http_bytes_with_limit` (`source.rs:364-374`), when `!status.success()`, check whether `status.code() == Some(1)` (curl `CURLE_UNSUPPORTED_PROTOCOL`) or `stderr_trimmed` indicates a blocked redirect (`"in redirect"` or `"disabled"`). Append a brief clarification to `reason`, e.g.:
     `(redirects are restricted to https://; http:// -> http:// and https:// -> http:// redirects are rejected)`
     This directly satisfies #49's instruction to document the `http://` -> `http://` redirect failure in the error message.
3. **Edge cases & test-harness constraint:**
   - `https://` -> `https://`: allowed.
   - `http://` -> `https://`: allowed (`https` is permitted by `--proto-redir =https`).
   - `https://` -> `http://`: rejected (`CURLE_UNSUPPORTED_PROTOCOL`, exit code 1).
   - `http://` -> `http://`: rejected (accepted side effect in #49).
   - `http://` / `https://` -> `file://`, `ftp://`, `gopher://`, etc.: rejected.
   - **Important test-harness detail:** `crates/crust-marketplace/Cargo.toml` has **no** TLS/HTTP server dependencies; both `source.rs:592-685` and `bins/crustcomp/tests/cli_marketplace_plugin.rs:96-171` use plain HTTP `TcpListener` on `127.0.0.1:0`. A literal `https://` -> `http://` test in `source.rs` would require adding TLS server + self-signed cert dependencies plus `--cacert` support to `build_curl_args` (out of scope). Adding a `/redirect-http` route (`Location: http://{addr}/ok`) to `fetch_http_bytes_rejects_oversized_and_unsafe_redirect_responses` (`source.rs:592-685`) exercises the exact same `--proto-redir =https` rejection path in `curl` (`Protocol "http" disabled (in redirect)` -> `MarketplaceError::FetchFailed`) with zero new dependencies.
   - Note on `git` transport (`sync_git_repo`, `source.rs:379-431`): Git's HTTP redirect policy (`http.followRedirects`) is independent of `curl` and remains out of scope for #49 (belongs with `#40`).

**Tests to write:**
- Update `curl_args_harden_protocols_redirects_globbing_and_filesize` (`source.rs:564-576`) to assert `["--proto-redir", "=https"]` and `["--proto", "=http,https"]`.
- Extend `fetch_http_bytes_rejects_oversized_and_unsafe_redirect_responses` (`source.rs:592-685`) with `/redirect-http` (`302 Found`, `Location: http://{addr}/ok`), asserting `Err(MarketplaceError::FetchFailed { reason, .. })` and verifying the target `/ok` is never fetched / `reason` mentions disabled redirect protocol.

---

## 4. Fix Plan & Cross-Issue Dependencies

All three issues are independent, small, and can be implemented in parallel or in a single PR/stack without blocking on [#40](https://github.com/kroniz-utab/crustcomp/issues/40):

| Issue | Size | Steps & Files | Verification Tests |
| :--- | :---: | :--- | :--- |
| **#36 (S1)** | **S** | 1. Add syntax-only `classify_target` helper in `crates/crust-marketplace/src/store.rs` (`.tar.zst` or `/` -> local tarball; else `try_parse_at_target` -> marketplace; else `InvalidTarget`).<br>2. Replace duplicate `is_file()` checks in `install_target` (`store.rs:278-289`) and `upgrade_target` (`store.rs:302-311`) with `classify_target`. | Unit tests in `store.rs` for `classify_target`; CLI tests in `bins/crustcomp/tests/cli_marketplace_plugin.rs` with `Command::current_dir` containing a decoy `x@y` file for `plugin install x@y`, `plugin upgrade x@y`, `plugin install ./x@y`, and `plugin install foo.tar.zst`. `cargo test --workspace && cargo clippy -- -D warnings`. |
| **#41 (S5)** | **S–M** | 1. Update `validate_identifier` in `crates/crust-marketplace/src/manifest.rs:9-25` to reject `char::is_control`.<br>2. Add `pub fn escape_control_chars(s: &str) -> String` (or `Cow<'_, str>`) in `manifest.rs` (re-exported in `lib.rs`) using `ch.is_control()` + `ch.escape_default()`.<br>3. Escape `value` in `MarketplaceError::InvalidIdentifier` display (`error.rs:9-15`).<br>4. Escape printed catalog/registry strings in `bins/crustcomp/src/cmd_marketplace.rs` (`Search`, `List`, `Install`, `Upgrade`, `Remove`, `MarketplaceCommands`). | Unit tests in `manifest.rs` (`\x1b`, `\x07`, `\u{9b}` rejected by `validate_identifier`; `escape_control_chars` escapes `\x1b[2J`, `\n`, `\u{9b}` while keeping `"Gempa ü 地震"` and quotes unchanged). CLI test in `cli_marketplace_plugin.rs` asserting `plugin search` emits no raw `0x1b` byte and prints `"Gempa ü 地震"` unchanged. `cargo test --workspace && cargo clippy -- -D warnings`. |
| **#49 (S2-redir)** | **S** | 1. Change `--proto-redir` arg from `"=http,https"` to `"=https"` in `build_curl_args` (`crates/crust-marketplace/src/source.rs:285`).<br>2. In `fetch_http_bytes_with_limit` (`source.rs:364-374`), append a short note when `curl` fails due to a disabled redirect protocol (`http:// -> http://` and `https:// -> http://` rejected). | Update `curl_args_harden_protocols_redirects_globbing_and_filesize` (`source.rs:564-576`) to assert `["--proto-redir", "=https"]`; add `/redirect-http` case to `fetch_http_bytes_rejects_oversized_and_unsafe_redirect_responses` (`source.rs:592-685`). `cargo test --workspace && cargo clippy -- -D warnings`. |

**Dependencies:**
- **#36, #41, #49 -> each other:** None. Only minor shared test-file touchpoints if tests are added to `bins/crustcomp/tests/cli_marketplace_plugin.rs` (#36 and #41).
- **#49 -> #40:** #49 explicitly isolates the non-controversial `--proto-redir =https` fix from `#40`. When `#40` is later designed, `build_curl_args` will only need to parameterize `--proto` (`=https` default vs. `=http,https` opt-in), keeping `--proto-redir =https` unchanged.
- **#41 -> #40 / #35:** Error messages formatted via `MarketplaceError::FetchFailed` (`source.rs:366-373`) or `InvalidIdentifier` (`error.rs:9-15`) benefit from `escape_control_chars` if remote URLs or catalog fields are echoed on `stderr`.

---

## 5. Primary Sources Cited

- **CrustComP repository files:**
  - `crates/crust-marketplace/src/store.rs:227-362, 392, 432-545`
  - `crates/crust-marketplace/src/manifest.rs:9-62`
  - `crates/crust-marketplace/src/error.rs:9-20, 203-210`
  - `crates/crust-marketplace/src/gate.rs:25-93`
  - `crates/crust-marketplace/src/source.rs:98-168, 225-295, 323-377, 564-685`
  - `crates/crust-marketplace/src/archive.rs:368`
  - `crates/crust-marketplace/Cargo.toml:1-19`
  - `bins/crustcomp/src/cmd_marketplace.rs:44-64, 143-247`
  - `bins/crustcomp/src/cmd_scaffold.rs:107-108`
  - `bins/crustcomp/src/main.rs:238-247`
  - `bins/crustcomp/tests/cli_marketplace_plugin.rs:96-171`
  - `docs/adr/0005-apache2-clean-room-linux-x86_64.md`
  - `docs/adr/0009-marketplace-plugin-distribution.md`
- **GitHub issues:**
  - `kroniz-utab/crustcomp#35`, `#36`, `#40`, `#41`, `#49`
- **Rust standard library documentation:**
  - `std::primitive::char` (`is_control`, `escape_default`, `escape_unicode`): https://doc.rust-lang.org/std/primitive.char.html
- **curl / libcurl documentation & local verification:**
  - `curl(1)` man page (`--proto`, `--proto-redir`), verified locally on `curl 8.18.0`: https://curl.se/docs/manpage.html
  - `CURLOPT_REDIR_PROTOCOLS_STR`: https://curl.se/libcurl/c/CURLOPT_REDIR_PROTOCOLS_STR.html
  - `libcurl-errors` (`CURLE_UNSUPPORTED_PROTOCOL` = 1): https://curl.se/libcurl/c/libcurl-errors.html
- **Package managers & Unix CLI references:**
  - `cargo install --help` (`rustc 1.100.0`)
  - Debian `apt(8)` and `apt-get(8)` man pages; `apt-team/apt` (`apt-private/private-install.cc`): https://salsa.debian.org/apt-team/apt/-/blob/main/apt-private/private-install.cc
  - npm `package-spec` and `npm-install` docs: https://docs.npmjs.com/cli/configuring-npm/package-json and https://docs.npmjs.com/cli/commands/npm-install
  - PyPA `pip install` docs and `pypa/pip` `constructors.py`: https://pip.pypa.io/en/stable/cli/pip_install/ and https://github.com/pypa/pip/blob/main/src/pip/_internal/req/constructors.py
  - `systemd` (`src/basic/escape.c`, `string-util.h`, `src/shared/logs-show.c`): https://github.com/systemd/systemd
  - Git `git-config(1)` (`core.quotePath`): https://git-scm.com/docs/git-config
- **SeisComP behavioral oracle (AGPL-3.0, inspected for behavior only):**
  - `/home/utabdev/seis-project/seiscomp/src/system/apps/seiscomp/seiscomp-control.py:617-752, 850-925`
  - `/home/utabdev/seis-project/seiscomp/src/system/apps/seiscomp/share/deps/debian/13/install-iloc.sh:6, 42`
  - `/home/utabdev/seis-project/seiscomp/src/system/apps/seiscomp/share/deps/rhel/10/install-iloc.sh:6, 42`
  - `/home/utabdev/seiscomp_work/seiscomp-6.9.2/src/system/apps/seiscomp/seiscomp-control.py:850-925`
