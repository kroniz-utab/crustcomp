# Installing CrustComP from Zero

This guide walks through installing the CrustComP core platform (`crustcomp` CLI and `crustcompd` **Supervisor**) on a fresh Linux `x86_64` host, initializing `$CRUSTCOMP_ROOT`, verifying the installation, and optionally configuring `systemd`.

## 1. System Requirements

CrustComP core supports **Linux `x86_64`** (`x86_64` / `amd64`, target triple `x86_64-unknown-linux-musl`). The installer exits with an error on other operating systems or CPU architectures.

The release binary is statically linked, so it does not depend on the distribution's C library. CI starts and stops `crustcompd` with it on Alpine 3, Debian 11, Ubuntu 24.04, AlmaLinux 8, CentOS 7 and openSUSE Leap 15. Those runs share one modern kernel, so they do not test older kernel versions.

### Required for Prebuilt Binary Installation

- `bash` (on Alpine: `apk add bash curl`)
- `curl`
- `tar`
- `sha256sum` (verifies the release archive; a source build does not need it)

### Additional Requirements for Building from Source

A source build (`--from-source`, `--source-dir`, or a `--branch` other than `stable`) also needs:

- **A C linker (`cc`, `gcc`, or `clang`):**
  - Debian / Ubuntu: `sudo apt-get update && sudo apt-get install -y curl tar build-essential`
  - RHEL / Fedora / Rocky: `sudo dnf install -y curl tar gcc`
- **Rust toolchain (`cargo` supporting Rust edition `2024`):** If `cargo` is not already installed, [install.sh](../../install.sh) installs a minimal `rustup` toolchain (`--profile minimal`) automatically unless `--no-rustup` is passed.

---

## 2. Method 1: One-Line Installer (Recommended)

Run the official installer script from the repository:

```bash
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | bash
```

This installs the binary of the newest [GitHub release](https://github.com/kroniz-utab/crustcomp/releases). To build the `development` branch from source, pass `--branch development`.

`install.sh` (with [`--system`](#install-as-a-system-service), steps 3 to 5 differ):

1. On the `stable` branch (the default) or with `--version <tag>` (without `--from-source`), downloads the `crustcomp-<version>-x86_64-unknown-linux-musl.tar.gz` archive of the newest release (or of `<tag>`). It installs the archive only after verifying its SHA-256. If the release cannot be looked up or downloaded, or `sha256sum` is missing, it stops with nothing installed and names `--from-source`.
2. Builds from source only with `--from-source` or `--source-dir`, on a `--branch` other than `stable`, or when the repository has no release at all (it says so). It runs `cargo build --release --locked --bin crustcomp` with `CRUSTCOMP_BUILD_VERSION` set for the channel or tag.
3. Atomically installs the `crustcomp` binary with mode `0755` into both `$CRUSTCOMP_ROOT/bin/crustcomp` and `$BIN_DIR/crustcomp`. It stops before this if `$CRUSTCOMP_ROOT` exists and belongs to another user. When the release archive carries third-party license texts, they are kept beside each copy as `crustcomp.THIRD-PARTY-LICENSES.txt` (mode `0644`); older releases and source builds have no such file.
4. Runs `crustcomp --root "$CRUSTCOMP_ROOT" init`, which also [registers the official catalog](#8-installing-plugins).
5. Appends `$BIN_DIR` to `~/.profile`, `~/.bashrc`, and `~/.zshrc` when `$BIN_DIR` is not already in `PATH`.
6. Verifies the installation by running `crustcomp version` and `crustcomp help`.

### Common Installer Invocations

```bash
# Install the latest stable release
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | bash

# Build the development branch from source
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/development/install.sh | bash -s -- --branch development

# Install a specific release
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | bash -s -- --version v0.1.0

# Force building from source instead of checking prebuilt releases
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | bash -s -- --from-source

# System service (user crustcomp, root /var/lib/crustcomp)
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | sudo bash -s -- --system

# Custom root directory and binary path
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | bash -s -- \
  --root "$HOME/seismic/crustcomp" \
  --bin-dir "$HOME/bin"
```

### Installer Flags and Environment Variables

| CLI Flag | Environment Variable | Default | Behavior |
| :--- | :--- | :--- | :--- |
| `--branch <name>` | `CRUSTCOMP_BRANCH` | `stable` | Git branch used when building from source (non-`stable` branches skip `/releases/latest` unless `--version` is passed) |
| `--version <tag>` | `CRUSTCOMP_VERSION` | Latest release (on `stable`) | Release tag to download; with `--from-source`, the tag to build |
| `--from-source` | _(none)_ | Off (`0`) | Skip release lookup and build `--release --locked` from source |
| `--source-dir <path>` | `CRUSTCOMP_SRC_DIR` | _(unset)_ | Build and install from an existing local checkout (implies `--from-source`) |
| `--system` | _(none)_ | Off (`0`) | [Install as a system service](#install-as-a-system-service): as `root` on a systemd host; cannot be combined with `--root` or `--bin-dir`, and their variables are ignored |
| `--root <path>` | `CRUSTCOMP_ROOT` | `~/.crustcomp` | Target `$CRUSTCOMP_ROOT` directory |
| `--bin-dir <path>` | `CRUSTCOMP_BIN_DIR` | `~/.local/bin` (`root`: `/usr/local/bin`) | Target directory for the `crustcomp` command |
| `--no-init` | _(none)_ | Off (`0`) | Skip running `crustcomp init` after installing the binary |
| `--no-modify-path` | _(none)_ | Off (`0`) | Do not append `$BIN_DIR` to `~/.profile`, `~/.bashrc`, or `~/.zshrc` |
| `--no-rustup` | _(none)_ | Off (`0`) | Fail instead of installing Rust via `rustup` when `cargo` is missing |
| `-h`, `--help` | _(none)_ | _(none)_ | Print usage help and exit |

You can also export `CRUSTCOMP_BUILD_VERSION` before running `install.sh` (or `cargo build`) to pin an explicit display version string such as `0.1.0-nightly.2`.

---

## 3. Method 2: Installing from a Local Source Checkout

If you have cloned the repository or want to build directly from source on the machine:

```bash
git clone https://github.com/kroniz-utab/crustcomp.git
cd crustcomp
./install.sh --source-dir .
```

In a checkout of the `development` branch, add `--branch development`, so that `crustcomp version` shows `-dev`. You can combine `--source-dir .` with `--root` and `--bin-dir`, for example:

```bash
./install.sh --source-dir . --root /opt/crustcomp-data --bin-dir /usr/local/bin
```

### Manual Cargo Build (Without `install.sh`)

If you prefer manual installation without running `install.sh`:

```bash
cargo build --release --locked --bin crustcomp
install -Dm0755 target/release/crustcomp "$HOME/.local/bin/crustcomp"
install -Dm0755 target/release/crustcomp "$HOME/.crustcomp/bin/crustcomp"
crustcomp init
```

### Release Channels and Version Format

CrustComP build version strings follow the convention defined in [docs/agents/versioning.md](../agents/versioning.md):

- `development` branch builds: `<x.y.z>-dev` (further builds add a number, for example `0.1.0-dev.2`)
- `nightly` branch builds: `<x.y.z>-nightly` (for example `0.1.0-nightly.2`)
- `stable` branch builds: `<x.y.z>` (for example `0.1.0`), published as [GitHub Releases](https://github.com/kroniz-utab/crustcomp/releases) with a changelog

At compile time, setting `CRUSTCOMP_BUILD_VERSION` overrides the version string reported by `crustcomp version` (when unset, `CARGO_PKG_VERSION` from [Cargo.toml](../../Cargo.toml) is used). When `install.sh` builds from source, it preserves any non-empty caller-supplied `CRUSTCOMP_BUILD_VERSION`, otherwise derives the version from `--version <tag>` (stripping a leading `v`), or maps `--branch development` to `<x.y.z>-dev`, `--branch nightly` to `<x.y.z>-nightly`, and leaves `CRUSTCOMP_BUILD_VERSION` unset for `stable`.

---

## 4. Initializing `$CRUSTCOMP_ROOT` and Shell Setup

If your shell did not already have `~/.local/bin` on `PATH` during installation, reload your profile or export `PATH` in your current session:

```bash
export PATH="$HOME/.local/bin:$PATH"
```

To initialize a new root directory manually (or when `--no-init` was passed):

```bash
# Initialize $CRUSTCOMP_ROOT, or the root found by the lookup order (guide 02, section 1)
crustcomp init

# Or initialize an explicit directory
crustcomp --root /srv/crustcomp init
```

`crustcomp init` is idempotent:

- Creates missing subdirectories (`bin/`, `plugins/`, `etc/...`, `var/...`).
- Enforces `0700` permissions on `var/run/`.
- Writes the default `etc/global.toml` only if it does not already exist; existing `etc/global.toml` files are never overwritten.
- Registers the official catalog as the Marketplace `official` only if `etc/marketplaces.toml` does not exist yet. This needs no network. After `crustcomp marketplace remove official`, `init` does not add it again.

If you use a non-default root path in daily operations, export `CRUSTCOMP_ROOT` in your shell profile or `systemd` environment so every `crustcomp` command targets that directory automatically:

```bash
export CRUSTCOMP_ROOT="/srv/crustcomp"
```

---

## 5. Verifying the Installation

Run the following checks to confirm the binary and directory tree are ready:

```bash
crustcomp version
crustcomp help
crustcomp status
```

Expected behavior on a fresh host:

- `crustcomp version` prints `crustcomp <version>`.
- `crustcomp help` prints the available core subcommands.
- `crustcomp status` prints `crustcompd: stopped`.

Inspect the initialized root and starter global configuration:

```bash
ls -la "${CRUSTCOMP_ROOT:-$HOME/.crustcomp}"
cat "${CRUSTCOMP_ROOT:-$HOME/.crustcomp}/etc/global.toml"
```

The newly created `etc/global.toml` contains:

```toml
[node]
id = "default"

[inventory]
source = "files"
read_mode = "rkyv"

[logging]
level = "info"
```

---

## 6. Setting Up `systemd` for `crustcompd` (Optional)

For a system service, the installer does everything with `--system` (see [Install as a System Service](#install-as-a-system-service)). CrustComP generates a ready-to-use `systemd` unit file (`crustcompd.service`) pinned to the resolved `$CRUSTCOMP_ROOT` and the current `crustcomp` executable path.

### Preview the Unit File

```bash
crustcomp systemd generate
```

The preview of the system unit needs the user `crustcomp` (see [Install as a System Service](#install-as-a-system-service)). Its output looks like this:

```ini
[Unit]
Description=CrustComP Supervisor Daemon (crustcompd)
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=crustcomp
Group=crustcomp
NoNewPrivileges=yes
ProtectSystem=full
UMask=0077
Environment="CRUSTCOMP_ROOT=/var/lib/crustcomp"
ExecStart=/usr/local/bin/crustcomp start --foreground
ExecReload=/usr/local/bin/crustcomp reload
ExecStop=/usr/local/bin/crustcomp stop
Restart=on-failure
RestartSec=2

[Install]
WantedBy=multi-user.target
```

### Install as a System Service

The system unit runs `crustcompd` and its Plugins as the unprivileged user `crustcomp`. `ProtectSystem=full` makes `/usr`, `/boot` and `/etc` read-only for them. Any other directory they write to, such as an archive outside the root, must be writable by `crustcomp`.

```bash
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | sudo bash -s -- --system
```

This needs a running systemd. It takes `--branch`, `--version` and `--from-source` like a normal install, but not `--root` or `--bin-dir`. Every check runs before the host is changed; only a source build may first install Rust for `root` with `rustup`. Then it:

1. Creates the system user and group `crustcomp`, if missing.
2. Creates `/var/lib/crustcomp`, owned by `crustcomp`. An existing one must already belong to `crustcomp`.
3. Installs the binary to `/usr/local/bin/crustcomp` only, owned by `root`. There is no copy in the root directory, because the service user could replace it.
4. Runs `crustcomp init` as `crustcomp` (unless `--no-init`). An existing configuration is kept.
5. Writes `/etc/systemd/system/crustcompd.service` and runs `systemctl daemon-reload`.

Nothing is enabled or started, and the installer does not change shell profiles. Install and enable at least one Plugin (see [Installing Plugins](#8-installing-plugins)), because `crustcompd` does not start without one, then start the service:

```bash
sudo -u crustcomp /usr/local/bin/crustcomp --root /var/lib/crustcomp plugin search
sudo -u crustcomp /usr/local/bin/crustcomp --root /var/lib/crustcomp plugin install --bundle acquisition
sudo -u crustcomp /usr/local/bin/crustcomp --root /var/lib/crustcomp enable seedcrust crustarc crust-watcher
sudo systemctl enable --now crustcompd.service
sudo systemctl status crustcompd.service
```

Run later commands for this root as the same user, for example `sudo -u crustcomp /usr/local/bin/crustcomp --root /var/lib/crustcomp status`.

#### Another Root Directory

To run the service from another directory, such as `/srv/crustcomp`, run the installer above first. Then prepare the directory and set it in the drop-in file described below, which an upgrade keeps:

```bash
sudo mkdir -p /srv/crustcomp
sudo chown -R crustcomp:crustcomp /srv/crustcomp
sudo -u crustcomp /usr/local/bin/crustcomp --root /srv/crustcomp init
sudo systemctl edit crustcompd.service   # add: [Service] and Environment="CRUSTCOMP_ROOT=/srv/crustcomp"
```

Use `--root /srv/crustcomp` in every later `crustcomp` command, also where this guide and the installer print `/var/lib/crustcomp`.

#### Extra Permissions

Grant what a Plugin needs in a drop-in file, so that generating the unit again keeps it. Add only the lines you need to `/etc/systemd/system/crustcompd.service.d/override.conf` (`sudo systemctl edit crustcompd.service` opens it):

```ini
[Service]
# Serial devices such as /dev/ttyUSB0
SupplementaryGroups=dialout
# Ports below 1024 (needs systemd 229 or newer)
AmbientCapabilities=CAP_NET_BIND_SERVICE
```

Then run `sudo systemctl daemon-reload && sudo systemctl restart crustcompd.service`.

#### Log Rotation

CrustComP does not rotate `var/log/*.log`. With `logrotate`, create `/etc/logrotate.d/crustcomp`:

```text
/var/lib/crustcomp/var/log/*.log {
    su crustcomp crustcomp
    weekly
    rotate 8
    compress
    missingok
    notifempty
    copytruncate
}
```

`su` is needed because the directory belongs to `crustcomp`. `copytruncate` keeps the file that the **Supervisor** and its Plugins hold open, so nothing has to be restarted; lines written between the copy and the truncation are lost.

### Install as a User Service

Pass `--user` to target `WantedBy=default.target` instead of `multi-user.target`. The user unit has no `User=`, `Group=` or `ProtectSystem=` line, only `NoNewPrivileges=yes`:

```bash
crustcomp systemd generate --user --out "$HOME/.config/systemd/user"
systemctl --user daemon-reload
systemctl --user enable --now crustcompd.service
systemctl --user status crustcompd.service
```

---

## 7. Upgrading and Uninstalling CrustComP Core

### Upgrading

For a system install, run the installer again and restart the service. The configuration is kept. The unit file is written again, so keep your own changes in a drop-in file.

```bash
curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | sudo bash -s -- --system
sudo systemctl restart crustcompd.service
```

For a per-user install:

1. Stop the running **Supervisor** cleanly before replacing the binary:

   ```bash
   crustcomp stop
   ```

2. Re-run `install.sh` with your target channel, version, or `--source-dir`:

   ```bash
   curl -fsSL https://raw.githubusercontent.com/kroniz-utab/crustcomp/stable/install.sh | bash
   ```

   Because `crustcomp init` preserves existing `etc/global.toml`, `etc/plugins/`, `etc/bindings/`, and `etc/inventory/` files, your configuration stays intact.

3. Verify the updated binary and restart `crustcompd`:

   ```bash
   crustcomp version
   crustcomp start
   crustcomp status
   ```

### Uninstalling

The shared memory directory of a root, `/dev/shm/crustcomp-<uid>-<hash>`, is not removed by these steps: it stays, with the waveforms in it, until the next reboot. To remove it sooner, note its path while `seedcrust` still runs (`<pid>` is the `seedcrust` pid in `crustcomp status`; run this as the user that owns the root):

```bash
grep -o '/dev/shm/crustcomp-[^/]*' /proc/<pid>/maps | sort -u
```

After everything is stopped, delete that one directory. Do not delete by pattern: other roots of the same user have their own `crustcomp-*` directory.

For a system install (back up `/var/lib/crustcomp/etc/` first if you want to keep it):

```bash
sudo systemctl disable --now crustcompd.service
sudo rm -rf /etc/systemd/system/crustcompd.service /etc/systemd/system/crustcompd.service.d
sudo systemctl daemon-reload
sudo rm -f /usr/local/bin/crustcomp /usr/local/bin/crustcomp.THIRD-PARTY-LICENSES.txt /etc/logrotate.d/crustcomp
sudo rm -rf /var/lib/crustcomp
sudo userdel crustcomp
```

For a per-user install:

1. Stop `crustcompd` and remove the user unit, if you installed one:

   ```bash
   crustcomp stop
   # If using a user unit:
   # systemctl --user disable --now crustcompd.service
   # rm -f ~/.config/systemd/user/crustcompd.service && systemctl --user daemon-reload
   ```

2. Back up `$CRUSTCOMP_ROOT/etc/` if you want to keep your TOML configuration and **Inventory** files.
3. Remove the binary and root directory:

   ```bash
   rm -f "${HOME}/.local/bin/crustcomp" "${HOME}/.local/bin/crustcomp.THIRD-PARTY-LICENSES.txt"
   rm -rf "${CRUSTCOMP_ROOT:-$HOME/.crustcomp}"
   ```

---

## 8. Installing Plugins

Every Plugin must meet the Plugin contract: a valid `plugin.toml`, matching API and IPC versions, and an answer to `Health` on the control socket. `crustcomp-sdk` is the official way to meet it, but any language may be used. A wrong manifest or version is refused at install; a Plugin that never answers `Health` keeps running, but `crustcomp status` reports it. The contract covers compatibility, not safety: a Plugin that meets it can still do harm.

Functional **Plugins** are distributed separately. `crustcomp init` registers the [official catalog](https://github.com/kroniz-utab/crustcomp-plugins) as the Marketplace `official`:

```bash
crustcomp plugin search
crustcomp plugin install --bundle acquisition   # seedcrust, crustarc and crust-watcher
crustcomp plugin install <plugin>               # one Plugin
crustcomp enable <plugins...>
crustcomp start
```

`search`, `install` and `upgrade` refresh the catalog first. When it cannot be reached, they warn and use the copy from the last time; without one they fail and name the Marketplace. The name without `@<marketplace>` works while only one registered Marketplace has it; otherwise the command lists the choices. `plugin upgrade <plugin>` uses the Marketplace the Plugin was installed from.

A node set up before 0.1.0 that already has Marketplaces adds the official one once:

```bash
crustcomp marketplace add official https://raw.githubusercontent.com/kroniz-utab/crustcomp-plugins/main
```

You can also use your own catalog, or a local `.tar.zst` archive:

```bash
crustcomp marketplace add <name> <dir-or-url>
crustcomp plugin install <plugin>@<name>
crustcomp plugin install ./<plugin>-<version>.tar.zst
```

To list a Plugin in the official catalog, see its [contribution guide](https://github.com/kroniz-utab/crustcomp-plugins/blob/main/CONTRIBUTING.md).

`crustcomp plugin install` (and `plugin upgrade`) checks a Marketplace archive's SHA-256 digest, its Ed25519 signature against the Marketplace's pinned `public_key` when there is one, the match between catalog and `plugin.toml`, and platform, API, IPC and dependency compatibility. A Marketplace without a `public_key` is unsigned: `marketplace add`, `plugin install` and `plugin upgrade` print a warning.

- `--force` overwrites an existing install (`install`) and skips the platform, API, IPC and dependency checks. It never skips the SHA-256, signature or catalog checks, and does not allow a downgrade. A local `.tar.zst` archive has no catalog, so it has no SHA-256 or signature check at all: install only archives you trust.
- `--allow-downgrade` accepts a Marketplace version that is lower than the installed one, or cannot be compared with it (for example the old letter suffix `0.1.4b-nightly`). Local archives are not checked for this.
- `http://`, `git://`, `git+http://` and `ftp://` sources and archive URLs are refused, except on loopback. `--allow-insecure` (on `marketplace add`, `marketplace update`, `plugin install` and `plugin upgrade`) accepts `http://` URLs and unencrypted Git sources, from a signed Marketplace only. A Marketplace already registered over such a URL must use that flag, or be removed and added again with an encrypted one.

## Next Steps

- [02-folder-architecture.md](02-folder-architecture.md): Learn what each directory inside `$CRUSTCOMP_ROOT` stores and how runtime files and permissions work.
- [03-toml-configuration.md](03-toml-configuration.md): Configure `etc/global.toml`, **Binding Profiles**, and **Station Bindings**.
