# Linux SHM Ringbuffer Allocation, `tmpfs` Placement, and Security Hardening

This research note grounds the design for CrustComP Issue #15 / Issue #16 (`crates/crust-ipc/src/shm.rs` and `crates/crust-config/src/root.rs`) in Linux kernel semantics, POSIX/Linux man pages, and the exact pinned crate sources (`libc 0.2.191`, `memmap2 0.9.12`, `tempfile 3.27.0`).

---

## 1. Eliminating Startup Write Amplification in `ShmRingWriter::create`

### 1.1 Why the Current Initialization Path Causes Write Amplification

In `crates/crust-ipc/src/shm.rs:167-180`, `ShmRingWriter::create` currently executes:

1. `tmp.as_file().set_len(total_size_u64)` (`ftruncate(2)`)
2. `MmapOptions::new().len(total_size).map_mut(tmp.as_file())` (`mmap(2)` with `PROT_READ | PROT_WRITE`, `MAP_SHARED` — `memmap2-0.9.12/src/unix.rs:289-306`)
3. `mmap.fill(0)` — faults and dirties every 4 KiB page across the entire ringbuffer (e.g., 17.06 MiB = ~4,368 pages)
4. `mmap.flush()` — invokes `libc::msync(ptr, len, libc::MS_SYNC)` (`memmap2-0.9.12/src/unix.rs:376-391`), blocking until all dirty pages are written back to the backing filesystem (`msync(2)`)
5. `tmp.as_file().sync_all()` — invokes `fsync(2)`, forcing an additional synchronous storage flush of file data and metadata before `tmp.persist(&path)`

For an ephemeral IPC ringbuffer, crash durability is unnecessary:
- **Coherency does not require `msync` or `fsync`:** Under `MAP_SHARED`, modifications to the mapping are immediately visible to all other processes mapping the same inode through the unified Linux page cache (`mmap(2)`). Ordering between `ShmRingWriter` and `ShmRingReader` is enforced by `AtomicU64` `Release`/`Acquire` operations and fences (`crates/crust-ipc/src/shm.rs:207-237, 349-411`), not storage flushes.

### 1.2 Does `ftruncate` / `File::set_len` Alone Guarantee Zero-Filled Reads?

- **Logical zero-fill: Yes.** Both POSIX.1-2024 (XSI) and Linux `truncate(2)` specify that when `ftruncate()` extends a regular file beyond its previous size, *"the extended part reads as null bytes (`'\0'`)"* on native Linux filesystems including `ext4` and `tmpfs`. Because `ShmRingWriter::create` operates on a newly created zero-length `NamedTempFile`, every byte in `[0, total_size)` logically reads as `0` without `mmap.fill(0)`. All slot generation tags start at `0`, which can never collide with `writing_tag(seq) = seq * 2 + 1 >= 1` or `committed_tag(seq) = (seq + 1) * 2 >= 2`.
- **Physical allocation: No (sparse file).** `ftruncate` updates only `st_size` and leaves the file sparse (`st_blocks == 0`). Verified empirically on Linux 7.0 (`tmpfs` `/dev/shm`): `ftruncate(fd, 17_825_792)` leaves `st_blocks = 0` (0 bytes allocated).

### 1.3 Exact `SIGBUS` Risks of Sparse `MAP_SHARED` Mappings

Relying solely on `ftruncate` defers block/page allocation until the first CPU store into each unallocated 4 KiB page inside `ShmRingWriter::write_frame`:

| Failure Condition | Kernel Fault Path | Process Outcome | Primary Source |
| :--- | :--- | :--- | :--- |
| **`ext4` out of space (`ENOSPC`)** on write to sparse `MAP_SHARED` page | `ext4_page_mkwrite` attempts block allocation, fails with `-ENOSPC`, returns `VM_FAULT_SIGBUS` | **`SIGBUS`** terminates writer mid-stream | Linux `fs/ext4/inode.c`; `mmap(2)` |
| **`tmpfs` mount quota (`size=` / `max_blocks`, default 50% RAM) exhausted** on write to sparse page | `shmem_fault` -> `shmem_get_folio` fails `shmem_acct_blocks` with `-ENOSPC` (deliberately avoiding global OOM) -> `VM_FAULT_SIGBUS` | **`SIGBUS`** terminates writer mid-stream | Linux `mm/shmem.c`; `tmpfs(5)` |
| **cgroup v2 `memory.max` exhausted** on `tmpfs` page fault | `tmpfs`/`shmem` folios are charged to the faulting process's memory cgroup; failed reclaim normally invokes the **cgroup OOM killer** (`SIGKILL`), except specific atomic/hugetlb paths that return `VM_FAULT_SIGBUS` | **Cgroup OOM kill** (or `SIGBUS` on hugetlb/atomic fault) | Linux cgroup v2 `mm/memcontrol.c`, `mm/shmem.c` |
| **Concurrent truncation below mapped offset** | Access to a page beyond current `i_size` | **`SIGBUS`** | `mmap(2)` (`SIGBUS` section) |

CrustComP already prevents concurrent-truncation `SIGBUS` for active readers by initializing a fresh `NamedTempFile` and atomically replacing the target path via `rename(2)` (`tmp.persist(&path)`), so existing readers retain their mapping on the old unlinked inode.

### 1.4 `fallocate(fd, 0, 0, len)` on `ext4` and `tmpfs` vs. `posix_fallocate`

Using the Linux-specific `fallocate(2)` syscall with `mode = 0` (`libc::fallocate(fd, 0, 0, len)`):

- **Contract (`fallocate(2)`):** Allocates space for `[0, len)`, extends `st_size` to `len` if smaller, guarantees reads of unwritten regions return zeroes, and guarantees subsequent writes in `[0, len)` will not fail due to `ENOSPC`.
- **Behavior on `ext4`:** `ext4_fallocate` (`fs/ext4/extents.c`) passes `EXT4_GET_BLOCKS_CREATE_UNWRIT_EXT` to `ext4_map_blocks`, recording **unwritten extents** in the extent tree. It reserves physical disk blocks via metadata only—**zero 17 MiB zero-payload data writes are issued to the SSD**. Reads from unwritten extents return zeroes; subsequent writes convert the extent to written. *(Caveat: if a filesystem is already near 100% full, splitting an unwritten extent during partial writes can still require extra extent-tree metadata blocks.)*
- **Behavior on `tmpfs`:** Supported since Linux 3.5 (`fallocate(2)`). `shmem_fallocate` (`mm/shmem.c`) reserves `max_blocks` quota and eagerly allocates zeroed folios in the page cache via `shmem_get_folio(..., SGP_FALLOC)`.
  - Verified empirically on Linux 7.0 (`/dev/shm`, `tmpfs`): `fallocate(fd, 0, 0, 17_825_792)` immediately sets `st_size = 17_825_792` and `st_blocks * 512 = 17_825_792`, reads back as zeroes, and produces **`delta_write_bytes = 0` and `delta_wchar = 0`** in `/proc/self/io` (zero storage I/O).
  - *Trade-off to note:* On `tmpfs`, `fallocate` commits the full ringbuffer size against RAM/`Shmem`, `tmpfs` `size=`, and cgroup `memory.current` up front—which is desirable because capacity exhaustion fails deterministically at `ShmRingWriter::create` with `ENOSPC` instead of crashing mid-acquisition with `SIGBUS`.

#### Why Raw `libc::fallocate` Must Be Used Instead of `libc::posix_fallocate`

Per `posix_fallocate(3)` (`CAVEATS`) and glibc's `sysdeps/posix/posix_fallocate.c` (glibc BZ #15661, #18515):

1. **Silent user-space zero-writing fallback in glibc:** When the kernel's `fallocate(2)` returns `EOPNOTSUPP` or `ENOSYS` (e.g., certain FUSE, NFSv3, or virtual filesystems), glibc emulates `posix_fallocate` by querying `fstatfs` for `f_bsize` and looping `pwrite()` with null bytes across every filesystem block in the range. That reintroduces full-size synchronous block writes—the exact write amplification Issue #16 eliminates. (By contrast, musl returns `EOPNOTSUPP` without emulation.)
2. **Non-MT-safe fallback races:** `posix_fallocate(3)` explicitly warns that glibc's emulation is not thread-safe and can overwrite concurrent writes with zeroes or mis-size files under concurrent extension.
3. **Different error-return convention:** `posix_fallocate(3)` returns a positive error number directly without setting `errno`, whereas `fallocate(2)` returns `0` on success or `-1` with `errno` set.

#### Required Error-Handling Pattern for `libc::fallocate`

```text
1. Convert `total_size` to `libc::off_t` (checked via `try_from`; `off_t` is `i64` on 64-bit Linux).
2. Loop `libc::fallocate(fd, 0, 0, len)`:
   - Return `0`           -> space reserved AND `st_size == len`; proceed to `mmap`.
   - `errno == EINTR`     -> retry (`fallocate(2)` documents `EINTR` on caught signal).
   - `errno == EOPNOTSUPP || errno == ENOSYS`
                          -> fall back to `file.set_len(total_size_u64)` (sparse file, no zero-fill loop).
   - Any other error (`ENOSPC`, `EFBIG`, `EIO`, `EPERM`, `EBADF`, `EINVAL`)
                          -> propagate error immediately; never silently ignore `ENOSPC`.
3. Map with `MmapOptions::new().len(total_size).map_mut(file)` and write ONLY the 64-byte header
   (magic, version, slot_count, slot_data_capacity, and explicit zeroing of bytes 16..64 including
   `write_seq = 0`). Do NOT call `mmap.fill(0)`, `mmap.flush()`, or `sync_all()`.
```

*(Note on `cfg` portability: `libc::fallocate` is Linux/Android-only (`libc-0.2.191/src/unix/linux_like/linux/mod.rs:3502`); non-Linux targets fall back directly to `file.set_len(total_size_u64)`.)*

---

## 2. `MAP_SHARED` Dirty-Page Writeback (`ext4` vs. `tmpfs`) and `statfs` Detection

### 2.1 Why Removing Startup Flushes Alone Is Insufficient on `ext4`

Even with startup `mmap.fill(0)`, `mmap.flush()`, and `sync_all()` removed, a disk-backed `MAP_SHARED` ringbuffer on `ext4` still generates continuous background SSD writeback:

- Every `ShmRingWriter::write_frame` store dirties pages in the kernel page cache.
- Kernel writeback threads (`bdi_writeback`) wake periodically every `vm.dirty_writeback_centisecs` (default `500` = **5 s**; verified on host `/proc/sys/vm/dirty_writeback_centisecs`) and flush pages dirty longer than `vm.dirty_expire_centisecs` (default `3000` = **30 s**; verified on host), or immediately when dirty memory exceeds `vm.dirty_background_ratio` (`10%`) / `vm.dirty_ratio` (`20%`) (Linux `Documentation/admin-guide/sysctl/vm.rst`).
- Because a live seismic ringbuffer continually re-dirties its 17 MiB slot pages, `ext4` repeatedly flushes ephemeral IPC traffic to the block device (accounting for the 18.5–48.5 MiB runtime writebacks and 3–4.6 s SSD queue stalls observed in Issue #15).

By contrast, **`tmpfs`** (`/dev/shm`, `tmpfs(5)`):
- Is backed purely by virtual memory (page cache / `Shmem`) with **no backing block device**.
- Does **not** participate in periodic `bdi_writeback` disk writeout (`dirty_writeback_centisecs` / `dirty_expire_centisecs`), eliminating steady-state SSD write amplification.
- *Swap caveat (`tmpfs(5)`):* Unlike legacy `ramfs`, `tmpfs` pages can be paged out to swap space under host memory pressure unless the mount uses the `noswap` option (since Linux 6.4) or swap is disabled.

### 2.2 Reliable `tmpfs` Detection via `libc::statfs` / `libc::fstatfs`

Per `statfs(2)`, `statfs()` / `fstatfs()` populates `struct statfs` whose `f_type` field equals `TMPFS_MAGIC` (`0x01021994`) for `tmpfs` mounts.

- **Prefer `fstatfs(dir_fd)` over `statfs(path)` when validating an opened directory FD:** avoids TOCTOU mount/symlink swaps between path check and use.
- **Check read-only mounts:** `statfs.f_flags & libc::ST_RDONLY != 0` indicates a read-only mount (`statfs(2)`), in addition to verifying actual write/create access when creating the per-UID subdirectory.

#### Critical Cross-Target `libc` Type Pitfall (`statfs::f_type` vs. `libc::TMPFS_MAGIC`)

Inspecting `libc-0.2.191` directly reveals a type mismatch between `statfs::f_type` and `libc::TMPFS_MAGIC` on `musl` (and Android):

| Target | `statfs::f_type` | `libc::TMPFS_MAGIC` | `libc-0.2.191` Source |
| :--- | :--- | :--- | :--- |
| `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | `__fsword_t` (`i64`) | `c_long` (`i64`) | `linux/gnu/b64/{x86_64,aarch64}/mod.rs`, `linux/gnu/b64/mod.rs:25`, `linux_like/mod.rs:1573` |
| `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` | **`c_ulong` (`u64`)** | **`c_long` (`i64`)** | `linux/musl/mod.rs:353`, `linux_like/mod.rs:1573` |
| 32-bit `linux-gnu` (e.g., `i686`) | `__fsword_t` (`i32`) | `c_long` (`i32`) | `linux/gnu/b32/mod.rs:11`, `linux_like/mod.rs:1573` |
| `s390x-unknown-linux-{gnu,musl}` | `c_uint` (`u32`) | `c_uint` (`u32`) | `linux/{gnu,musl}/b64/s390x.rs`, `linux_like/mod.rs:1628` |

**Implication:** Writing `st.f_type == libc::TMPFS_MAGIC` compiles on `x86_64-unknown-linux-gnu` but **fails to compile on `x86_64-unknown-linux-musl`** (`u64` vs. `i64`). Always cast both sides to a common width:

```rust
#[allow(clippy::unnecessary_cast)]
let is_tmpfs = (st.f_type as u64) == (libc::TMPFS_MAGIC as u64);
```

Because `TMPFS_MAGIC = 0x0102_1994` has bit 31 clear, widening from `i32`, `u32`, `i64`, or `u64` to `u64` (or `i64`) never sign-extends negatively and is safe on every Linux architecture/libc combination.

---

## 3. Security Hardening for Per-UID Subdirectories Under `/dev/shm`

### 3.1 Threat Model on World-Writable `/dev/shm`

`/dev/shm` is mounted `drwxrwxrwt` (`01777`, world-writable with sticky bit `S_ISVTX`; verified on host). Per `inode(7)`:
- The sticky bit prevents another unprivileged user from renaming or deleting a directory owned by our UID once created.
- However, before CrustComP runs, another local user can **pre-create** a predictable path `/dev/shm/crustcomp-<uid>-<hash>` as either:
  1. A **symlink** pointing to a location owned by the victim (symlink-following / clobber attack), or
  2. A **squatted directory** owned by the attacker (allowing the attacker to inspect or manipulate files placed inside).
- While Linux `/proc/sys/fs/protected_symlinks = 1` (`proc_sys_fs(5)`, enabled on this host) blocks following a foreign-owned symlink inside a sticky world-writable directory, it is a host sysctl that may be `0` in minimal containers/custom kernels, and it does **not** prevent foreign-owned directory squatting.

### 3.2 Hardened Directory Creation and Validation Sequence

When creating/validating `/dev/shm/crustcomp-<uid>-<fnv1a64_hex>` (and any user-configured `shm_dir`):

1. **Create atomically with mode `0o700`:**
   - Use `DirBuilder::new().mode(0o700).create(&dir)` (`mkdir(2)` with `0o700`), never `create_dir` followed by `set_permissions` (which leaves a race window at `0o755 & ~umask`).
   - Do **not** use `create_dir_all` blindly inside `/dev/shm` without validating the leaf; `/dev/shm` must already exist as a `tmpfs` mountpoint.
2. **Validate without following symlinks (`lstat` / `O_NOFOLLOW`):**
   - Inspect via `fs::symlink_metadata(&dir)` (`lstat(2)`) — or, to eliminate path-re-resolution TOCTOU entirely, open the directory with `open(path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` (`open(2)`) and call `fstat(fd)` + `fstatfs(fd)`.
   - Verify all four invariants:
     - **Not a symlink & is a directory:** `!meta.file_type().is_symlink() && meta.is_dir()` (enforced atomically by `O_DIRECTORY | O_NOFOLLOW`, which fails with `ELOOP` on symlinks and `ENOTDIR` on non-directories).
     - **Owner matches effective UID:** `meta.uid() == unsafe { libc::geteuid() }` (`MetadataExt::uid()`, `geteuid(2)`). Reject foreign-owned directories; fall back to `$CRUSTCOMP_ROOT/var/run` or return a clear error.
     - **Mode restricted to `0o700`:** Check `(meta.mode() & 0o777) == 0o700`. Only **after** verifying non-symlink and `st_uid == geteuid()`, tighten overly broad permissions (`fchmod(fd, 0o700)` preferred over `chmod(path, 0o700)` because `chmod(2)` follows symlinks).
     - **Filesystem is writable `tmpfs`** (for the automatic `/dev/shm` candidate): `fstatfs(fd)` confirms `f_type == TMPFS_MAGIC` and `(f_flags & ST_RDONLY) == 0`.
3. **Backing file mode `0o600`:**
   - Verified in `tempfile-3.27.0/src/file/imp/unix.rs:13-27`: `NamedTempFile::new_in(parent)` opens files with `O_RDWR | O_CREAT | O_EXCL` (`create_new(true)`) and explicit `.mode(0o600)`.
   - Because `O_CREAT | O_EXCL` rejects any existing path including a dangling symlink (`open(2)`), and `0o600` is applied at creation time (not post-hoc `chmod`), backing files are never world- or group-readable even under `umask 0000`.
4. **Same-filesystem atomic `persist()` / `rename()` semantics:**
   - Verified in `tempfile-3.27.0/src/file/imp/unix.rs:94-96`: `NamedTempFile::persist(&path)` calls `rename(old_path, new_path)`.
   - Per `rename(2)`:
     - Replacing an existing `.shm` file is **atomic**—concurrent readers see either the old complete inode or the new complete inode, never an empty or partially initialized file, and existing reader `mmap`s keep their old inode without `SIGBUS`.
     - `old_path` and `new_path` **must be on the same mounted filesystem**, or `rename(2)` fails with `EXDEV`. Creating the `NamedTempFile` in `path.parent()` (`NamedTempFile::new_in(parent)`) guarantees same-mount atomicity for both `/dev/shm/crustcomp-...` and `var/run/`.
     - If `new_path` happens to be a symlink, `rename(2)` atomically replaces the symlink entry itself rather than following it. For `ShmRingReader::open` on explicit `shm:///abs/path` URIs, using `O_NOFOLLOW` (via `OpenOptionsExt::custom_flags(libc::O_NOFOLLOW)`) or rejecting symlinks via `symlink_metadata` prevents symlink redirection on read as well.

---

## 4. Primary Sources Cited

- Linux man-pages 6.17 (installed locally on host running Linux `7.0.0-30-generic`, glibc `2.43`):
  - `truncate(2)` (`ftruncate` zero-filled extension semantics)
  - `fallocate(2)` (`mode = 0` allocation, `EINTR`, `ENOSPC`, `EOPNOTSUPP`, `ENOSYS`, `tmpfs` since Linux 3.5)
  - `posix_fallocate(3)` (glibc fallback emulation `CAVEATS`, non-MT-safety, return convention vs. `errno`)
  - `mmap(2)` (`MAP_SHARED` coherency, `SIGBUS` on truncation/backing failure)
  - `msync(2)` (`MS_SYNC` synchronous writeback)
  - `statfs(2)` (`struct statfs`, `TMPFS_MAGIC = 0x01021994`, `ST_RDONLY`, `fstatfs`)
  - `tmpfs(5)` (`size=50%` default, `max_blocks`, swap / `noswap` since Linux 6.4, `Shmem` accounting)
  - `rename(2)` (atomic replacement, open-FD/inode preservation, `EXDEV` cross-mount error, symlink replacement)
  - `open(2)` (`O_NOFOLLOW`, `O_DIRECTORY`, `O_CREAT | O_EXCL` symlink refusal)
  - `inode(7)` (sticky bit `S_ISVTX` semantics on world-writable directories)
  - `proc_sys_fs(5)` (`/proc/sys/fs/protected_symlinks`, `/proc/sys/fs/protected_regular`)
- Linux kernel documentation & source behavior:
  - `fs/ext4/extents.c` (`ext4_fallocate`, `EXT4_GET_BLOCKS_CREATE_UNWRIT_EXT`), `fs/ext4/inode.c` (`ext4_page_mkwrite` -> `VM_FAULT_SIGBUS` on `ENOSPC`)
  - `mm/shmem.c` (`shmem_fallocate`, `shmem_get_folio` / `SGP_FALLOC`, `shmem_acct_blocks` -> `-ENOSPC` -> `VM_FAULT_SIGBUS`)
  - `Documentation/admin-guide/sysctl/vm.rst` (`dirty_writeback_centisecs`, `dirty_expire_centisecs`, `dirty_background_ratio`, `dirty_ratio`)
- glibc source / Bugzilla:
  - `sysdeps/posix/posix_fallocate.c` (fallback `pwrite` zero-byte loop on `EOPNOTSUPP`; BZ #15661, #18515)
- Local Cargo crate sources in workspace lock/registry:
  - `libc-0.2.191`: `src/unix/linux_like/mod.rs:1573,1628,1945`, `src/unix/linux_like/linux/mod.rs:3502,3504`, `src/unix/linux_like/linux/gnu/b64/{mod.rs,x86_64/mod.rs,aarch64/mod.rs,s390x.rs}`, `src/unix/linux_like/linux/gnu/b32/mod.rs`, `src/unix/linux_like/linux/musl/{mod.rs,b64/s390x.rs}`
  - `memmap2-0.9.12`: `src/lib.rs:1210-1213`, `src/unix.rs:289-306,376-391`
  - `tempfile-3.27.0`: `src/file/imp/unix.rs:13-27,94-96`
- CrustComP repository files:
  - `crates/crust-ipc/src/shm.rs:140-241,260-420`
  - `crates/crust-config/src/root.rs:215-260`
