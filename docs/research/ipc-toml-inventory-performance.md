# IPC Frame Buffering, PEM Parsing, SDK TOML Parsing, and Inventory Merge/Lookup Performance

This research note grounds the design for CrustComP Issues [#44](https://github.com/kroniz-utab/crustcomp/issues/44), [#45](https://github.com/kroniz-utab/crustcomp/issues/45), and [#47](https://github.com/kroniz-utab/crustcomp/issues/47) (parent audit [#35](https://github.com/kroniz-utab/crustcomp/issues/35)) in the current codebase, pinned crate sources in `Cargo.lock`, Rust standard library guarantees, and SeisComP behavioral reference semantics (`docs/adr/0005-apache2-clean-room-linux-x86_64.md`).

Pinned dependency versions in `/home/utabdev/seis-project/crustcomp/Cargo.lock`:
- `rustls 0.23.46` (`Cargo.lock:801-803`)
- `rustls-pemfile 2.2.0` (`Cargo.lock:815-817`)
- `rustls-pki-types 1.16.0` (`Cargo.lock:824-826`)
- `serde 1.0.229` (`Cargo.lock:856-858`)
- `toml 0.8.23` (`Cargo.lock:1059-1061`, backed by `toml_edit 0.22.27` at `Cargo.lock:1080-1082`)
- Toolchain verified on host: `rustc 1.100.0`, `cargo 1.100.0`

---

## 1. Issue #44 (Q2 + Q9): `crust-ipc` Linear Frame Reads and PEM Parsing Cleanup

### 1.1 Current Behavior in `crust-ipc`

1. **Quadratic large-frame reads in `FrameConn::fill_partial` (`crates/crust-ipc/src/transport.rs:32-127`):**
   - `FrameConn<S>` stores `partial: Vec<u8>` (`transport.rs:36`) to retain partial frames across `WouldBlock`/`TimedOut` read errors.
   - `read_frame` (`transport.rs:74-98`) calls `self.fill_partial(4, eof_ok)?` to read the 4-byte big-endian length prefix, decodes `payload_len` via `Frame::payload_len_from_prefix(prefix)` (clearing `self.partial` on invalid prefix at `:84-86`, capped at `MAX_FRAME_PAYLOAD_LEN = 16 * 1024 * 1024` in `crates/crust-ipc/src/protocol.rs:36`), computes `total = 7 + payload_len`, calls `self.fill_partial(total, false)?`, takes `self.partial`, extracts `topic_id`/`flags`, and runs `payload.drain(..7)` (`transport.rs:92`, a single $O(N)$ `memmove`).
   - Inside `fill_partial(target, eof_ok)` (`transport.rs:102-127`), every iteration of `while self.partial.len() < target` runs:
     1. `let start = self.partial.len();` (`:104`)
     2. `self.partial.resize(target, 0);` (`:105`) — zero-fills all bytes in `[start..target]`.
     3. `self.stream.read(&mut self.partial[start..])` (`:106`).
     4. `self.partial.truncate(start + n);` (`:111`) — immediately discards the remaining zero-filled length (retaining capacity, resetting `len`).
   - When a frame of size $N$ (up to `16 MiB + 7`) arrives in chunks of size $C$ (e.g., 16 KiB TLS records or socket chunks, $k = N/C = 1024$ reads), `resize(target, 0)` zero-fills $\sum_{i=0}^{k-1} (N - iC) \approx \frac{N^2}{2C} \approx 8\text{ GiB}$ of memory per 16 MiB frame, making `fill_partial` $O(N^2 / C)$.
   - Exact EOF/error semantics currently enforced by `fill_partial` (`transport.rs:112-124`) and tested in `crates/crust-ipc/tests/transport_regressions.rs:63-237`:
     - `Ok(0)` when `start == 0 && eof_ok` -> `Ok(false)` (clean EOF at frame boundary).
     - `Ok(0)` otherwise -> `Err(IpcError::Io(ErrorKind::UnexpectedEof))` (truncated frame).
     - `Err(e)` with `ErrorKind::Interrupted` -> retry loop without failing.
     - `Err(e)` with `ErrorKind::UnexpectedEof` when `start == 0 && eof_ok` -> `Ok(false)` (handles `rustls` reporting TCP close without TLS `close_notify` at a frame boundary; `transport_regressions.rs:186-211`).
     - Any other `Err(e)` (including `WouldBlock`/`TimedOut`, mid-frame `UnexpectedEof`, etc.) -> `Err(IpcError::Io(e))`, preserving already-read bytes so a subsequent `recv_frame`/`try_recv_frame` resumes seamlessly.

2. **Redundant and unmaintained PEM dependencies (`crates/crust-ipc/Cargo.toml:10-12`, `transport.rs:12,548-572`):**
   - `crates/crust-ipc/Cargo.toml:10-12` declares:
     - `rustls = { version = "0.23", default-features = false, features = ["ring", "std", "tls12"] }`
     - `rustls-pemfile = "2"`
     - `rustls-pki-types = "1"`
   - `crates/crust-ipc/src/transport.rs:12` already imports `CertificateDer`, `PrivateKeyDer`, and `ServerName` through `rustls::pki_types::*` (not via `rustls_pki_types::`), so the direct `rustls-pki-types` dependency in `Cargo.toml:12` is completely unused.
   - `parse_certs_pem` (`transport.rs:548-561`) wraps `cert_pem: &[u8]` in `BufReader::new` and calls `rustls_pemfile::certs(&mut cert_reader)`, returning `IpcError::TlsConfig("{label} certificate PEM contained no certificates")` if empty.
   - `parse_private_key_pem` (`transport.rs:563-572`) wraps `key_pem: &[u8]` in `BufReader::new` and calls `rustls_pemfile::private_key(&mut key_reader)`, mapping `Ok(None)` to `IpcError::TlsConfig("{label} private key PEM contained no private key")`.
   - Verified via repo-wide search: no other crate in the workspace depends on `rustls-pemfile` or `rustls-pki-types`. The four PEM-consuming public helpers in `crust-ipc` are all in `crates/crust-ipc/src/transport.rs`: `tls_server_config_from_pem` (`:587`), `tls_server_config_mtls` (`:606`), `tls_client_config_from_ca_pem` (`:634`), and `tls_client_config_mtls` (`:649`).

### 1.2 Primary Sources and API Analysis

1. **Why `Vec::resize` once + `filled` index is the canonical safe-Rust pattern (vs. `read_exact`, `read_buf`, `Vec::set_len`):**
   - **`Vec::resize(new_len, 0)`** (`https://doc.rust-lang.org/std/vec/struct.Vec.html#method.resize`): Extends the vector from `len` to `new_len` by cloning `0u8` once. Doing this once per frame reduces zero-fill work from $O(N^2 / C)$ to a single $O(N)$ `memset` (~0.5–1 ms for 16 MiB).
   - **Why `Vec::set_len` + uninitialized slice is unsound (`https://doc.rust-lang.org/std/vec/struct.Vec.html#method.set_len`):** Passing `&mut [u8]` over uninitialized spare capacity to an arbitrary `S: std::io::Read` violates Rust's validity invariants (undefined behavior), because safe `Read` implementations are permitted to inspect the passed slice before writing.
   - **Why `std::io::Read::read_exact` cannot be used (`https://doc.rust-lang.org/std/io/trait.Read.html#method.read_exact`):** If `read_exact` encounters `WouldBlock`/`TimedOut` mid-frame, it returns the error without reporting how many bytes were already read into the slice, breaking `FrameConn`'s timeout resumption guarantee (`transport_regressions.rs:63-179`). It also conflates clean frame-boundary EOF (`Ok(0)` at `start == 0`) with mid-frame `UnexpectedEof` and does not preserve `rustls`'s frame-boundary `UnexpectedEof -> Ok(None)` handling.
   - **Why `std::io::Read::read_buf` (`BorrowedBuf` / `BorrowedCursor`) is not used (`https://doc.rust-lang.org/std/io/trait.Read.html#method.read_buf`):** `Read::read_buf` remains nightly-only (`#![feature(read_buf)]`, tracking issue `rust-lang/rust#78485`) and is unavailable on stable `rustc 1.100.0` (and `rustls 0.23.46` gates its own `read_buf` support behind an optional feature in `rustls-0.23.46/Cargo.toml:84-87`).

2. **`rustls-pemfile` deprecation and `rustls::pki_types::pem::PemObject` migration:**
   - **Advisory & upstream status:** `rustls-pemfile` is marked unmaintained under **RUSTSEC-2025-0134** (`https://rustsec.org/advisories/RUSTSEC-2025-0134.html`; reported 2025-11-28, issued 2025-12-05, repo archived August 2025). Its own `README.md` (`rustls-pemfile-2.2.0/README.md:11-33`) states that PEM parsing was folded into `rustls-pki-types` (`>= 1.9.0`; `rustls-pemfile 2.2.0` is just a thin wrapper over `rustls_pki_types::pem` in `rustls-pemfile-2.2.0/src/pemfile.rs:56-83`) and directs callers to `PemObject`.
   - **Re-export in `rustls 0.23.46`:** `rustls` re-exports `rustls_pki_types::*` as `rustls::pki_types` (`rustls-0.23.46/src/lib.rs:677-680`) and pulls in `rustls-pki-types` with `features = ["alloc"]` (`rustls-0.23.46/Cargo.toml:150-153`) plus `std` via `rustls`'s `std` feature (`Cargo.toml:92-96`).
   - **Pinned `PemObject` API (`rustls-pki-types-1.16.0/src/pem.rs:16-31,145-219`, `src/lib.rs:171-180,686-688`):**
     - `CertificateDer::pem_slice_iter(cert_pem)` returns `SliceIter<'_, CertificateDer<'static>>` yielding `Result<CertificateDer<'static>, pem::Error>` for every `-----BEGIN CERTIFICATE-----` block, skipping unrecognized section kinds (`pem.rs:210-213,310-315`) and eliminating `BufReader` line-copy overhead.
     - `PrivateKeyDer::from_pem_slice(key_pem)` returns `Result<PrivateKeyDer<'static>, pem::Error>`, matching the first `RSA PRIVATE KEY` (PKCS#1), `EC PRIVATE KEY` (SEC1), or `PRIVATE KEY` (PKCS#8) section (`src/lib.rs:171-180`), using constant-time base64 decoding for secret sections (`pem.rs:319-324,437-444`), and returning `Err(pem::Error::NoItemsFound)` if no key section exists (`pem.rs:21-25`).

### 1.3 Recommended Fix, Edge Cases, and Issue Brief Notes

- **Refinement to #44's `fill_partial` brief:** The brief suggests `fill_partial` resizes once and truncates on error/EOF paths. Notice a subtle distinction:
  - If `filled` is only a local variable inside `fill_partial` and `fill_partial` executes `self.partial.truncate(filled)` on every error return, a slow connection that hits `WouldBlock`/`TimedOut` 100 times while reading a 16 MiB frame would re-zero `[filled..target]` 100 times.
  - Instead, store `partial_filled: usize` directly on `FrameConn<S>` (initialized to `0` in `FrameConn::new`).
  - Algorithm for `fill_partial(&mut self, target: usize, eof_ok: bool) -> Result<bool, IpcError>`:
    1. If `self.partial.len() < target`, call `self.partial.resize(target, 0)` once.
    2. Loop `while self.partial_filled < target`:
       - Call `self.stream.read(&mut self.partial[self.partial_filled..target])`.
       - `Ok(0)`: if `self.partial_filled == 0 && eof_ok`, reset `self.partial.clear()` (and `self.partial_filled = 0`) and return `Ok(false)`; otherwise `self.partial.truncate(self.partial_filled)` and return `Err(IpcError::Io(ErrorKind::UnexpectedEof.into()))`.
       - `Ok(n)`: `self.partial_filled += n;`
       - `Err(err) if err.kind() == ErrorKind::Interrupted`: `continue;`
       - `Err(err) if self.partial_filled == 0 && eof_ok && err.kind() == ErrorKind::UnexpectedEof`: reset `self.partial.clear()` and return `Ok(false)`.
       - `Err(err)`: for retriable timeouts (`WouldBlock`/`TimedOut`), leave `self.partial` at `target` length so the next `read_frame` call resumes without re-zeroing; on fatal errors (or if keeping the invariant `partial.len() == partial_filled` on any error is preferred, wait—if `WouldBlock` leaves `partial.len() == target`, `read_frame` **must** check `self.partial_filled` rather than `self.partial.len()`, which `fill_partial` already does via `while self.partial_filled < target`, and `read_frame`'s `inspect_err` + final `std::mem::take` must both reset `self.partial_filled = 0`!). On `Ok(true)`, `std::mem::take(&mut self.partial)` + `self.partial_filled = 0` yields the exact `target`-byte `Vec<u8>`.
  - Edge cases:
    - Invalid prefix length in `read_frame` (`transport.rs:84-86`): reset both `self.partial.clear()` and `self.partial_filled = 0`.
    - Clean EOF (`Ok(false)`): `self.partial_filled == 0`, `self.partial.clear()`.
    - Non-fatal `WouldBlock` after reading 2 of 4 prefix bytes (`fill_partial(4, true)`), then resumed: second call calls `fill_partial(4, true)` with `partial_filled == 2`, reads remaining 2 bytes, then `fill_partial(total, false)` reads body.
    - Frame-boundary `UnexpectedEof` over `rustls` (`start == 0 && eof_ok`): returns `Ok(false)` identically to today.
- **PEM parsing replacement (`transport.rs:548-572`):**
  - Replace `rustls_pemfile::certs` with `CertificateDer::pem_slice_iter(cert_pem).collect::<Result<Vec<_>, _>>()` (still rejecting `certs.is_empty()` with the same `IpcError::TlsConfig` message).
  - Replace `rustls_pemfile::private_key` with `PrivateKeyDer::from_pem_slice(key_pem)`, explicitly mapping `Err(rustls::pki_types::pem::Error::NoItemsFound)` to `IpcError::TlsConfig(format!("{label} private key PEM contained no private key"))` and all other `pem::Error` variants (`IllegalSectionStart`, `MissingSectionEnd`, `Base64Decode`, `SectionTooLarge`) to `IpcError::TlsConfig(format!("failed to parse {label} private key PEM: {err}"))`.
  - Remove `BufReader` import if unused elsewhere in `transport.rs` (verify at edit time; `BufReader` is currently only used at `transport.rs:549,564`).
  - Note on `cargo tree -p crust-ipc`: removing `rustls-pemfile` and `rustls-pki-types` from `crates/crust-ipc/Cargo.toml` removes `rustls-pemfile` from the entire dependency tree and removes `rustls-pki-types` as a direct dependency of `crust-ipc` (it remains a transitive dependency of `rustls 0.23.46`, matching #44's criterion *"neither `rustls-pemfile` nor a direct `rustls-pki-types` dependency"*).
- **Tests & benchmark:**
  - Keep all existing tests in `crates/crust-ipc/tests/transport_regressions.rs` and `crates/crust-ipc/src/lib.rs` (mTLS, TLS loopback, mid-frame timeouts, `UnexpectedEof` at boundary vs mid-frame).
  - Add unit tests for PEM error cases (empty cert PEM, garbage/missing `END` marker, key PEM containing only a `CERTIFICATE` -> `NoItemsFound`, PKCS#1 / PKCS#8 / SEC1 keys).
  - Add a chunked-reader regression test (mock `Read` yielding 16 KiB per `read()` for a `16 MiB` frame, plus a multi-timeout `WouldBlock` 16 MiB test) verifying linear-time completion (e.g., `< 50 ms` release, well under `200 ms` debug) and exact payload roundtrip.

---

## 2. Issue #45 (Q8): Replace `TomlScanner` in `crust-plugin-sdk/src/event.rs` with `toml` + `serde`

### 2.1 Current Behavior in `crust-plugin-sdk`

1. **Dependencies (`crates/crust-plugin-sdk/Cargo.toml:1-18`):**
   - `serde = { workspace = true }` (`1.0.229`) is already present (`Cargo.toml:12`), but `toml = { workspace = true }` (`0.8.23`) is missing from `crates/crust-plugin-sdk/Cargo.toml` (whereas root `Cargo.toml:25` defines `toml = "0.8"` and `crust-inventory`, `crust-config`, `crust-marketplace`, and `crustcomp` already use it).
2. **Hand-written scanner (`crates/crust-plugin-sdk/src/event.rs:133-766`, 634 lines):**
   - Private intermediate types (`ProviderManifestEntry` at `:133-139`, `TomlVal` at `:141-147`, `TomlSection` at `:149-154`) and `TomlScanner<'a>` (`:156-613`).
   - **Quadratic behavior:** `parse_single_line_string` (`:307`), `parse_multiline_basic_string` (`:386`), and `parse_multiline_literal_string` (`:439`) each call `std::str::from_utf8(&self.bytes[self.pos..])` on every non-ASCII/ordinary character inside a `while` loop, re-validating UTF-8 over the entire remaining slice on every byte/codepoint ($O(L^2)$ on long strings).
   - **Three private parse entry points (`event.rs:650-766`):**
     - `parse_enabled_plugins_toml(raw: &str) -> Result<BTreeSet<String>, String>` (`:650-680`): reads top-level `plugins = [...]` string array into `BTreeSet<String>`, ignoring `[other_section]` tables.
     - `parse_installed_registry_toml(raw: &str) -> Result<Vec<ProviderManifestEntry>, String>` (`:682-736`): supports both `[[plugins]]` array-of-tables and top-level `plugins = [{ ... }, ...]` inline tables, extracting optional `name`, `version`, `ipc_proto`, `provides` while ignoring unknown keys (e.g., `extra_list = [1, 2, 3]`) and unrelated tables (e.g., `[metadata]`).
     - `parse_plugin_manifest_toml(raw: &str) -> Result<ProviderManifestEntry, String>` (`:738-766`): extracts top-level `name`, `version`, `ipc_proto`, `provides`, ignoring unknown top-level keys (`description`, `notes`, `a."b]c"`) and subsections (`[dependencies]`, `["weird]section"]`, `[plugins."nested]key"]`).
   - **Public API (`event.rs:75-131, 774-872`):**
     - `discover_event_store_providers(root: &CrustRoot) -> Result<Vec<EventStoreProvider>, PluginSdkError>` (`:774-872`) is the ONLY caller of the three private parsers (`:780`, `:798`, `:825`). If `manifest.name.is_empty()`, it falls back to the directory name (`:831-833`).
     - `is_valid_quakeml_event_type` (`:75-78`) and `expand_event_types` (`:81-106`) are unrelated validation helpers and stay unchanged.
   - **Existing tests (`event.rs:2570-2757`):**
     - `toml_discovery_parsers_handle_multiline_comments_inline_tables_and_errors` (`:2570-2661`) tests behavior of all three `parse_*` functions (valid cases + 4 error cases at `:2657-2660`).
     - `toml_scanner_supports_multiline_strings_unicode_escapes_and_quoted_headers` (`:2663-2757`) tests `parse_plugin_manifest_toml`, `parse_installed_registry_toml`, UTF-8 BOM (`:2751-2756`), 6 error cases (`:2744-2749`), and directly instantiates `TomlScanner::new` (`:2689-2725`).

### 2.2 `toml 0.8.23` + `serde 1.0.229` Semantics and Issue Brief Discrepancy

1. **Critical finding on `#[serde(deny_unknown_fields)]`:**
   - The Serde container attribute `#[serde(deny_unknown_fields)]` (`https://serde.rs/container-attrs.html#deny_unknown_fields`) rejects any input key not declared on the Rust struct.
   - **It MUST NOT be used on these three structs.** Real-world `installed.toml` (`InstalledRegistry` / `InstalledPluginRecord` in `crates/crust-marketplace/src/manifest.rs:266-306`) and `plugin.toml` (`PluginManifest` in `manifest.rs:166-193`) contain many additional fields (`entrypoint`, `crustcomp_api`, `os`, `arch`, `dependencies`, `consumes`, `sha256`, `source_archive`, `marketplace`, `description`), and existing tests in `event.rs:2571-2756` explicitly require unknown keys and unrelated sections to be ignored:
     - `[other_section]\nplugins = ["ignored"]` in `enabled.toml` (`event.rs:2571-2579`).
     - `extra_list = [1, 2, 3]` inside `[[plugins]]` and `[metadata]` at top level in `installed.toml` (`event.rs:2614-2635`).
     - `description`, `notes`, `[dependencies]`, `["weird]section"]`, `[plugins."nested]key"]`, `a."b]c"` in `plugin.toml` (`event.rs:2637-2756`).
2. **Reproducing all rejections of the old scanner with `#[derive(Deserialize)]` (without `deny_unknown_fields`):**
   - `toml::from_str` (`toml-0.8.23/src/de.rs:41-46`, delegating to `toml_edit 0.22.27`) enforces full TOML 1.0 syntax and Serde type checks on every declared field. Every invalid case tested against the old scanner (`event.rs:2657-2660, 2744-2749`) is rejected identically:
     - `plugins = ["unclosed"` -> TOML syntax error (unclosed array).
     - `[[plugins]\nname = "bad"` -> TOML syntax error (unterminated header).
     - `name "missing-equals"` -> TOML syntax error (expected `=`).
     - `provides = "not-an-array"` -> Serde type error (`invalid type: string, expected a sequence`).
     - `name = "bad\uD800"` -> TOML syntax error (lone UTF-16 surrogate).
     - `name = "bad\uZZZZ"` -> TOML syntax error (invalid hex in `\u`).
     - `name = "bad\q"` -> TOML syntax error (unknown escape).
     - `description = """too many""""""` / `'''too many''''''` -> TOML syntax error.
     - `"""multiline""" = "bad"` -> TOML syntax error (multiline string cannot be a key).
   - **UTF-8 BOM handling:** Verified directly in `toml_edit-0.22.27/src/parser/document.rs:36-37`: the parser starts with `opt(b"\xEF\xBB\xBF")`, so `toml::from_str` accepts leading `\u{feff}` natively without manual stripping (`event.rs:2751-2756` passes as-is).
   - **Optional fields:** Using `#[serde(default)]` on every field of `EnabledPluginsFile`, `InstalledRegistryFile`, and `ProviderManifestEntry` handles empty files and partial entries (such as `{ name = "other", provides = ["fdsnws"] }` at `event.rs:2602` or BOM manifests omitting `version`/`ipc_proto` at `event.rs:2751-2753`) cleanly.

### 2.3 Recommended Fix, Edge Cases, and Tests

- **Serde structs (~25 lines replacing ~630 lines):**
  ```rust
  #[derive(Debug, Default, Deserialize)]
  struct EnabledPluginsFile {
      #[serde(default)]
      plugins: Vec<String>,
  }

  #[derive(Debug, Default, Deserialize)]
  struct InstalledRegistryFile {
      #[serde(default)]
      plugins: Vec<ProviderManifestEntry>,
  }

  #[derive(Debug, Default, Deserialize)]
  struct ProviderManifestEntry {
      #[serde(default)]
      name: String,
      #[serde(default)]
      version: String,
      #[serde(default)]
      ipc_proto: String,
      #[serde(default)]
      provides: Vec<String>,
  }
  ```
  - `parse_enabled_plugins_toml`: `toml::from_str::<EnabledPluginsFile>(raw)` -> `into_iter().collect::<BTreeSet<String>>()`.
  - `parse_installed_registry_toml`: `toml::from_str::<InstalledRegistryFile>(raw)` -> `parsed.plugins`.
  - `parse_plugin_manifest_toml`: `toml::from_str::<ProviderManifestEntry>(raw)`.
  - Note on `EnabledPlugins`: `bins/crustcomp/src/cmd_supervisor.rs:119-122` already defines the identical `EnabledPlugins { #[serde(default)] plugins: Vec<String> }`, and `crates/crust-marketplace/src/manifest.rs:301-306` defines `InstalledRegistry { #[serde(default)] plugins: Vec<InstalledPluginRecord> }`. Keeping lightweight `#[serde(default)]` structs inside `crust-plugin-sdk` avoids pulling `crust-marketplace` as a dependency and preserves tolerance for partial test/plugin manifests.
- **Edge cases to verify:**
  - Empty / whitespace-only / comment-only TOML files -> `Ok(empty)` (`#[serde(default)]`).
  - `plugins` in `enabled.toml` containing duplicate plugin names -> `BTreeSet` deduplicates.
  - TOML 1.0 duplicate keys (e.g., `plugins = ["a"]\nplugins = ["b"]` in one table) -> now properly rejected by `toml::from_str` (valid TOML never has duplicate keys).
  - Non-string elements in `provides = [123]` or `plugins = [123]`, or non-string `name = 123` -> rejected with Serde type error.
  - Quoted keys/headers (`[["plugins"]]`, `["weird]section"]`), inline tables (`plugins = [{ ... }]`), multiline strings (`"""..."""`, `'''...'''`), `\uXXXX`/`\UXXXXXXXX` escapes, UTF-8 BOM `\u{feff}` -> all handled natively by `toml 0.8.23` in $O(L)$ time.
- **Tests:**
  - Delete `TomlVal`, `TomlSection`, `TomlScanner`, `extract_string`, `extract_string_array`, `apply_manifest_field`, and the internal `TomlScanner::new` block at `event.rs:2689-2726`.
  - Retain `toml_discovery_parsers_handle_multiline_comments_inline_tables_and_errors` (`:2570-2661`) and the `parse_plugin_manifest_toml` / `parse_installed_registry_toml` / BOM / invalid-input assertions from `:2663-2757`, plus add explicit type-mismatch tests (`plugins = "bad"`, `plugins = [123]`, `name = 42`, `provides = [1]`).

---

## 3. Issue #47 (Q10 + Linear Lookup): Hashed Indexes for Inventory Merge and Station Lookup

### 3.1 Current Behavior in `crust-inventory`

1. **Inventory merge (`crates/crust-inventory/src/model.rs:33-119`, `store.rs:502-507`):**
   - `InventorySnapshot::merge_from(&mut self, other: InventorySnapshot)` (`model.rs:33-54`):
     - For each `incoming_net` in `other.networks`, linearly scans `self.networks.iter_mut().find(|net| net.code == incoming_net.code)` (`:35-38`).
     - On match: fills `description`, `start`, `end` **only when `existing_net.<field>.is_none()`** (`:40-48`), then calls `merge_stations(&mut existing_net.stations, incoming_net.stations)` (`:49`).
     - On miss: pushes `incoming_net` to `self.networks` (`:51`), preserving first-seen order.
   - `merge_stations(target: &mut Vec<Station>, incoming: Vec<Station>)` (`model.rs:94-119`):
     - For each `sta` in `incoming`, linearly scans `target.iter_mut().find(|s| s.network == sta.network && s.code == sta.code && s.start == sta.start)` (`:96-98`).
     - On match: sets `existing.site_name = sta.site_name` **only if `existing.site_name.is_empty() && !sta.site_name.is_empty()`** (`:100-102`), sets `existing.end = sta.end` **only if `existing.end.is_none()`** (`:103-105`), and leaves `latitude`, `longitude`, `elevation` unchanged. Then for each `ch` in `sta.channels`, linearly scans `existing.channels.iter().any(|c| c.location == ch.location && c.code == ch.code && c.start == ch.start)` (`:107-110`) and pushes `ch` if absent (`:112`), ignoring duplicates without overwriting existing channel fields.
     - On miss: pushes `sta` to `target` (`:116`).
   - `InventorySnapshot::normalize(&mut self)` (`model.rs:57-91`):
     - Drains `self.networks` into `BTreeMap<String, Network>` keyed by `net.code`, calling `merge_stations` (`:71`) when two `Network`s share the same `code` (inheriting `merge_stations`'s $O(N \cdot M)$ scan). Then sorts `net.stations` by `(&a.network, &a.code, &a.start)` (`:81-83`) and `sta.channels` by `(&a.location, &a.code, &a.start)` (`:85-87`).
     - *Note:* When `self.networks` has a single `Network` for a given `code`, `normalize()` does not call `merge_stations`, so intra-network duplicate stations/channels are only deduplicated across `merge_from` calls or colliding `Network` entries.
   - `compile_snapshot_from_dir` (`crates/crust-inventory/src/store.rs:502-507`): loops over all sorted inventory files and calls `combined.merge_from(parsed)` on each file, then `combined.normalize()`.
   - *Adjacent sibling in same crate:* `ResponseInventorySnapshot::merge_from` (`crates/crust-inventory/src/response.rs:600-610`) also linearly scans `self.networks`, though `ResponseInventorySnapshot::normalize` (`response.rs:615-687`) already uses `BTreeMap`s at all three levels (`by_net`, `by_sta`, `by_ch`).

2. **Station lookup (`crates/crust-inventory/src/store.rs:170-195, 316-331`):**
   - `MmapInventory::find_station(&self, network: &str, station: &str)` (`store.rs:170-179`) and `DirectInventory::find_station(&self, network: &str, station: &str)` (`store.rs:316-325`) both linearly scan `networks` matching `net.code == network`, then linearly scan every `sta` in matching networks where `sta.code == station`, passing the iterator to `find_preferred_station` (`store.rs:188-195`):
     - `max_by(|a, b| (a.end.is_none(), a.start, a.end).cmp(&(b.end.is_none(), b.start, b.end)))`
     - Prefers open-ended epochs (`end.is_none() == true` > `false`), then latest `start`, then latest `end`. Because `Iterator::max_by` returns the **last** maximum on `Ordering::Equal`, if two entries tie on `(end.is_none(), start, end)`, the later one in slice order wins (`store.rs:897-961`).
   - `channels_for_station` (`store.rs:181-185, 327-331`) delegates directly to `find_station(network, station)`.
   - *Adjacent sibling:* `MmapResponseInventory::find_station` (`response.rs:945-960`) and `DirectResponseInventory::find_station` (`response.rs:1052-1067`) use the exact same linear scan.

### 3.2 SeisComP Behavioral Oracle (`scinv merge`, `scinv check`, and `Inventory` Lookup)

*(Note: `/home/utabdev/seis-project/seiscomp` is the build wrapper repo `SeisComP/seiscomp`; its `doc/base/concepts/inventory.rst:48-74,132-191` documents the `scinv` two-stage pool merge workflow, while the C++ implementation lives in the sibling upstream repositories `SeisComP/main` and `SeisComP/common`, per `docs/research/seiscomp-architecture.md:13-20`. Described strictly as behavioral specification per ADR `0005`.)*

1. **Identity keys in SeisComP DataModel (`SeisComP/common/libs/seiscomp/datamodel/`):**
   - `NetworkIndex` (`network.h:47-75`): `(code, start)` — **two-part key** including `start` time.
   - `StationIndex` (`station.h` / `station.cpp:62-104`): `(code, start)` relative to parent `Network`.
   - `SensorLocationIndex` (`sensorlocation.h:48-76`): `(code, start)` relative to parent `Station`.
   - `StreamIndex` (`stream.h:48-72`): `(code, start)` relative to parent `SensorLocation`.

2. **How `scinv merge` merges and resolves conflicts (`SeisComP/main/apps/tools/inventory/scinv/merge.cpp`):**
   - `Merge::merge` (`merge.cpp:294-378`) traverses `Network -> Station -> SensorLocation -> Stream` (`:307-310, 330-368, 409-449, 490-531, 572-669`).
   - At each level, it looks up an existing child by its `*Index` (`_inv->network(net->index())` at `:335`, `net->station(sta->index())` at `:411`, `sta->sensorLocation(loc->index())` at `:492`, `loc->stream(stream->index())` at `:574`). Notably, in `SeisComP/common/libs/seiscomp/datamodel/inventory.cpp:1905-1913`, `Inventory::network(const NetworkIndex&)` itself is a linear scan over `_networks`.
   - **Conflict resolution:** When an existing object matches the same `*Index` and `!existing->equal(*incoming)`, `scinv merge` logs a `LogHandler::Conflict` diagnostic (`merge.cpp:344-349, 420-425, 501-507, 609-615`) and **overwrites** the existing object's attributes with the incoming values (`:353`, `:429`, `:511`, `:618`), except for `Stream` datalogger/sensor references which are reconciled via `compareDatalogger` / `compareSensor` (`:590-604, 1186-1299`, preferring non-empty/defined references).
   - **Overlapping epochs with distinct `start` times:** `scinv merge` does **not** coalesce or reject distinct `start` epochs during merge; overlap detection is performed separately by `scinv check` (`check.cpp:114, 141, 205`), which tests `OpenTimeWindow::overlaps` (`inv.cpp:57-86`: two epochs overlap if both are open-ended or `start1 < end2 && start2 < end1`).

3. **How SeisComP looks up stations (`SeisComP/common`):**
   - `DataModel::getStation(inventory, networkCode, stationCode, time, error)` (`datamodel/utils.cpp:129-194`) and `Client::Inventory::getAllStations(stationList, t)` (`client/inventory.cpp:610-650`) scan networks linearly by `code` and time-window containment (`start <= t` and `end` unset or `end >= t`), then scan stations linearly by `code` and time-window containment, returning the first matching epoch.

4. **Comparison with CrustComP semantics (must preserve CrustComP behavior):**

| Aspect | SeisComP (`scinv` / `DataModel`) | CrustComP (`crust-inventory`) | Must Preserve in #47 |
| :--- | :--- | :--- | :--- |
| Network key | `(code, start)` | `net.code` (`model.rs:38,58`) | Keep `net.code` |
| Station key | `(code, start)` within `Network` | `(sta.network, sta.code, sta.start)` (`model.rs:98`) | Keep `(sta.network, sta.code, sta.start)` |
| Channel key | `(loc.code, loc.start)` + `(stream.code, stream.start)` | `(ch.location, ch.code, ch.start)` (`model.rs:110`) | Keep `(ch.location, ch.code, ch.start)` |
| Same-key conflict | Overwrites existing with incoming (logs Conflict) | **First-seen wins**: fills `None`/empty `site_name`/`end` only; skips duplicate `Channel`s | Keep **first-seen wins** |
| Overlapping epochs (`start` differs) | Both kept in merge; `scinv check` flags overlaps | Both kept in `stations`; `find_station` selects preferred epoch | Keep both epochs |
| Station lookup | `getStation(..., t)` first epoch containing timestamp `t` | `find_station(net, sta)` max by `(end.is_none(), start, end)` (`store.rs:194`) | Keep `find_preferred_station` order + last-tie rule |

### 3.3 Recommended Algorithm, Edge Cases, and Issue Brief Notes

1. **Critical scaling trap in `compile_snapshot_from_dir` (`store.rs:502-507`):**
   - Issue #47 says *"keep a `HashMap` keyed by `(network, code, start)` during the merge, so a merge is linear"*.
   - **Important trap:** `compile_snapshot_from_dir` parses $F$ files (for example, 5,000 per-station XML files under one network `"IU"`) and calls `combined.merge_from(parsed)` inside a loop (`store.rs:503-506`). If `merge_from(&mut self, other)` builds a fresh `HashMap` from `self` on every call, merging $F$ single-station files into `combined` still rebuilds a map of size $1, 2, \dots, F$ and remains $O(F^2)$!
   - **Recommended two-part design:**
     1. **For `InventorySnapshot::merge_from(&mut self, other)` (and `merge_stations`):** Build side-indexes over `self`:
        - `net_idx: HashMap<String, usize>` mapping `net.code -> index in self.networks`.
        - Inside `merge_stations(target, incoming)`: build `sta_idx: HashMap<(String, String, Option<String>), usize>` mapping `(sta.network, sta.code, sta.start) -> index in target`, and lazily build (only for stations that actually collide!) `ch_seen: HashMap<usize, HashSet<(String, String, Option<String>)>>` keyed by `sta_vec_idx` (so uncollided stations allocate zero channel `HashSet`s!).
        - Crucially, whenever a new `Network`, `Station`, or `Channel` is pushed onto its `Vec`, **insert its key into the index map as well**. That preserves exact **first-seen insertion order** (unlike draining into a `HashMap` and calling `into_values()`, which scrambles order!) AND matches current behavior even if `other` contains internal duplicates.
        - Because `InventorySnapshot::normalize()` calls `merge_stations` (`model.rs:71`), `normalize()` also becomes linear in colliding stations/channels automatically.
     2. **For `compile_snapshot_from_dir` (`store.rs:502-507`):** Introduce a crate-private `InventoryMergeAccumulator` (or `InventorySnapshot::merge_all(iter)` / stateful `MergeIndex`) that keeps a **single persistent** `net_idx`, `sta_idx` (per `net_vec_idx`), and lazy `ch_seen` across all $F$ files, making the entire directory merge strictly $O(F + S + C)$.

2. **Station lookup index in `MmapInventory` and `DirectInventory` (`store.rs:56-59, 170-195, 242-244, 316-331`):**
   - **Why not `HashMap<(String, String), (usize, usize)>`:** In Rust, `HashMap<(String, String), V>::get` cannot look up `(&str, &str)` without a custom `Borrow` wrapper, forcing two `String` allocations per `find_station` query.
   - **Recommended index (`O(1)` average, zero per-query allocation, zero `rkyv` format change):**
     - Store a nested `station_index: HashMap<String, HashMap<String, (usize, usize)>>` (mapping `net.code -> sta.code -> (net_idx, sta_idx)` of the winning epoch) on both `MmapInventory` and `DirectInventory`, built once in a shared helper `build_station_index(...)` at `MmapInventory::open`, `DirectInventory::load_dir`, and `DirectInventory::from_snapshot`.
     - Alternative considered: `binary_search` on normalized snapshots (`O(log n)` with zero extra RAM). However, `model.rs:82` sorts `net.stations` by `(sta.network, sta.code, sta.start)` whereas `find_station` matches `net.code` and `sta.code` (`store.rs:175-177`); if an `InventorySnapshot` is unnormalized (e.g., an existing cache or malformed `sta.network != net.code`), `binary_search` would fail or require a fallback. `HashMap<String, HashMap<String, (usize, usize)>>` is $O(1)$, handles arbitrary/unnormalized snapshots identically to the linear scan, and costs only ~1 `String` per network + 1 `String` + 16 B per unique station (~<1 MB for 10,000 stations), built during `open()` right after `rkyv::access` (`bytecheck`) has already paged the archive.
     - **Exact tie-breaking parity:** When inserting `(net_idx, sta_idx)` into `station_index`, update the slot whenever the existing entry is absent OR `preferred_key(candidate) >= preferred_key(current)` (using `>=`, i.e. `Ordering::Greater | Ordering::Equal`, matching `Iterator::max_by` returning the *last* maximum element on ties!).
   - **Out-of-scope note (`response.rs`):** Documented as an optional follow-up if desired: `ResponseInventorySnapshot::merge_from` and `MmapResponseInventory`/`DirectResponseInventory::find_station` in `crates/crust-inventory/src/response.rs` exhibit the same linear pattern, but #47 scopes `InventorySnapshot`, `MmapInventory`, and `DirectInventory`.

3. **Edge cases & benchmarks:**
   - Unnormalized snapshots with duplicate `Network` entries for the same `code`, duplicate `Station` epochs with identical `(network, code, start)`, duplicate `Channel`s, ties on `(end.is_none(), start, end)`, `sta.network != net.code`, empty snapshots.
   - **Benchmark approach:** Criterion or `std::time::Instant` microbenchmark / `#[ignore]` stress test:
     - Merge: 2,000–5,000 stations across 500–2,000 single-station `InventorySnapshot`s (and 2 large 5,000-station snapshots with 50% overlap) comparing before/after wall time.
     - Lookup: 10,000 stations across 50 networks, 100,000 `find_station` queries (hit + miss).

---

## 4. Per-Issue Fix Plans and Dependencies

### Dependencies Across Issues
- **#44, #45, and #47 are mutually independent** (different crates: `crust-ipc`, `crust-plugin-sdk`, `crust-inventory`) and can be implemented in parallel in any order.
- Within `#47`, `InventoryMergeIndex` / `merge_from` (`model.rs`) and `compile_snapshot_from_dir` (`store.rs`) are coupled, while the `find_station` index (`store.rs`) can be done in the same PR.

### Issue #44 Fix Plan (Size: **S**)
1. **Refactor `FrameConn` buffering (`crates/crust-ipc/src/transport.rs`):**
   - Add `partial_filled: usize` to `FrameConn<S>` (`:32-37`), initialized to `0` in `FrameConn::new` (`:41-46`).
   - Update `read_frame` (`:74-98`) to reset `self.partial_filled = 0` on `payload_len_from_prefix` error (`:85`) and after `std::mem::take(&mut self.partial)` (`:89`).
   - Update `fill_partial` (`:102-127`) to resize `self.partial` once (`if self.partial.len() < target { self.partial.resize(target, 0); }`), read into `&mut self.partial[self.partial_filled..target]`, advance `self.partial_filled`, and preserve exact `Ok(0)` / `Interrupted` / frame-boundary `UnexpectedEof` semantics (truncating on truncated-EOF / fatal errors).
2. **Replace PEM parser (`crates/crust-ipc/Cargo.toml`, `crates/crust-ipc/src/transport.rs`):**
   - Remove `rustls-pemfile` and `rustls-pki-types` from `crates/crust-ipc/Cargo.toml:11-12`.
   - Import `rustls::pki_types::pem::{Error as PemError, PemObject}` in `transport.rs:12` and remove unused `BufReader` import (`:2`).
   - Rewrite `parse_certs_pem` (`:548-561`) with `CertificateDer::pem_slice_iter(cert_pem)` and `parse_private_key_pem` (`:563-572`) with `PrivateKeyDer::from_pem_slice(key_pem)`.
3. **Tests & verification:**
   - Add PEM unit tests (empty, malformed, cert-only key PEM, PKCS#1/PKCS#8/SEC1) and a 16 MiB chunked-read (`16 KiB` chunks + `WouldBlock`) linear-time test in `crates/crust-ipc/tests/transport_regressions.rs` (or `transport.rs` unit tests).
   - Verify `cargo tree -p crust-ipc`, `cargo test -p crust-ipc`, and `cargo clippy -p crust-ipc --all-targets -- -D warnings`.

### Issue #45 Fix Plan (Size: **S**)
1. **Add `toml` dependency (`crates/crust-plugin-sdk/Cargo.toml`):**
   - Add `toml = { workspace = true }` under `[dependencies]`.
2. **Replace `TomlScanner` (`crates/crust-plugin-sdk/src/event.rs`):**
   - Delete `TomlVal`, `TomlSection`, `TomlScanner`, `extract_string`, `extract_string_array`, `apply_manifest_field`, and the scanner-based bodies of `parse_enabled_plugins_toml`, `parse_installed_registry_toml`, `parse_plugin_manifest_toml` (`event.rs:141-766`).
   - Add `#[derive(Debug, Default, Deserialize)]` with `#[serde(default)]` (without `deny_unknown_fields`) on `EnabledPluginsFile`, `InstalledRegistryFile`, and `ProviderManifestEntry`, delegating the three `parse_*_toml` helpers to `toml::from_str`.
3. **Tests & verification:**
   - Remove the direct `TomlScanner::new` unit assertions (`event.rs:2689-2726`), keep all `parse_*` behavior, BOM, and error tests (`:2570-2688, 2727-2757`), and add field type-mismatch rejection tests (`plugins = "str"`, `plugins = [1]`, `name = 42`, `provides = [1]`).
   - Verify `cargo test -p crust-plugin-sdk` and `cargo clippy -p crust-plugin-sdk --all-targets -- -D warnings`.

### Issue #47 Fix Plan (Size: **M**)
1. **Hashed merge in `crates/crust-inventory/src/model.rs` and `store.rs`:**
   - Update `InventorySnapshot::merge_from` (`model.rs:33-54`) and `merge_stations` (`model.rs:94-119`) to index existing networks/stations/channels with `HashMap<String, usize>`, `HashMap<(String, String, Option<String>), usize>`, and lazy per-station `HashSet<(String, String, Option<String>)>`, updating indexes on push to preserve exact insertion order and first-seen merge rules.
   - Add a crate-private `InventoryMergeAccumulator` (persistent maps across files) and use it in `compile_snapshot_from_dir` (`store.rs:502-507`) so multi-file directory compilation is $O(F + S + C)$ instead of $O(F \cdot S)$.
2. **Hashed station lookup in `crates/crust-inventory/src/store.rs`:**
   - Add `station_index: HashMap<String, HashMap<String, (usize, usize)>>` to `MmapInventory` (`store.rs:56-59`) and `DirectInventory` (`store.rs:242-244`), populated in `MmapInventory::open`, `DirectInventory::load_dir`, and `DirectInventory::from_snapshot` via a shared helper enforcing `find_preferred_station`'s `(end.is_none(), start, end)` comparator with `>=` (last-tie wins) and keeping `INVENTORY_SCHEMA_VERSION = 1` / `rkyv` layout unchanged.
   - Update `MmapInventory::find_station` (`:170-179`) and `DirectInventory::find_station` (`:316-325`) to use `self.station_index.get(network)?.get(station)` in $O(1)$ average time with zero allocations.
3. **Tests, benchmark & verification:**
   - Keep all existing tests in `crates/crust-inventory/src/store.rs` and `bins/crustcomp/tests/e2e_fdsn_inventory_responses.rs`.
   - Add tests comparing linear reference vs hashed merge across overlapping/non-overlapping multi-file snapshots (checking exact equality of `networks`/`stations`/`channels` ordering and attributes) and `find_station` parity on active/closed/tied epochs.
   - Run a timing check / `#[ignore]` benchmark merging 2,000+ stations and running 100,000 `find_station` lookups; verify `cargo test -p crust-inventory` and `cargo clippy --workspace --all-targets -- -D warnings`.

---

## 5. Primary Sources Cited

- CrustComP repository files:
  - `crates/crust-ipc/Cargo.toml:10-12`
  - `crates/crust-ipc/src/protocol.rs:36,183-205`
  - `crates/crust-ipc/src/transport.rs:32-127,548-667`
  - `crates/crust-ipc/tests/transport_regressions.rs:63-237`
  - `crates/crust-plugin-sdk/Cargo.toml:1-18`
  - `crates/crust-plugin-sdk/src/event.rs:75-106,133-872,2570-2757`
  - `crates/crust-marketplace/src/manifest.rs:166-193,266-306`
  - `bins/crustcomp/src/cmd_supervisor.rs:119-122`
  - `crates/crust-inventory/src/model.rs:33-119`
  - `crates/crust-inventory/src/store.rs:56-96,170-195,242-262,316-331,502-507,897-961`
  - `crates/crust-inventory/src/response.rs:581-687,945-960,1052-1067`
  - `docs/adr/0005-apache2-clean-room-linux-x86_64.md:1-12`
  - `docs/research/seiscomp-architecture.md:13-20`
  - `Cargo.toml:25`, `Cargo.lock:801-826,856-858,1059-1082`
- Local Cargo registry crate sources:
  - `rustls-0.23.46/Cargo.toml:84-96,150-153`, `src/lib.rs:677-680`
  - `rustls-pki-types-1.16.0/Cargo.toml:53-56`, `src/pem.rs:16-31,145-219,310-324,437-444`, `src/lib.rs:171-180,686-688`
  - `rustls-pemfile-2.2.0/README.md:11-33`, `src/pemfile.rs:56-83`
  - `toml-0.8.23/src/de.rs:41-46`, `toml_edit-0.22.27/src/parser/document.rs:36-37`
- Official Rust / RustSec / Serde documentation:
  - `Vec::resize`: <https://doc.rust-lang.org/std/vec/struct.Vec.html#method.resize>
  - `Vec::set_len`: <https://doc.rust-lang.org/std/vec/struct.Vec.html#method.set_len>
  - `std::io::Read::read_exact` and `read_buf`: <https://doc.rust-lang.org/std/io/trait.Read.html#method.read_exact>, <https://doc.rust-lang.org/std/io/trait.Read.html#method.read_buf>
  - `RUSTSEC-2025-0134` (`rustls-pemfile` unmaintained): <https://rustsec.org/advisories/RUSTSEC-2025-0134.html>
  - Serde `#[serde(deny_unknown_fields)]`: <https://serde.rs/container-attrs.html#deny_unknown_fields>
- SeisComP behavioral reference (AGPL-3.0, cited only as behavioral oracle):
  - Local wrapper docs: `/home/utabdev/seis-project/seiscomp/doc/base/concepts/inventory.rst:48-74,132-191`
  - Upstream `SeisComP/main`: `apps/tools/inventory/scinv/merge.cpp:294-378,409-449,490-531,572-669,1186-1299`, `check.cpp:114,141,205`, `inv.cpp:57-86` (<https://github.com/SeisComP/main/blob/master/apps/tools/inventory/scinv/merge.cpp>)
  - Upstream `SeisComP/common`: `libs/seiscomp/datamodel/{network.h:47-75,station.cpp:62-104,sensorlocation.h:48-76,stream.h:48-72,inventory.cpp:1905-1913,utils.cpp:129-194}`, `libs/seiscomp/client/inventory.cpp:610-650` (<https://github.com/SeisComP/common/blob/master/libs/seiscomp/datamodel/utils.cpp>)
