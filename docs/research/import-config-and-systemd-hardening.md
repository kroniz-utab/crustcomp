# SeisComP Inventory Import, Explicit `shm_dir` Hardening, and `systemd` Unit Escaping

This research note grounds the design for CrustComP Issues [#42](https://github.com/kroniz-utab/crustcomp/issues/42), [#43](https://github.com/kroniz-utab/crustcomp/issues/43), and [#48](https://github.com/kroniz-utab/crustcomp/issues/48) (split from parent audit/hardening issues [#35](https://github.com/kroniz-utab/crustcomp/issues/35) and [#46](https://github.com/kroniz-utab/crustcomp/issues/46)) in CrustComP's current implementation, SeisComP v7 behavioral references (`/home/utabdev/seis-project/seiscomp` and `/home/utabdev/seiscomp_work/seiscomp-6.9.2`, used strictly as a black-box behavioral oracle per `docs/adr/0005-apache2-clean-room-linux-x86_64.md`), Linux/POSIX system call manuals, and `systemd` specifications.

> **Key Finding on Issue #48:** Empirical testing on `systemd 259.5` and inspection of `systemd.service(5)` show that the `#48` issue brief's premise is inverted for `Exec*=` executable paths (`argv[0]`): `systemd` **neither expands `$VAR`/`${VAR}` nor unescapes `$$` in the binary path (`c->path`)** of `ExecStart=`/`ExecReload=`/`ExecStop=`. Escaping `$` as `$$` in the binary path breaks units whose binary path actually contains `$`, causing `203/EXEC` (`No such file or directory`). See [Section 3](#3-issue-48-escaping--in-systemd-unit-exec-lines) before implementing `#48`.

---

## 1. Issue #42: `import_inventory` Overwrite Guard (`--force`) and Race-Free Copy

### 1.1 Current Behavior in CrustComP

- **`force` is dropped before `import_inventory`:**
  In `crates/crust-config/src/import.rs:129-170`, `import_seiscomp_with_force(seiscomp_root, crust_root, force)` passes `force` to `import_etc_configs` (`import.rs:156`) and `import_key_bindings` (`import.rs:160`), but calls `import_inventory(&sc_inventory, crust_root, &mut report)?` (`import.rs:165`) without `force`.
  - Both `import_etc_configs` (`import.rs:270`) and `import_key_bindings` (`import.rs:392, 524`) guard existing targets using `keep_existing(dest, source, force, &mut report.warnings)` (`import.rs:198-214`).
  - When `force == false` and `dest.exists()`, `keep_existing` appends an `ImportWarning` (`import.rs:28-37`) with `message: format!("{} exists, not overwritten; use --force", dest.display())` (`import.rs:211`) and skips writing and pushing to `report.plugin_configs` / `report.profiles` / `report.stations` (verified by `tests/import_regressions.rs:206-259`).
  - Meanwhile, `import_inventory` (`import.rs:547-558`) and `copy_inventory_dir` (`import.rs:560-658`) never check `keep_existing`. Re-running `crustcomp import seiscomp` without `--force` silently overwrites operator-edited files in `$CRUSTCOMP_ROOT/etc/inventory/` via `NamedTempFile` + `persist` (`import.rs:650-653`).
  - Also note the CLI help string in `bins/crustcomp/src/cmd_import.rs:14`: `/// Overwrite existing plugin overrides, binding profiles and station bindings` (omits inventory files).

- **TOCTOU check-then-use races in `copy_inventory_dir`:**
  1. **Root check -> `read_dir` window:** `import_seiscomp_with_force` checks `check_non_symlink_dir(&sc_inventory, ...)` using `fs::symlink_metadata` (`import.rs:164, 172-195`), then `copy_inventory_dir` opens the directory by path via `fs::read_dir(current_src)` (`import.rs:567`).
  2. **Subdirectory recursion race:** `copy_inventory_dir` inspects `entry.file_type()` (`import.rs:577`), rejects `file_type.is_symlink()` (`import.rs:586-594`), and on `file_type.is_dir()` recurses with `&path` (`import.rs:595-598`), calling `fs::read_dir(&path)` by path. An attacker/race swapping `&path` to a symlink between `file_type()` and `read_dir(&path)` causes `read_dir` to follow the symlink.
  3. **Aliasing check + `fs::copy` race:** For files matching `INVENTORY_EXTENSIONS` (`import.rs:16-24, 603-619`), `copy_inventory_dir` calls `fs::canonicalize(&path)` (`import.rs:632`, which follows symlinks) and then `fs::copy(&path, tmp.path())` (`import.rs:652`), which calls `open(&path, O_RDONLY)` **without `O_NOFOLLOW`**. A swap of `&path` to a symlink (or FIFO/device special file) between `entry.file_type()` (`import.rs:577`) and `fs::copy` (`import.rs:652`) follows the symlink or blocks on a FIFO.

### 1.2 SeisComP Behavioral Reference

> Note on local SeisComP tree: As documented in `docs/research/seiscomp-architecture.md`, `/home/utabdev/seis-project/seiscomp` and `/home/utabdev/seiscomp_work/seiscomp-6.9.2` contain SeisComP's build/system/docs superproject (`src/system/`, `doc/base/`), while the C++ module sub-repos (`src/base/common`, `src/base/main`) housing `scinv` and `import_inv` are not cloned locally (`src/base/README:1-2`). Behavior below is cited from the local RST documentation and official SeisComP documentation.

- **`etc/inventory/` as operator-maintained source pool:** Per `doc/base/concepts/inventory.rst:48-74, 129-191`, SeisComP treats `$SEISCOMP_ROOT/etc/inventory/*.xml` as the authoritative SCML input pool maintained by the operator or external tools (e.g., SMP, `import_inv`, `fdsnxml2inv`).
- **`seiscomp update-config inventory` / `scinv sync`:** Per `src/system/apps/seiscomp/descriptions/seiscomp.rst:340-345`, `src/system/apps/seiscomp/seiscomp-control.py:927-979`, `doc/base/concepts/inventory.rst:70-74, 139-145`, and [docs.gempa.de/seiscomp/current/apps/scinv.html](https://docs.gempa.de/seiscomp/current/apps/scinv.html), `scinv sync` **reads** all XML files in `etc/inventory/`, merges them, and overwrites/synchronizes the **SQL database** so the database matches the `etc/inventory/` pool (removing unreferenced objects from the database). It does **not** overwrite the XML files in `etc/inventory/`. Non-XML files in `etc/inventory/` are ignored with a warning (`doc/base/tutorials/addstation.rst:104-108`).
- **`import_inv`:** Per `doc/base/getting-started.rst:417-424`, `doc/base/concepts/inventory.rst:158-163`, `doc/base/tutorials/addstation.rst:89-97`, and [docs.gempa.de/seiscomp/current/apps/import_inv.html](https://docs.gempa.de/seiscomp/current/apps/import_inv.html), `import_inv <format> <input> [output]` delegates to `<format>2inv` and writes SCML XML to `etc/inventory/<input>.xml` (or explicit `output` / `-` for stdout). By contrast, `seiscomp setup` explicitly warns that re-running setup may overwrite existing settings with defaults (`src/system/apps/seiscomp/seiscomp-control.py:385-392`, `doc/base/management.rst:159-161`).
- **Design implication for CrustComP:** Unlike `scinv sync` (which reads `etc/inventory/` into a DB), `crustcomp import seiscomp` migrates files *into* `$CRUSTCOMP_ROOT/etc/inventory/`, where operators subsequently edit them (consistent with CrustComP's `import_etc_configs` and `import_key_bindings` behavior). Keeping existing destination inventory files unless `--force` is passed matches the existing CrustComP contract across all three import stages.

### 1.3 Primary Sources and Rust / Linux APIs

- **`open(2)` / `openat(2)` ([man7.org/linux/man-pages/man2/open.2.html](https://man7.org/linux/man-pages/man2/open.2.html)):**
  - `O_NOFOLLOW`: Fails with `ELOOP` if the trailing pathname component is a symbolic link. Does **not** prevent symlink swaps in earlier path prefix components.
  - `O_DIRECTORY`: Fails with `ENOTDIR` if the opened object is not a directory.
  - `O_CLOEXEC`: Atomically sets `FD_CLOEXEC` at open time.
  - `O_NONBLOCK`: On `openat` of an unknown entry before `fstat`, prevents blocking indefinitely if an attacker replaced a regular file with a named pipe (FIFO); per `open(2)`, `O_NONBLOCK` has no effect on regular files once verified.
  - `openat(dirfd, rel_name, flags)`: Resolves `rel_name` relative to the stable open directory inode `dirfd`, eliminating races where an intermediate directory component is swapped to a symlink between `readdir` and `open`.
- **`fstat(2)` ([man7.org/linux/man-pages/man2/fstat.2.html](https://man7.org/linux/man-pages/man2/fstat.2.html)):**
  - Inspects the already-open file descriptor (`st_mode`, `st_dev`, `st_ino`, `st_uid`). Checking `(st.st_mode & S_IFMT) == S_IFREG` ensures the handle is a regular file (rejecting FIFOs, sockets, devices, and directories).
- **Rust `std` and Workspace Dependencies:**
  - `Cargo.lock:539-542` and `crates/crust-config/Cargo.toml:8` already depend directly on `libc = "0.2"` (`libc 0.2.191`). `rustix 1.1.6` (`Cargo.lock:788-791`) is only a transitive dependency of `tempfile 3.27.0` (`Cargo.lock:1009`) and `which` (`Cargo.lock:1293`), not a direct dependency of `crust-config`.
  - **Recommended API choice (zero new dependencies):**
    - On Unix (`#[cfg(unix)]`): Use `libc::openat`, `libc::fdopendir` / `libc::readdir` / `libc::closedir` (POSIX.1-2008) on a `dup`'d directory FD (or `open_dir_fd` + `openat`), `std::os::fd::{OwnedFd, FromRawFd, AsRawFd}`, `std::fs::File::from(owned_fd)`, `File::metadata()` (which invokes `fstat(2)`), `std::os::unix::fs::MetadataExt` (`dev()`, `ino()`, `mode()`), and `std::io::copy(&mut src_file, tmp.as_file_mut())`.
    - Note why `OpenOptionsExt::custom_flags(libc::O_NOFOLLOW)` alone is *weaker* than `openat` directory-FD traversal: `OpenOptions::open(&path)` only protects the leaf filename against symlink swaps, leaving subdirectories inside `etc/inventory/<sub1>/<sub2>/file.xml` vulnerable to intermediate directory swaps. Using `openat` from an `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` directory FD closes the race at **every** directory depth inside `etc/inventory/`. (If `rustix` were later promoted to a direct dependency, `rustix::fs::{openat, fstat, Dir}` provides safe Rust wrappers over the exact same syscalls.)

### 1.4 Recommended Algorithm, Edge Cases, and Issue-Brief Warnings

#### Concrete Algorithm (`import_inventory` + `copy_inventory_dir`)

1. **Signature updates:**
   - `import_inventory(sc_inventory: &Path, crust_root: &CrustRoot, force: bool, report: &mut ImportReport)` (`import.rs:165, 547`).
   - `copy_inventory_dir(..., force: bool, report: &mut ImportReport)` (`import.rs:560`).
2. **Root directory open (race-free):**
   - Replace the separate `check_non_symlink_dir(&sc_inventory, ...)` + `fs::read_dir(&sc_inventory)` with opening `sc_inventory` directly via `open_dir_no_follow(dir)` (`open(dir, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)`):
     - `ENOENT` -> return `Ok(())` (no `etc/inventory/`).
     - `ELOOP` -> push `"skipped symlink directory during import"` warning (`import.rs:179-185`) and return `Ok(())`.
     - `ENOTDIR` -> return `Ok(())` (matches `check_non_symlink_dir` returning `Ok(false)` for non-dir).
     - Other OS error -> `Err(ImportError::Io { ... })`.
3. **Recursive directory traversal via `dir_fd` (`openat`):**
   - Read entries from a `dup`'d (`fcntl(fd, F_DUPFD_CLOEXEC, 0)`) FD passed to `fdopendir` / `readdir` / `closedir` (ignoring `"."` and `".."`), and sort entry names deterministically.
   - For each entry `(name_os, path_for_diag)`:
     - First try `openat(dir_fd, c_name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)` (or check `d_type` when `d_type != DT_UNKNOWN` as a fast filter, **never** trusting `d_type` without verifying via `openat` + `fstat`!). Actually, attempting `openat` with `O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC` directly (without `O_DIRECTORY`, or handling `d_type == DT_DIR` with `O_DIRECTORY`):
       - **Cleanest uniform flow:**
         1. If `entry` is a symlink (`d_type == DT_LNK`, or `openat` fails with `ELOOP`): emit `"skipped symlink in etc/inventory/"` warning and `continue`.
         2. If `d_type == DT_DIR` (or `openat` without `O_DIRECTORY` succeeds and `fstat` reports `S_ISDIR`): open (or `fstat`-check) as directory with `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` via `openat(parent_fd, c_name, ...)` (mapping `ELOOP` -> `"skipped symlink in etc/inventory/"` warning, `ENOTDIR` -> skip) and recurse with the child `OwnedFd`.
         3. Otherwise, open leaf with `openat(parent_fd, c_name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)`:
            - `ELOOP` -> emit `"skipped symlink in etc/inventory/"` warning and `continue`.
            - Call `src_file.metadata()` (`fstat(2)`).
            - If `src_meta.is_dir()` (e.g. `d_type` was `DT_UNKNOWN` on a filesystem without `d_type` support): re-open or reuse `src_fd` as directory (better: `fstat` says `S_ISDIR`, pass `src_fd` into recursion, though note `O_NONBLOCK` on a dir FD is harmless for `openat`/`fdopendir`).
            - If `!src_meta.is_file()` (`!S_ISREG`, e.g., FIFO/socket/device): skip cleanly.
            - Check `INVENTORY_EXTENSIONS` on `path` (`import.rs:603-619`); if unsupported, emit `"skipped non-inventory file in etc/inventory/"` warning and `continue`.
4. **Aliasing check BEFORE `keep_existing` (Critical ordering!):**
   - Compute `rel = path.strip_prefix(base_src)` and `dst = dst_root.join(rel)`.
   - **Check aliasing first** using `(src_meta.dev(), src_meta.ino())`:
     If `fs::metadata(&dst)` succeeds and `(dst_meta.dev(), dst_meta.ino()) == (src_meta.dev(), src_meta.ino())`, emit `"skipped inventory file: destination is the same file as the source"` warning and `continue`.
     *(Note: Do NOT check aliasing via `fs::canonicalize(&path)` on the source path; `src_meta` from `fstat` on the open handle never re-resolves `path`!)*
   - **Then check `keep_existing`:**
     Call `keep_existing_inventory(&dst, &path, force, &mut report.warnings)`:
     If `!force` and `dst_exists_or_symlink(&dst)` (see Edge Case 2 below), emit `ImportWarning` (`"{} exists, not overwritten; use --force"`) and `continue` (without adding to `report.inventory_files`).
5. **Copy from the opened handle:**
   - Ensure `dst.parent()` exists (`fs::create_dir_all`), create `tmp = tempfile::NamedTempFile::new_in(parent)` (mode `0o600`), clear/copy via `std::io::copy(&mut src_file, tmp.as_file_mut())`, set permissions from `src_meta.mode() & 0o666` via `tmp.as_file().set_permissions(...)` (so `0o444` read-only sources remain `0o444` and `0o600` credentials aren't widened, while execute bits are never set), and `tmp.persist(&dst)`.
   - Push `rel.to_path_buf()` to `report.inventory_files`.

#### Critical Edge Cases & Flagged Brief Pitfall

1. **Flagged Ordering Trap (`import_through_symlinked_inventory_does_not_truncate_source`):**
   In `crates/crust-config/tests/import_regressions.rs:128-155`, `$CRUSTCOMP_ROOT/etc/inventory` is a symlink pointing to `$SEISCOMP_ROOT/etc/inventory`, and the test calls `import_seiscomp(sc.path(), &root)` (**`force = false`**) and asserts `report.warnings.iter().any(|w| w.message.contains("same file"))`.
   If `keep_existing` (`!force && dst.exists()`) runs **before** the same-file `(dev, ino)` check, `dst.exists()` is `true` (because `dst` resolves back to `src`), so `keep_existing` will emit `"exists, not overwritten; use --force"` and `continue` — causing that existing regression test to **fail**. Running the same-file `(dev, ino)` check **before** `keep_existing` preserves both behaviors cleanly.
2. **Dangling symlink at `dst`:**
   `keep_existing` (`import.rs:204`) uses `dest.exists()`, which follows symlinks and returns `false` for a dangling symlink. For `copy_inventory_dir` (when `force == false`), checking `fs::symlink_metadata(&dst).is_ok()` (or checking `dest.exists()` vs `symlink_metadata`) ensures a dangling symlink at `dst` is not silently clobbered without `--force`, while `tmp.persist(&dst)` with `--force` atomically replaces it via `rename(2)` without following it.
3. **Subdirectories inside `etc/inventory/` and `DT_UNKNOWN`:**
   Filesystems such as XFS (older `ftype=0`), NFS, or virtual filesystems may return `DT_UNKNOWN` in `readdir` `d_type`. Never rely solely on `d_type` to skip or recurse; always confirm via `openat(..., O_NOFOLLOW | O_NONBLOCK)` + `fstat` (`S_ISDIR` vs `S_ISREG`).
4. **Large files / partial writes & `read-only` (`0o444`) destinations:**
   `std::io::copy` handles `EINTR` and partial writes automatically. Using `NamedTempFile::new_in(parent)` + `tmp.persist(&dst)` replaces existing `0o444` destination files via `rename(2)` without opening `dst` for writing (preserving `tests/import_regressions.rs:68-77` under `--force`).

#### Required Tests (#42)
- Import inventory, edit `$CRUSTCOMP_ROOT/etc/inventory/ge.xml`, re-import without `--force`: edit survives, `report.inventory_files` is empty, `report.warnings` contains `"not overwritten"`.
- Same flow with `import_seiscomp_with_force(..., true)` (and CLI `crustcomp import seiscomp --force`): file is overwritten, `report.inventory_files` lists `"ge.xml"`, no `"not overwritten"` warning.
- Symlinked file and symlinked subdirectory inside `etc/inventory/` (including nested `etc/inventory/sub/link.xml`): skipped with `"skipped symlink"` warning, target outside tree is not copied.
- Non-regular file (e.g., FIFO created via `mkfifo` inside `etc/inventory/pipe.xml`): does not hang and is skipped cleanly (`!S_ISREG`).
- Existing `import_through_symlinked_inventory_does_not_truncate_source` and `reimport_with_readonly_inventory_files_succeeds` regression tests continue to pass (plus `0o444` overwrite test with `--force`).

---

## 2. Issue #43: Hardening Explicit `shm_dir` (`CRUSTCOMP_SHM_DIR` / `[ipc].shm_dir`)

### 2.1 Current Behavior in CrustComP

- In `crates/crust-config/src/root.rs:239-242`, `CrustRoot::ensure_shm_dir` calls `ensure_shm_dir_from` (`root.rs:277-298`).
- When `CRUSTCOMP_SHM_DIR` (`root.rs:250-254`) or `[ipc].shm_dir` in `etc/global.toml` (`root.rs:256-258, 316-333`) is set, `resolve_shm_dir_from` returns `ShmDirCandidate::Explicit(dir)`.
- `ensure_shm_dir_from` (`root.rs:284-287`) handles `Explicit(dir)` with only:
  `create_dir_all_0700(&dir)?; Ok(dir)` (`root.rs:412-424`).
- `create_dir_all_0700` uses `std::fs::DirBuilder::new().recursive(true).mode(0o700).create(dir)`:
  - If `dir` already exists as a **symlink to an existing directory**, `DirBuilder::create_dir_all` checks `is_dir()` (which calls `stat(2)` and follows symlinks) and returns `Ok(())` without error.
  - If `dir` already exists and is **owned by another UID**, `create_dir_all_0700` returns `Ok(())`.
  - If `dir` already exists owned by the caller with **mode `0o755` or `0o777`**, `DirBuilder::mode(0o700)` only applies at creation time, leaving permissions overly permissive.
- By contrast, the auto-detected `/dev/shm` path (`ensure_auto_tmpfs_dir` at `root.rs:519-539`, using helpers `open_dir_fd` at `427-445` and `validate_owned_tmpfs_dir_fd` at `472-486`) already:
  1. Creates with `DirBuilder::new().mode(0o700).create(dir)` (ignoring `AlreadyExists`),
  2. Opens with `O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW`,
  3. Checks `fstat` (`S_ISDIR` and `st.st_uid == libc::geteuid()`),
  4. Checks `fstatfs` (`TMPFS_MAGIC` if `require_tmpfs`) and `fstatvfs` (`!ST_RDONLY`), and
  5. Tightens mode via `libc::fchmod(fd_num, 0o700)`.
- Note also `ensure_var_run_fallback` (`root.rs:300-314`) and `bins/crustcomp/src/cmd_supervisor.rs:974-984` (`ensure_var_run_dir`) still call `fs::set_permissions(&dir, ...)` (`chmod(2)` by path, which follows symlinks) rather than `open_dir_fd` + `fchmod`. Also note that currently nothing outside `crust-config` calls `ensure_shm_dir` yet (`shm_dir()` is used for read-only resolution).

### 2.2 SeisComP Behavioral Reference

- In SeisComP, `src/system/libs/python/seiscomp/kernel.py:80-90` (`Environment.__init__`), `src/system/apps/seiscomp/seiscomp-control.py:367-373` (`on_setup`), and `src/system/apps/config/diskmon.py:16-17` (in `seiscomp-6.9.2`) create `var/log` and `var/run` with plain `os.makedirs(...)` without explicit mode (`0o700` vs `umask`), without `O_NOFOLLOW` symlink checks, and without `st_uid == geteuid()` checks.
- SeisComP relies on running as a single dedicated unprivileged user (commonly `sysop`) owning `$SEISCOMP_ROOT`, rejecting `uid == 0` unless `--asroot` is supplied (`src/system/apps/seiscomp/seiscomp-control.py:1500-1503`, `doc/base/management.rst:26-36`), and places ringbuffers under `var/lib` (`doc/base/installation.rst:301`) rather than `/dev/shm` or a configurable `shm_dir`.
- CrustComP explicitly hardens shared-memory directories against multi-user `/dev/shm` or `/tmp` squatting (`docs/research/shm-tmpfs-and-overrun.md:122-156`), so explicit `shm_dir` must enforce the same ownership, non-symlink, and `0o700` invariants as the auto-detected path.

### 2.3 Primary Sources and Helper Reuse

- **`open(2)` (`O_NOFOLLOW | O_DIRECTORY | O_CLOEXEC`) & `fstat(2)` & `fchmod(2)`:**
  - `open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` atomically rejects a trailing symlink (`ELOOP`) and non-directory (`ENOTDIR`).
  - `fstat(fd)` verifies `S_ISDIR` and `st_uid == geteuid()` on the pinned inode.
  - `fchmod(fd, 0o700)` updates permissions on the validated directory FD itself (unlike `fs::set_permissions` / `chmod(2)`, which re-resolves the path and follows symlinks).
- **Existing helper to reuse in `crates/crust-config/src/root.rs`:**
  - `root.rs` **already contains** `open_dir_fd` (`427-445`), `is_writable_tmpfs_fd` (`448-469`), `validate_owned_tmpfs_dir_fd` (`472-486`), and `ensure_auto_tmpfs_dir` (`519-539`), gated under `#[cfg(target_os = "linux")]`.
  - However, `ensure_auto_tmpfs_dir` currently returns `bool` (swallowing the `std::io::Error` reason) and uses non-recursive `DirBuilder::new().mode(0o700).create(dir)`.
  - **Recommended refactoring (single shared path, zero duplication):**
    Extract a `Result<(), std::io::Error>` helper (e.g., `validate_and_harden_owned_dir(dir: &Path, require_tmpfs: bool, check_writable_fs: bool) -> Result<(), std::io::Error>` or `ensure_owned_dir_0700(dir: &Path, recursive: bool, require_tmpfs: bool) -> Result<(), std::io::Error>`):
    - Under `#[cfg(unix)]`:
      1. If `recursive`, call `create_dir_all_0700_io(dir)?`; else `DirBuilder::new().mode(0o700).create(dir)` ignoring `AlreadyExists`.
      2. Open `fd = open_dir_fd(dir, true)?` (`O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`).
      3. Call `fstat(fd.as_raw_fd(), &mut st)`: verify `S_ISDIR` and `check_dir_owner(st.st_uid, geteuid())` (returning `ErrorKind::PermissionDenied` with UID details on mismatch).
      4. Under `#[cfg(target_os = "linux")]`: if `require_tmpfs` (or `check_writable_fs`), call `is_writable_tmpfs_fd(fd.as_raw_fd(), require_tmpfs)` (returning `ErrorKind::ReadOnlyFilesystem` / `ErrorKind::Unsupported` or `PermissionDenied` on failure).
      5. Call `libc::fchmod(fd.as_raw_fd(), 0o700)` (returning `last_os_error()` on failure).
    - Then:
      - `ensure_auto_tmpfs_dir(dir, require_tmpfs)` calls `ensure_owned_dir_0700(dir, false, require_tmpfs).is_ok()` (preserving silent fallback to `var/run` on any error).
      - `ShmDirCandidate::Explicit(dir)` calls `ensure_owned_dir_0700(&dir, true, false).map_err(|source| ConfigError::Io { path: dir.clone(), source })?; Ok(dir)` — **failing closed** on symlink (`ELOOP`), non-dir (`ENOTDIR`), foreign owner (`PermissionDenied`), or read-only filesystem!

### 2.4 Edge Cases, Flagged Issue-Brief Gap, and Tests

1. **Explicit `shm_dir` need not be `tmpfs`:**
   Operators may configure `[ipc].shm_dir = "custom/shm"` (resolved under `$CRUSTCOMP_ROOT`, typically `ext4`/`xfs`, as tested in `root.rs:724, 739-744`) or `/mnt/fast/shm`. Therefore `require_tmpfs` **must** be `false` for `Explicit`. (Checking `!ST_RDONLY` via `fstatvfs` when `check_writable_fs = true` on Linux is still safe and catches read-only mounts early.)
2. **Symlinked parent components vs. trailing symlink (`O_NOFOLLOW`):**
   Look at `tests/import_regressions.rs:81-92` (`shm_dir_stable_before_and_after_root_exists`), where `CrustRoot` sits under a symlinked parent (`link/node`), and standard Linux `/var/run -> /run` symlinks. Using `O_NOFOLLOW` on `open(dir, ...)` rejects a symlink **at the `shm_dir` leaf itself** while preserving valid symlinked parent directories (`$CRUSTCOMP_ROOT`, `/tmp`, `/var/run`).
   *(Caveat to note: if `explicit` `shm_dir` has missing nested parents like `custom/shm` and `custom` is a symlink, `create_dir_all` creates `shm` under `custom` and `open_dir_fd(dir, true)` succeeds because `shm` itself is not a symlink. That matches standard Unix path semantics for `$CRUSTCOMP_ROOT` while blocking symlink-squatting on `shm_dir` itself.)*
3. **Non-Linux Unix targets:**
   Currently `open_dir_fd` (`root.rs:426`) is `#[cfg(target_os = "linux")]`. Moving `open_dir_fd`, `fstat` (`S_ISDIR`, `st_uid == geteuid()`), and `fchmod(0o700)` to `#[cfg(unix)]` (keeping only `fstatfs` `TMPFS_MAGIC` under `#[cfg(target_os = "linux")]`) ensures explicit `shm_dir` hardening works across all Unix targets, not just Linux.
4. **Flagged Imprecision in Issue #43 Brief:**
   The `#43` acceptance criteria state: *"The foreign-owner check is covered (by a test, or by sharing the code with the auto path, which is already tested)"*. Inspection of `crates/crust-config/src/root.rs:786-872` shows the auto path tests cover `0o700` creation, `0o755 -> 0o700` tightening, pre-created symlink fallback, and pre-created regular file fallback, **but do NOT have a test exercising foreign `st_uid`** (because unprivileged tests cannot `chown` a directory to another UID).
   - **Recommendation:** Share the `ensure_owned_dir_0700` code path **and** factor the UID predicate (`fn verify_dir_owner(actual_uid: libc::uid_t, expected_uid: libc::uid_t) -> std::io::Result<()>`) so a unit test directly verifies that `actual_uid != expected_uid` returns `ErrorKind::PermissionDenied`, while integration tests verify symlink rejection (`ELOOP`) and `0o755 -> 0o700` tightening on `Explicit` `shm_dir`.

#### Required Tests (#43)
- Explicit `CRUSTCOMP_SHM_DIR` / `[ipc].shm_dir` pointing to a symlink (both symlink-to-dir and dangling symlink) returns `Err(ConfigError::Io { .. })`.
- Explicit `shm_dir` pointing to an existing user-owned directory with mode `0o755` succeeds and tightens permissions to `0o700`.
- Explicit `shm_dir` with non-existent nested parent directories (e.g. relative `custom/shm`) creates them and ends at `0o700`.
- Direct unit test on the shared UID-check helper confirming `actual_uid != expected_uid` returns `ErrorKind::PermissionDenied` (covering the foreign-owner branch without requiring `CAP_CHOWN`).

---

## 3. Issue #48: Escaping `$` in `systemd` Unit `Exec*=` Lines

### 3.1 Current Behavior in CrustComP

In `bins/crustcomp/src/cmd_systemd.rs`:
- `render_systemd_unit(root, crustcomp_bin, user)` (`cmd_systemd.rs:48-85`):
  - Formats `Environment={env_assignment}` (`cmd_systemd.rs:53-56, 74`) using `quote_systemd_arg(&format!("CRUSTCOMP_ROOT={}", root.path().to_string_lossy()), true)`.
  - Formats `ExecStart={bin_str} start --foreground`, `ExecReload={bin_str} reload`, and `ExecStop={bin_str} stop` (`cmd_systemd.rs:57, 75-77`) using `quote_systemd_arg(&crustcomp_bin.to_string_lossy(), false)`.
- `quote_systemd_arg(raw, force_quote)` (`cmd_systemd.rs:87-101`):
  - Rejects any control character (`raw.chars().any(char::is_control)`, `cmd_systemd.rs:88-90`).
  - Escapes `%` as `%%` (`cmd_systemd.rs:91`).
  - Wraps in double quotes (`"..."`) and escapes `\` -> `\\`, `"` -> `\"` if `force_quote` is true or `spec_escaped` contains whitespace, `"`, `'`, or `\` (`cmd_systemd.rs:92-97`).
  - Does **not** touch `$` in either `Environment=` or `Exec*=`.

### 3.2 SeisComP Behavioral Reference

- Across `/home/utabdev/seis-project/seiscomp/{src,doc}` and `/home/utabdev/seiscomp_work/seiscomp-6.9.2/{src,doc}`, **zero** files reference `systemd`.
- SeisComP does not generate or document `systemd` unit files. It supervises daemons using its Python `bin/seiscomp` wrapper (`src/system/apps/seiscomp/seiscomp-control.py`) + `seiscomp.kernel` (`src/system/libs/python/seiscomp/kernel.py:184-229`) with `nohup ... &`, `fcntl` lockfiles (`src/system/apps/utils/trylock.c`, `waitlock.c`), and `crontab` watchdog entries (`seiscomp print crontab`, `doc/base/management.rst:143, 446-451`).
- Thus `crustcomp systemd generate` has no SeisComP precedent and must follow `systemd` unit specifications directly.

### 3.3 Primary Sources: `systemd.service(5)`, `systemd.exec(5)`, `systemd.syntax(7)`, `systemd.unit(5)`

1. **`Environment=` ([systemd.exec(5)](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html)):**
   - *"Variable expansion is not performed inside the strings and the `"$"` character has no special meaning. Specifier expansion is performed, see the `"Specifiers"` section in `systemd.unit(5)`."*
   - Therefore, `$` in `Environment="CRUSTCOMP_ROOT=..."` **must remain a single `$`**; writing `$$` would corrupt `CRUSTCOMP_ROOT` with a literal `$$`.
2. **Command-line quoting & `%` specifiers ([systemd.syntax(7)](https://www.freedesktop.org/software/systemd/man/latest/systemd.syntax.html), [systemd.unit(5)](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html)):**
   - Quotes (`"..."` / `'...'`) and C-style escapes (`\\`, `\"`) are unquoted first per `systemd.syntax(7)`. Specifiers (`%...`) are expanded across both `Environment=` and `Exec*=` (`%%` -> `%`).
3. **`ExecStart=` / `ExecReload=` / `ExecStop=` `$` and `$$` rules ([systemd.service(5)](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html), `COMMAND LINES`):**
   - `systemd.service(5)` states:
     - *"Basic environment variable substitution is supported. Use `"${FOO}"` as part of a word, or as a word of its own, on the command line... Use `"$FOO"` as a separate word on the command line..."*
     - *"Unless for commands with the special executable prefix `":"`, to pass a literal dollar sign, use `"$$"`. ... **Note that the first argument (i.e. the program to execute) may not be a variable.**"*

### 3.4 Critical Flaw in Issue #48 Brief (Empirically Verified on `systemd 259.5`)

**Issue #48's core claim is false for the executable path (`c->path` / `argv[0]`) in `Exec*=` lines:**

- **Issue #48 claims:** *"systemd expands `$VAR` and `${VAR}` in `Exec*=` lines, so a binary path such as `/opt/a$HOME/crustcomp` is rewritten by systemd and the unit starts the wrong path, or fails to start."* and asks to *"Escape `$` as `$$` in the binary path of the generated unit's `ExecStart=` / `ExecReload=` / `ExecStop=` lines"*.
- **Actual `systemd` behavior (verified locally on `systemd 259.5-0ubuntu3.4` via `systemd-analyze --user verify` and `systemctl --user start`):**
  When `ExecStart=` is parsed (`config_parse_exec` in `systemd/src/core/load-fragment.c`), the first token becomes `ExecCommand.path` (and `argv[0]`). At runtime (`exec_invoke` / `replace_env_argv`), `systemd` performs `$VAR` / `${VAR}` expansion and `$$` -> `$` unescaping **only on `argv[1..]` (subsequent arguments), NOT on the executable path itself**.

  | `ExecStart=` Line Tested on `systemd 259.5` (with `Environment=HOME=/nope`, `FOO=BAR`) | `systemd-analyze --user verify` | Actual Binary Executed / Outcome |
  | :--- | :--- | :--- |
  | `ExecStart=.../a$HOME/run.sh $FOO $$FOO` (binary at `a$HOME/run.sh`) | **Passed** | Executed `.../a$HOME/run.sh` (`$HOME` **not** expanded); `$1 = "BAR"`, `$2 = "$FOO"` |
  | `ExecStart=.../a$$HOME/run.sh $FOO $$FOO` (binary at `a$HOME/run.sh`) | **Failed:** `.../a$$HOME/run.sh is not executable: No such file or directory` | Tried to execute literal `.../a$$HOME/run.sh` (`$$` **not** unescaped!) |
  | `ExecStart=".../a$$HOME/run.sh" "$$HOME"` (binary at `a$HOME/run.sh`) | **Failed** | Unit exited with error (`203/EXEC`): tried to exec literal `.../a$$HOME/run.sh` |
  | `ExecStart=.../a${HOME}/run.sh ${HOME}` (binary at `a${HOME}/run.sh`) | **Passed** | Executed literal `.../a${HOME}/run.sh`; `$1 = "/nope"` |
  | `ExecStart=.../a$${HOME}/run.sh $${HOME}` (binary at `a$${HOME}/run.sh`) | **Passed** | Executed literal `.../a$${HOME}/run.sh`; `$1 = "${HOME}"` |
  | `ExecStart=$HOME/crustcomp start --foreground` | **Fatal error:** `Neither a valid executable name nor an absolute path` | Unit rejected at parse time |

- **Why this matters:**
  1. In `cmd_systemd.rs:75-77`, `{bin_str}` is **always** the first token (executable path), and the remaining tokens (`start --foreground`, `reload`, `stop`) are static constants without `$`.
  2. Implementing #48 as written (`$` -> `$$` in `{bin_str}`) would **introduce a regression** for any binary whose path actually contains `$` (e.g. `/opt/a$HOME/crustcomp` would fail to start because systemd looks for `/opt/a$$HOME/crustcomp`).
  3. On the other hand, escaping `$` -> `$$` **is** required for **arguments (`argv[1..]`)** in `Exec*=` lines whenever an arbitrary string/path could appear after the binary (for example, if `ExecStart` ever passed `--root {root_arg}` instead of relying on `Environment=CRUSTCOMP_ROOT=...`).
  4. **Additional real edge cases in `quote_systemd_arg` (`cmd_systemd.rs:87-101`):**
     - **Special executable prefixes (`@`, `-`, `:`, `+`, `!`, `|`):** If `crustcomp_bin` is passed to `pub fn render_systemd_unit` as a non-absolute path or filename starting with one of `systemd`'s special executable prefixes (`@`, `-`, `:`, `+`, `!`, `|`; `systemd.service(5)` Table 2), `systemd` interprets the leading character as a modifier (e.g., `-` ignores failure, `|` runs via shell!). In CLI execution `std::env::current_exe()` returns an absolute `/...` path, so it cannot start with those characters, but `render_systemd_unit` is `pub` and could reject relative/empty `crustcomp_bin` or paths not starting with `/` (or validate `crustcomp_bin.is_absolute()`).
     - **Semicolons (`;`) as standalone argument:** `systemd.service(5)` notes an argument solely consisting of `";"` must be `"\;"` (not applicable to `bin_str` when absolute, but relevant for any generic arg helper).
     - **Quoting interplay with `$` in `argv[1..]`:** Notice in our empirical test `ExecStart=".../a$HOME/run.sh" "$HOME"`: systemd performs `$` expansion and `$$` unescaping **after** `systemd.syntax(7)` quote stripping, so inside double quotes `"$$HOME"` is unescaped to `$HOME` in `argv[1]` (while `"$HOME"` expands to `/nope`). Thus for any future `argv[1..]` helper, `$$` escaping applies identically whether quoted or unquoted.

### 3.5 Recommended Action for #48

**Do NOT blindly escape `$` -> `$$` on `bin_str` (`argv[0]`) without first confirming with the issue owner.** Specifically:
1. Keep `Environment=` unchanged (no `$` -> `$$`).
2. Keep `bin_str` (`argv[0]`) free of `$` -> `$$` (because `systemd` treats `ExecCommand.path` literally and does not unescape `$$` there).
3. If `quote_systemd_arg` is used for `Exec*=` *arguments* (`argv[1..]`) now or in the future, add an `escape_dollar` (or `QuoteKind::{EnvValue, ExecBinary, ExecArg}`) parameter so:
   - `EnvValue`: escapes `%` -> `%%`, quotes whitespace/quotes/backslashes, **leaves `$` as `$`**.
   - `ExecBinary`: rejects empty or non-absolute path (optional, check existing tests first — note existing unit tests at `cmd_systemd.rs:110, 138, 155` all use `/...`), escapes `%` -> `%%`, quotes whitespace/quotes/backslashes, **leaves `$` as `$`**.
   - `ExecArg` (for any future dynamic `argv[1..]` args): escapes `%` -> `%%` **and** `$` -> `$$`, then quotes whitespace/quotes/backslashes.
4. Add unit tests verifying that `$` in both `CRUSTCOMP_ROOT` (`Environment=`) and `crustcomp_bin` (`ExecStart=`, `ExecReload=`, `ExecStop=`) renders as a single literal `$` (and optionally test `ExecArg` `$$` escaping if exposed, or document why `bin_str` must NOT be `$$`-escaped and close/update `#48` as invalid/re-scoped).

---

## 4. Per-Issue Fix Plan and Dependencies

### Dependencies Across Issues
- **#42, #43, and #48 are mutually independent** (different files: `import.rs`, `root.rs`, `cmd_systemd.rs`) and can be implemented in any order or in parallel.
- Parent context:
  - `#42` and `#43` resolve items from `#35` (Quality Q7 + `copy_inventory_dir` race Info item; Security S4).
  - `#48` was split from `#46` (Info item on `$` in `ExecStart`); `#46` retains the three human decisions (`User=`/sandbox, log rotation, `install.sh` checksum). Note `#48` should be **clarified with the owner / re-scoped** before coding because its literal specification (`$` -> `$$` on binary paths) contradicts `systemd` behavior.

### Fix Plan: Issue #42 (`import_inventory` `--force` + race-free copy) — Size: **M**
1. **Refactor `import_inventory` & `copy_inventory_dir` signatures** (`crates/crust-config/src/import.rs:165, 547-565`) to accept `force: bool` from `import_seiscomp_with_force`.
2. **Replace path-based inventory traversal/copy with FD-anchored `openat` + `fstat` (`#[cfg(unix)]`):**
   - Open `sc_inventory` with `O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC` (removing the `check_non_symlink_dir` -> `read_dir` window).
   - Iterate via `dup` + `fdopendir`/`readdir`/`closedir`, recursing into subdirectories via `openat(dir_fd, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` (mapping `ELOOP` -> `"skipped symlink in etc/inventory/"` warning).
   - Open candidate files via `openat(dir_fd, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)` -> `File` -> `metadata()` (`fstat`): reject non-regular files (`!meta.is_file()`), skip symlinks on `ELOOP` with warning, check `INVENTORY_EXTENSIONS`.
   - On non-Unix fallback (`#[cfg(not(unix))]`), keep `fs::File::open` + `metadata()` + `io::copy`.
3. **Apply aliasing check before `keep_existing`:**
   - Compare `(src_meta.dev(), src_meta.ino())` against `fs::metadata(&dst)` first; if equal, emit `"same file as the source"` warning and `continue` (preserving `tests/import_regressions.rs:129-155`).
   - Then check `!force` against `fs::symlink_metadata(&dst).is_ok()` (or `keep_existing`), emitting `"<dst> exists, not overwritten; use --force"` and skipping without pushing to `report.inventory_files`.
4. **Copy from open handle:**
   - `std::io::copy(&mut src_file, tmp.as_file_mut())`, set mode `src_meta.mode() & 0o666` on `tmp.as_file()`, and `tmp.persist(&dst)`.
5. **Update CLI `--force` help doc** in `bins/crustcomp/src/cmd_import.rs:14` to mention inventory files.
6. **Tests & Verification:**
   - Add unit/regression tests in `crates/crust-config/src/import.rs` / `crates/crust-config/tests/import_regressions.rs` and CLI test in `bins/crustcomp/tests/cli_import_seiscomp.rs`: re-import keeps edited inventory & warns unless `--force`; `--force` overwrites (including `0o444` targets); symlinks in root/subdir/file are skipped; FIFO in `etc/inventory/` does not block and is skipped.
   - Run `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.

### Fix Plan: Issue #43 (Explicit `shm_dir` owner/symlink hardening) — Size: **S**
1. **Factor a shared FD-based directory hardening helper** in `crates/crust-config/src/root.rs` (extending `open_dir_fd`, `validate_owned_tmpfs_dir_fd`, `ensure_auto_tmpfs_dir` at `root.rs:426-539`):
   - Move `open_dir_fd`, `fstat` (`S_ISDIR`, `verify_dir_owner(st.st_uid, geteuid())`), and `fchmod(0o700)` to `#[cfg(unix)]`; keep `fstatfs(TMPFS_MAGIC)` under `#[cfg(target_os = "linux")]`.
   - Return `Result<(), std::io::Error>` with explicit errors (`ELOOP` for symlink, `ENOTDIR` for non-dir, `PermissionDenied` for foreign owner, `ReadOnlyFilesystem` for `ST_RDONLY`).
   - Parameterize `recursive: bool` (`create_dir_all_0700` for `Explicit`, single-level `DirBuilder` for `AutoTmpfs`) and `require_tmpfs: bool` (`false` for `Explicit`, `true`/`require_tmpfs` for `AutoTmpfs`).
2. **Wire `ShmDirCandidate::Explicit(dir)`** (`root.rs:284-287`) to the shared helper, returning `Err(ConfigError::Io { path: dir, source })` (fail closed), and have `ensure_auto_tmpfs_dir` (`root.rs:519`) delegate to the same helper (`.is_ok()`).
3. **Tests & Verification:**
   - Add tests in `crates/crust-config/src/root.rs`: explicit `shm_dir` as symlink (to dir and dangling) fails with `ConfigError::Io`; explicit `shm_dir` with mode `0o755` tightens to `0o700`; nested relative `[ipc].shm_dir` succeeds at `0o700`; unit test for `verify_dir_owner(uid_a, uid_b)` returning `PermissionDenied`.
   - Run `cargo test -p crust-config` and `cargo clippy --workspace --all-targets -- -D warnings`.

### Fix Plan: Issue #48 (`systemd` `$` handling) — Size: **S** (Requires Brief Confirmation / Re-scope)
1. **Confirm re-scope with issue owner:** Flag that `systemd` does **not** expand `$` or unescape `$$` in `Exec*=` binary paths (`c->path`), so escaping `$` -> `$$` in `bin_str` would break binary paths containing `$`.
2. **Refactor `quote_systemd_arg`** (`bins/crustcomp/src/cmd_systemd.rs:87-101`) to take an explicit context enum (`QuoteContext::{EnvAssignment, ExecBinary, ExecArg}`) — only `ExecArg` (`argv[1..]`, if/when dynamic args are emitted) escapes `$` -> `$$`; `EnvAssignment` and `ExecBinary` leave `$` unchanged and escape `%` -> `%%`. Optionally reject non-absolute `crustcomp_bin` in `render_systemd_unit` so leading `@`/`-`/etc. cannot be parsed as systemd command prefixes.
3. **Tests & Verification:**
   - Update unit tests in `bins/crustcomp/src/cmd_systemd.rs:104-173` covering literal `$` in `Environment=` and `ExecStart=`/`ExecReload=`/`ExecStop=` binary paths (plus `ExecArg` `$$` escaping if helper is tested directly), and validate generated output with `systemd-analyze verify` semantics.
   - Run `cargo test --workspace` and `cargo clippy --workspace --all-targets -- -D warnings`.

---

## 5. Primary Sources Cited

- **Linux man-pages & `systemd` manuals (verified on host running Linux `7.0.0-30-generic`, `systemd 259.5-0ubuntu3.4`):**
  - `systemd.service(5)` (`COMMAND LINES` section: variable expansion `$FOO`/`${FOO}`, `$$`, `:` prefix, first-argument non-variable rule) — [https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html](https://www.freedesktop.org/software/systemd/man/latest/systemd.service.html)
  - `systemd.exec(5)` (`Environment=` section: `$` literal, `%` specifiers active) — [https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html](https://www.freedesktop.org/software/systemd/man/latest/systemd.exec.html)
  - `systemd.syntax(7)` (`QUOTING` section, C-style escapes) — [https://www.freedesktop.org/software/systemd/man/latest/systemd.syntax.html](https://www.freedesktop.org/software/systemd/man/latest/systemd.syntax.html)
  - `systemd.unit(5)` (`SPECIFIERS` section: `%%`) — [https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html](https://www.freedesktop.org/software/systemd/man/latest/systemd.unit.html)
  - `open(2)` / `openat(2)` (`O_NOFOLLOW`, `O_DIRECTORY`, `O_CLOEXEC`, `O_NONBLOCK`, `ELOOP`, `openat()` prefix-race rationale) — [https://man7.org/linux/man-pages/man2/open.2.html](https://man7.org/linux/man-pages/man2/open.2.html)
  - `openat2(2)` (`RESOLVE_NO_SYMLINKS` vs `O_NOFOLLOW` distinction) — [https://man7.org/linux/man-pages/man2/openat2.2.html](https://man7.org/linux/man-pages/man2/openat2.2.html)
  - `fstat(2)` (`stat`, `fstat`, `lstat`) — [https://man7.org/linux/man-pages/man2/fstat.2.html](https://man7.org/linux/man-pages/man2/fstat.2.html)
- **CrustComP repository files & issues:**
  - `crates/crust-config/src/import.rs:16-67, 120-215, 270, 392, 524, 547-658, 801-831, 2063-2173`
  - `crates/crust-config/tests/import_regressions.rs:68-77, 129-155, 206-259`
  - `crates/crust-config/src/root.rs:219-333, 412-539, 786-872`
  - `crates/crust-config/Cargo.toml:8`, `Cargo.lock:539-542, 788-791, 1001-1011, 1288-1295`
  - `bins/crustcomp/src/cmd_import.rs:10-27`
  - `bins/crustcomp/src/cmd_systemd.rs:22-173`
  - `bins/crustcomp/src/cmd_supervisor.rs:974-984`
  - `docs/adr/0005-apache2-clean-room-linux-x86_64.md`, `docs/research/shm-tmpfs-and-overrun.md`, `docs/research/seiscomp-architecture.md`
  - GitHub Issues: `#35`, `#42`, `#43`, `#46`, `#48` (`kroniz-utab/crustcomp`)
- **SeisComP behavioral reference (AGPL oracle only, no source copied):**
  - `/home/utabdev/seis-project/seiscomp/doc/base/concepts/inventory.rst:48-74, 129-191`
  - `/home/utabdev/seis-project/seiscomp/doc/base/getting-started.rst:417-424`
  - `/home/utabdev/seis-project/seiscomp/doc/base/tutorials/addstation.rst:84-108`
  - `/home/utabdev/seis-project/seiscomp/doc/base/management.rst:26-36, 143, 159-161, 446-451`
  - `/home/utabdev/seis-project/seiscomp/doc/base/installation.rst:301`
  - `/home/utabdev/seis-project/seiscomp/src/system/apps/seiscomp/descriptions/seiscomp.rst:103-114, 340-345`
  - `/home/utabdev/seis-project/seiscomp/src/system/apps/seiscomp/seiscomp-control.py:367-392, 927-979, 1500-1503`
  - `/home/utabdev/seis-project/seiscomp/src/system/libs/python/seiscomp/kernel.py:47-48, 80-90, 168-229`
  - `/home/utabdev/seiscomp_work/seiscomp-6.9.2/src/system/apps/config/diskmon.py:16-17`
  - Upstream SeisComP docs: [scinv](https://docs.gempa.de/seiscomp/current/apps/scinv.html), [import_inv](https://docs.gempa.de/seiscomp/current/apps/import_inv.html)
