use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("bins dir")
        .parent()
        .expect("repo root")
        .to_path_buf()
}

fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).expect("create stub parent");
    }
    fs::write(path, content).expect("write executable");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod 0755");
}

struct InstallHarness {
    _temp: TempDir,
    home_dir: PathBuf,
    stub_bin_dir: PathBuf,
    curl_log: PathBuf,
    cargo_log: PathBuf,
    latest_tag: PathBuf,
    releases_dir: PathBuf,
    archives_dir: PathBuf,
}

impl InstallHarness {
    fn new() -> Self {
        let temp = TempDir::new().expect("tempdir");
        let root = temp.path();
        let home_dir = root.join("home");
        let stub_bin_dir = root.join("stub-bin");
        let curl_log = root.join("curl.log");
        let cargo_log = root.join("cargo.log");
        let latest_tag = root.join("latest-tag");
        let releases_dir = root.join("releases");
        let archives_dir = root.join("archives");

        fs::create_dir_all(&home_dir).expect("home_dir");
        fs::create_dir_all(&stub_bin_dir).expect("stub_bin_dir");
        fs::create_dir_all(&releases_dir).expect("releases_dir");
        fs::create_dir_all(&archives_dir).expect("archives_dir");

        write_executable(&stub_bin_dir.join("gh"), "#!/usr/bin/env bash\nexit 1\n");
        write_executable(&stub_bin_dir.join("git"), "#!/usr/bin/env bash\nexit 1\n");
        write_executable(&stub_bin_dir.join("cc"), "#!/usr/bin/env bash\nexit 0\n");

        let curl_script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
out_path=""
url=""
while [ "$#" -gt 0 ]; do
  case "$1" in
    -o)
      out_path="$2"
      shift 2
      ;;
    -H|-w|--proto|--proto-redir|--connect-timeout)
      shift 2
      ;;
    -*)
      shift
      ;;
    *)
      url="$1"
      shift
      ;;
  esac
done

printf '%s\n' "$url" >> "{curl_log}"

case "$url" in
  */releases/latest)
    # The test file holds the newest tag; "offline" and "404" stand for a failed lookup.
    base="${{url%/latest}}"
    tag=""
    if [ -f "{latest_tag}" ]; then tag="$(cat "{latest_tag}")"; fi
    case "$tag" in
      offline) exit 6 ;;
      404) printf '404 ' ;;
      trailing-slash) printf '302 %s/tag/' "$base" ;;
      "") printf '302 %s' "$base" ;;
      *) printf '302 %s/tag/%s' "$base" "$tag" ;;
    esac
    ;;
  */releases/download/*)
    fname="${{url##*/}}"
    src="{releases_dir}/${{fname}}"
    if [ -f "$src" ]; then
      if [ -n "$out_path" ]; then
        cp "$src" "$out_path"
      else
        cat "$src"
      fi
      exit 0
    fi
    exit 22
    ;;
  */archive/refs/heads/*.tar.gz|*/archive/refs/tags/*.tar.gz)
    fname="${{url##*/}}"
    src="{archives_dir}/${{fname}}"
    if [ -f "$src" ]; then
      if [ -n "$out_path" ]; then
        cp "$src" "$out_path"
      else
        cat "$src"
      fi
      exit 0
    fi
    exit 22
    ;;
  *)
    exit 22
    ;;
esac
"#,
            curl_log = curl_log.display(),
            latest_tag = latest_tag.display(),
            releases_dir = releases_dir.display(),
            archives_dir = archives_dir.display(),
        );
        write_executable(&stub_bin_dir.join("curl"), &curl_script);

        let cargo_script = format!(
            r#"#!/usr/bin/env bash
set -euo pipefail
manifest_path=""
args=("$@")
i=0
while [ "$i" -lt "${{#args[@]}}" ]; do
  if [ "${{args[$i]}}" = "--manifest-path" ] && [ $((i + 1)) -lt "${{#args[@]}}" ]; then
    manifest_path="${{args[$((i + 1))]}}"
    break
  fi
  i=$((i + 1))
done

if [ -n "${{CRUSTCOMP_BUILD_VERSION+x}}" ]; then
  if [ -z "${{CRUSTCOMP_BUILD_VERSION}}" ]; then
    bv_state="<EMPTY>"
  else
    bv_state="${{CRUSTCOMP_BUILD_VERSION}}"
  fi
else
  bv_state="<UNSET>"
fi

printf 'bv=%s args=%s\n' "$bv_state" "$*" >> "{cargo_log}"

if [ -n "${{CARGO_TARGET_DIR:-}}" ]; then
  out_dir="${{CARGO_TARGET_DIR}}/release"
else
  out_dir="$(dirname "$manifest_path")/target/release"
fi
mkdir -p "$out_dir"

pkg_ver="$(awk '
  /^\[workspace\.package\]/ {{ in_ws=1; next }}
  /^\[/ {{ in_ws=0 }}
  in_ws && $1 == "version" {{
    gsub(/.*= *"/, "", $0)
    gsub(/".*/, "", $0)
    print $0
    exit
  }}
' "$manifest_path")"

if [ -n "${{CRUSTCOMP_BUILD_VERSION:-}}" ]; then
  disp_ver="${{CRUSTCOMP_BUILD_VERSION}}"
else
  disp_ver="$pkg_ver"
fi

cat > "${{out_dir}}/crustcomp" <<EOF
#!/usr/bin/env bash
case "\${{1:-}}" in
  version|--version)
    printf 'crustcomp %s\n' '${{disp_ver}}'
    ;;
  help|--help)
    printf 'Usage: crustcomp\n'
    ;;
  *)
    exit 0
    ;;
esac
EOF
chmod 0755 "${{out_dir}}/crustcomp"
"#,
            cargo_log = cargo_log.display(),
        );
        write_executable(&stub_bin_dir.join("cargo"), &cargo_script);

        Self {
            _temp: temp,
            home_dir,
            stub_bin_dir,
            curl_log,
            cargo_log,
            latest_tag,
            releases_dir,
            archives_dir,
        }
    }

    fn path_env(&self) -> String {
        let base_path = std::env::var("PATH").unwrap_or_default();
        format!("{}:{base_path}", self.stub_bin_dir.display())
    }

    fn write_latest_tag(&self, tag: &str) {
        fs::write(&self.latest_tag, tag).expect("write latest tag");
    }

    fn create_release_musl_tarball(&self, tag: &str, version_output: &str) {
        let stage = TempDir::new().expect("release stage");
        let bin_path = stage.path().join("crustcomp");
        write_executable(
            &bin_path,
            &format!(
                "#!/usr/bin/env bash\ncase \"${{1:-}}\" in\n  version|--version) printf 'crustcomp %s\\n' '{version_output}' ;;\n  help|--help) printf 'Usage: crustcomp\\n' ;;\n  *) exit 0 ;;\nesac\n"
            ),
        );

        let asset_name = format!("crustcomp-{tag}-x86_64-unknown-linux-musl.tar.gz");
        let asset_path = self.releases_dir.join(&asset_name);
        let tar_status = Command::new("tar")
            .arg("-czf")
            .arg(&asset_path)
            .arg("-C")
            .arg(stage.path())
            .arg("crustcomp")
            .status()
            .expect("tar release asset");
        assert!(tar_status.success(), "tar release asset failed");

        let sha_out = Command::new("sha256sum")
            .arg(&asset_name)
            .current_dir(&self.releases_dir)
            .output()
            .expect("sha256sum release asset");
        assert!(sha_out.status.success(), "sha256sum failed");
        fs::write(
            self.releases_dir.join(format!("{asset_name}.sha256")),
            &sha_out.stdout,
        )
        .expect("write sha256");
    }

    fn create_source_dir(&self, name: &str, workspace_version: &str) -> PathBuf {
        let dir = self._temp.path().join(name);
        fs::create_dir_all(&dir).expect("create source dir");
        fs::write(
            dir.join("Cargo.toml"),
            format!("[workspace]\n\n[workspace.package]\nversion = \"{workspace_version}\"\n"),
        )
        .expect("write fixture Cargo.toml");
        dir
    }

    fn create_branch_archive(&self, branch: &str, workspace_version: &str) {
        let stage = TempDir::new().expect("archive stage");
        let top_dir = stage.path().join(format!("crustcomp-{branch}"));
        fs::create_dir_all(&top_dir).expect("top dir");
        fs::write(
            top_dir.join("Cargo.toml"),
            format!("[workspace]\n\n[workspace.package]\nversion = \"{workspace_version}\"\n"),
        )
        .expect("write archive Cargo.toml");

        let archive_path = self.archives_dir.join(format!("{branch}.tar.gz"));
        let status = Command::new("tar")
            .arg("-czf")
            .arg(&archive_path)
            .arg("-C")
            .arg(stage.path())
            .arg(format!("crustcomp-{branch}"))
            .status()
            .expect("tar branch archive");
        assert!(status.success(), "tar branch archive failed");
    }

    fn run_install(&self, args: &[&str], extra_envs: &[(&str, Option<&str>)]) -> Output {
        let _ = fs::remove_file(&self.curl_log);
        let _ = fs::remove_file(&self.cargo_log);

        let mut cmd = Command::new("bash");
        cmd.arg(repo_root().join("install.sh"))
            .args(args)
            .env("HOME", &self.home_dir)
            .env("PATH", self.path_env())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env_remove("CRUSTCOMP_GITHUB_TOKEN")
            .env_remove("GITHUB_TOKEN")
            .env_remove("GH_TOKEN")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("CRUSTCOMP_BUILD_VERSION")
            .env_remove("CRUSTCOMP_BRANCH")
            .env_remove("CRUSTCOMP_VERSION")
            .env_remove("CRUSTCOMP_SRC_DIR");

        for (key, val) in extra_envs {
            match val {
                Some(v) => {
                    cmd.env(key, v);
                }
                None => {
                    cmd.env_remove(key);
                }
            }
        }

        cmd.output().expect("execute install.sh")
    }

    fn read_curl_log(&self) -> String {
        fs::read_to_string(&self.curl_log).unwrap_or_default()
    }

    fn read_cargo_log(&self) -> String {
        fs::read_to_string(&self.cargo_log).unwrap_or_default()
    }
}

fn run_installed_version(bin: &Path, subcmd: &str) -> String {
    let out = Command::new(bin)
        .arg(subcmd)
        .output()
        .expect("run installed crustcomp");
    assert!(
        out.status.success(),
        "{} {subcmd} failed: {}",
        bin.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[test]
fn install_script_requests_musl_release_archive_and_verifies_sha256() {
    let h = InstallHarness::new();
    h.create_release_musl_tarball("0.1.0", "0.1.0");

    let run_dir = TempDir::new().expect("run dir");
    let root_dir = run_dir.path().join("root");
    let bin_dir = run_dir.path().join("bin");

    let out = h.run_install(
        &[
            "--version",
            "0.1.0",
            "--root",
            root_dir.to_str().expect("root utf8"),
            "--bin-dir",
            bin_dir.to_str().expect("bin utf8"),
            "--no-init",
            "--no-modify-path",
            "--no-rustup",
        ],
        &[],
    );
    assert!(
        out.status.success(),
        "install.sh failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );

    let curl_log = h.read_curl_log();
    assert!(
        curl_log.contains("crustcomp-0.1.0-x86_64-unknown-linux-musl.tar.gz"),
        "expected musl asset request in curl log, got:\n{curl_log}"
    );
    assert!(
        curl_log.contains("crustcomp-0.1.0-x86_64-unknown-linux-musl.tar.gz.sha256"),
        "expected musl sha256 request in curl log, got:\n{curl_log}"
    );
    assert!(
        !curl_log.contains("x86_64-unknown-linux-gnu"),
        "unexpected gnu target triple in curl log:\n{curl_log}"
    );
    assert!(
        h.read_cargo_log().is_empty(),
        "cargo should not run when prebuilt musl release succeeds: {}",
        h.read_cargo_log()
    );
    assert_eq!(
        run_installed_version(&bin_dir.join("crustcomp"), "version"),
        "crustcomp 0.1.0"
    );
    assert_eq!(
        run_installed_version(&root_dir.join("bin/crustcomp"), "--version"),
        "crustcomp 0.1.0"
    );
}

#[test]
fn install_script_sets_channel_build_version_for_development_nightly_and_stable_source_builds() {
    let h = InstallHarness::new();
    let src_dir = h.create_source_dir("src-channels", "0.1.0");
    let src_str = src_dir.to_str().expect("src utf8");

    for (branch, expected_bv, expected_ver) in [
        ("development", "0.1.0-dev", "crustcomp 0.1.0-dev"),
        ("nightly", "0.1.0-nightly", "crustcomp 0.1.0-nightly"),
        ("stable", "<UNSET>", "crustcomp 0.1.0"),
        ("custom-feature", "<UNSET>", "crustcomp 0.1.0"),
    ] {
        let run_dir = TempDir::new().expect("run dir");
        let root_dir = run_dir.path().join("root");
        let bin_dir = run_dir.path().join("bin");

        let out = h.run_install(
            &[
                "--source-dir",
                src_str,
                "--branch",
                branch,
                "--root",
                root_dir.to_str().expect("root utf8"),
                "--bin-dir",
                bin_dir.to_str().expect("bin utf8"),
                "--no-init",
                "--no-modify-path",
                "--no-rustup",
            ],
            &[],
        );
        assert!(
            out.status.success(),
            "install.sh failed for branch {branch}:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        let cargo_log = h.read_cargo_log();
        assert!(
            cargo_log.contains(&format!("bv={expected_bv} ")),
            "branch {branch}: expected cargo env bv={expected_bv}, got:\n{cargo_log}"
        );
        assert_eq!(
            run_installed_version(&bin_dir.join("crustcomp"), "version"),
            expected_ver,
            "branch {branch} version mismatch"
        );
        assert_eq!(
            run_installed_version(&bin_dir.join("crustcomp"), "--version"),
            expected_ver,
            "branch {branch} --version mismatch"
        );
    }
}

#[test]
fn install_script_honors_explicit_build_version_env_and_version_tag_precedence() {
    let h = InstallHarness::new();
    let src_dir = h.create_source_dir("src-precedence", "0.1.0");
    let src_str = src_dir.to_str().expect("src utf8");
    let explicit_target = h._temp.path().join("custom-cargo-target");
    let explicit_target_str = explicit_target.to_str().expect("target utf8");

    // 1. Explicit CRUSTCOMP_BUILD_VERSION overrides --branch nightly and --branch stable.
    for (branch, explicit_bv) in [("nightly", "0.1.0-nightly.2"), ("stable", "0.1.0-dev.2")] {
        let run_dir = TempDir::new().expect("run dir");
        let root_dir = run_dir.path().join("root");
        let bin_dir = run_dir.path().join("bin");
        let out = h.run_install(
            &[
                "--source-dir",
                src_str,
                "--branch",
                branch,
                "--root",
                root_dir.to_str().expect("root utf8"),
                "--bin-dir",
                bin_dir.to_str().expect("bin utf8"),
                "--no-init",
                "--no-modify-path",
                "--no-rustup",
            ],
            &[("CRUSTCOMP_BUILD_VERSION", Some(explicit_bv))],
        );
        assert!(
            out.status.success(),
            "explicit override failed for {branch}:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let cargo_log = h.read_cargo_log();
        assert!(
            cargo_log.contains(&format!("bv={explicit_bv} ")),
            "expected explicit bv={explicit_bv}, got:\n{cargo_log}"
        );
        assert_eq!(
            run_installed_version(&bin_dir.join("crustcomp"), "version"),
            format!("crustcomp {explicit_bv}")
        );
    }

    // 2. --version tag source build strips leading 'v' and populates CRUSTCOMP_BUILD_VERSION.
    // Also exercise CARGO_TARGET_DIR set so both build_from_source cargo branches are tested.
    for (tag, expected_bv) in [("v0.2.3", "0.2.3"), ("0.2.3-nightly", "0.2.3-nightly")] {
        let run_dir = TempDir::new().expect("run dir");
        let root_dir = run_dir.path().join("root");
        let bin_dir = run_dir.path().join("bin");
        let out = h.run_install(
            &[
                "--source-dir",
                src_str,
                "--version",
                tag,
                "--root",
                root_dir.to_str().expect("root utf8"),
                "--bin-dir",
                bin_dir.to_str().expect("bin utf8"),
                "--no-init",
                "--no-modify-path",
                "--no-rustup",
            ],
            &[("CARGO_TARGET_DIR", Some(explicit_target_str))],
        );
        assert!(
            out.status.success(),
            "--version {tag} source build failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let cargo_log = h.read_cargo_log();
        assert!(
            cargo_log.contains(&format!("bv={expected_bv} ")),
            "expected bv={expected_bv} for --version {tag}, got:\n{cargo_log}"
        );
        assert_eq!(
            run_installed_version(&bin_dir.join("crustcomp"), "version"),
            format!("crustcomp {expected_bv}")
        );
    }

    // 3. Empty CRUSTCOMP_BUILD_VERSION="" is treated as unset (derives nightly, leaves stable unset).
    for (branch, expected_bv, expected_ver) in [
        ("nightly", "0.1.0-nightly", "crustcomp 0.1.0-nightly"),
        ("stable", "<UNSET>", "crustcomp 0.1.0"),
    ] {
        let run_dir = TempDir::new().expect("run dir");
        let root_dir = run_dir.path().join("root");
        let bin_dir = run_dir.path().join("bin");
        let out = h.run_install(
            &[
                "--source-dir",
                src_str,
                "--branch",
                branch,
                "--root",
                root_dir.to_str().expect("root utf8"),
                "--bin-dir",
                bin_dir.to_str().expect("bin utf8"),
                "--no-init",
                "--no-modify-path",
                "--no-rustup",
            ],
            &[("CRUSTCOMP_BUILD_VERSION", Some(""))],
        );
        assert!(
            out.status.success(),
            "empty env override failed for {branch}:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let cargo_log = h.read_cargo_log();
        assert!(
            cargo_log.contains(&format!("bv={expected_bv} ")),
            "empty env for {branch}: expected bv={expected_bv}, got:\n{cargo_log}"
        );
        assert_eq!(
            run_installed_version(&bin_dir.join("crustcomp"), "version"),
            expected_ver
        );
    }
}

#[test]
fn install_script_skips_latest_release_for_non_stable_branches_and_checks_releases_for_stable() {
    let h = InstallHarness::new();
    h.write_latest_tag("v9.9.9");
    h.create_release_musl_tarball("v9.9.9", "9.9.9");
    h.create_branch_archive("development", "0.1.0");
    h.create_branch_archive("nightly", "0.1.0");

    // Non-stable branches must skip /releases/latest and build from the branch archive.
    for (branch, expected_bv, expected_ver) in [
        ("development", "0.1.0-dev", "crustcomp 0.1.0-dev"),
        ("nightly", "0.1.0-nightly", "crustcomp 0.1.0-nightly"),
    ] {
        let run_dir = TempDir::new().expect("run dir");
        let root_dir = run_dir.path().join("root");
        let bin_dir = run_dir.path().join("bin");

        let out = h.run_install(
            &[
                "--branch",
                branch,
                "--root",
                root_dir.to_str().expect("root utf8"),
                "--bin-dir",
                bin_dir.to_str().expect("bin utf8"),
                "--no-init",
                "--no-modify-path",
                "--no-rustup",
            ],
            &[],
        );
        assert!(
            out.status.success(),
            "install.sh --branch {branch} failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        let curl_log = h.read_curl_log();
        assert!(
            !curl_log.contains("/releases/latest"),
            "branch {branch} must skip /releases/latest, got curl log:\n{curl_log}"
        );
        assert!(
            curl_log.contains(&format!("/archive/refs/heads/{branch}.tar.gz")),
            "branch {branch} should download branch archive, got:\n{curl_log}"
        );

        let cargo_log = h.read_cargo_log();
        assert!(
            cargo_log.contains(&format!("bv={expected_bv} ")),
            "branch {branch}: expected bv={expected_bv}, got:\n{cargo_log}"
        );
        assert_eq!(
            run_installed_version(&bin_dir.join("crustcomp"), "version"),
            expected_ver
        );
    }

    // --branch stable still probes /releases/latest and installs the prebuilt musl release.
    let stable_run = TempDir::new().expect("stable run dir");
    let stable_root = stable_run.path().join("root");
    let stable_bin = stable_run.path().join("bin");
    let stable_out = h.run_install(
        &[
            "--branch",
            "stable",
            "--root",
            stable_root.to_str().expect("root utf8"),
            "--bin-dir",
            stable_bin.to_str().expect("bin utf8"),
            "--no-init",
            "--no-modify-path",
            "--no-rustup",
        ],
        &[],
    );
    assert!(
        stable_out.status.success(),
        "install.sh --branch stable failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&stable_out.stdout),
        String::from_utf8_lossy(&stable_out.stderr)
    );
    let stable_curl = h.read_curl_log();
    assert!(
        stable_curl.contains("/releases/latest"),
        "stable branch should check /releases/latest, got:\n{stable_curl}"
    );
    assert!(
        stable_curl.contains("crustcomp-v9.9.9-x86_64-unknown-linux-musl.tar.gz"),
        "stable branch should download musl release asset, got:\n{stable_curl}"
    );
    assert!(
        h.read_cargo_log().is_empty(),
        "stable branch should not invoke cargo when prebuilt release succeeds"
    );
    assert_eq!(
        run_installed_version(&stable_bin.join("crustcomp"), "version"),
        "crustcomp 9.9.9"
    );
}

#[test]
fn installation_docs_align_with_musl_target_triple() {
    let root = repo_root();
    for rel in [
        "install.sh",
        "docs/guides/01-installation.md",
        "docs/guides/README.md",
    ] {
        let text = fs::read_to_string(root.join(rel)).expect("read installation doc");
        assert!(
            text.contains("x86_64-unknown-linux-musl"),
            "{rel} must reference x86_64-unknown-linux-musl"
        );
        assert!(
            !text.contains("x86_64-unknown-linux-gnu"),
            "{rel} must not reference x86_64-unknown-linux-gnu"
        );
    }

    let install_guide =
        fs::read_to_string(root.join("docs/guides/01-installation.md")).expect("read guide");
    assert!(
        install_guide.contains("x86_64-unknown-linux-musl.tar.gz"),
        "01-installation.md must document musl release archive naming"
    );
    assert!(
        install_guide.contains("CRUSTCOMP_BUILD_VERSION"),
        "01-installation.md must document CRUSTCOMP_BUILD_VERSION"
    );
}

#[test]
fn install_script_aborts_on_release_sha256_mismatch_without_installing() {
    assert_sha256_refused(
        "0000000000000000000000000000000000000000000000000000000000000000  crustcomp-0.1.0-x86_64-unknown-linux-musl.tar.gz\n",
    );
    // A valid line for some other file, here the empty /dev/null.
    assert_sha256_refused(
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855  /dev/null\n",
    );
}

fn assert_sha256_refused(sha256_file: &str) {
    let h = InstallHarness::new();
    h.create_release_musl_tarball("0.1.0", "0.1.0");
    fs::write(
        h.releases_dir
            .join("crustcomp-0.1.0-x86_64-unknown-linux-musl.tar.gz.sha256"),
        sha256_file,
    )
    .expect("overwrite bad sha256");

    let run_dir = TempDir::new().expect("run dir");
    let root_dir = run_dir.path().join("root");
    let bin_dir = run_dir.path().join("bin");

    let out = h.run_install(
        &[
            "--version",
            "0.1.0",
            "--root",
            root_dir.to_str().expect("root utf8"),
            "--bin-dir",
            bin_dir.to_str().expect("bin utf8"),
            "--no-init",
            "--no-modify-path",
            "--no-rustup",
        ],
        &[],
    );

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "install.sh must abort non-zero when release checksum verification fails; stdout:\n{}\nstderr:\n{stderr}",
        String::from_utf8_lossy(&out.stdout),
    );
    let stderr_lower = stderr.to_lowercase();
    assert!(
        stderr_lower.contains("checksum") || stderr.contains("FAILED"),
        "expected checksum failure diagnostic on stderr, got:\n{stderr}"
    );
    assert!(
        !bin_dir.join("crustcomp").exists(),
        "tampered binary must not be installed to bin_dir"
    );
    assert!(
        !root_dir.join("bin/crustcomp").exists(),
        "tampered binary must not be installed to root_dir"
    );
    assert!(
        h.read_cargo_log().is_empty(),
        "checksum failure must abort instead of falling back to cargo: {}",
        h.read_cargo_log()
    );
}

#[test]
fn install_script_resolves_versioning_musl_asset_for_v_prefixed_release_tag() {
    let h = InstallHarness::new();
    h.write_latest_tag("v0.1.0");
    h.create_release_musl_tarball("0.1.0", "0.1.0");

    for (label, extra_args) in [
        ("branch-stable", vec!["--branch", "stable"]),
        ("explicit-v-tag", vec!["--version", "v0.1.0"]),
    ] {
        let run_dir = TempDir::new().expect("run dir");
        let root_dir = run_dir.path().join("root");
        let bin_dir = run_dir.path().join("bin");

        let mut args = extra_args;
        args.extend([
            "--root",
            root_dir.to_str().expect("root utf8"),
            "--bin-dir",
            bin_dir.to_str().expect("bin utf8"),
            "--no-init",
            "--no-modify-path",
            "--no-rustup",
        ]);

        let out = h.run_install(&args, &[]);
        assert!(
            out.status.success(),
            "{label}: install.sh failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );

        let curl_log = h.read_curl_log();
        assert!(
            curl_log.contains(
                "releases/download/v0.1.0/crustcomp-0.1.0-x86_64-unknown-linux-musl.tar.gz"
            ),
            "{label}: expected v-stripped musl asset download under tag v0.1.0, got:\n{curl_log}"
        );
        assert!(
            curl_log.contains(
                "releases/download/v0.1.0/crustcomp-0.1.0-x86_64-unknown-linux-musl.tar.gz.sha256"
            ),
            "{label}: expected v-stripped musl sha256 download under tag v0.1.0, got:\n{curl_log}"
        );
        assert!(
            h.read_cargo_log().is_empty(),
            "{label}: cargo should not run when prebuilt musl release succeeds: {}",
            h.read_cargo_log()
        );
        assert_eq!(
            run_installed_version(&bin_dir.join("crustcomp"), "version"),
            "crustcomp 0.1.0",
            "{label}: installed version mismatch"
        );
    }
}

#[test]
fn install_script_honors_src_dir_branch_and_version_env_vars() {
    let h = InstallHarness::new();
    h.write_latest_tag("v9.9.9");
    h.create_release_musl_tarball("v9.9.9", "9.9.9");
    h.create_branch_archive("nightly", "0.1.0");
    let src_dir = h.create_source_dir("src-env", "0.1.0");
    let src_str = src_dir.to_str().expect("src utf8");

    for (label, envs, expected_bv, expected_ver) in [
        (
            "src-dir-with-stable-branch-env",
            vec![
                ("CRUSTCOMP_SRC_DIR", Some(src_str)),
                ("CRUSTCOMP_BRANCH", Some("stable")),
            ],
            "<UNSET>",
            "crustcomp 0.1.0",
        ),
        (
            "src-dir-with-nightly-branch-env",
            vec![
                ("CRUSTCOMP_SRC_DIR", Some(src_str)),
                ("CRUSTCOMP_BRANCH", Some("nightly")),
            ],
            "0.1.0-nightly",
            "crustcomp 0.1.0-nightly",
        ),
        (
            "src-dir-with-version-env",
            vec![
                ("CRUSTCOMP_SRC_DIR", Some(src_str)),
                ("CRUSTCOMP_VERSION", Some("v0.3.0")),
            ],
            "0.3.0",
            "crustcomp 0.3.0",
        ),
    ] {
        let run_dir = TempDir::new().expect("run dir");
        let root_dir = run_dir.path().join("root");
        let bin_dir = run_dir.path().join("bin");

        let out = h.run_install(
            &[
                "--root",
                root_dir.to_str().expect("root utf8"),
                "--bin-dir",
                bin_dir.to_str().expect("bin utf8"),
                "--no-init",
                "--no-modify-path",
                "--no-rustup",
            ],
            &envs,
        );
        assert!(
            out.status.success(),
            "{label}: install.sh failed:\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        let curl_log = h.read_curl_log();
        assert!(
            curl_log.is_empty(),
            "{label}: CRUSTCOMP_SRC_DIR must not touch GitHub Releases/network, got curl log:\n{curl_log}"
        );
        let cargo_log = h.read_cargo_log();
        assert!(
            cargo_log.contains(&format!("bv={expected_bv} ")),
            "{label}: expected bv={expected_bv}, got:\n{cargo_log}"
        );
        assert_eq!(
            run_installed_version(&bin_dir.join("crustcomp"), "version"),
            expected_ver,
            "{label}: installed version mismatch"
        );
    }

    // CRUSTCOMP_BRANCH=nightly without CRUSTCOMP_SRC_DIR skips /releases/latest and builds nightly archive.
    let run_dir = TempDir::new().expect("run dir");
    let root_dir = run_dir.path().join("root");
    let bin_dir = run_dir.path().join("bin");
    let out = h.run_install(
        &[
            "--root",
            root_dir.to_str().expect("root utf8"),
            "--bin-dir",
            bin_dir.to_str().expect("bin utf8"),
            "--no-init",
            "--no-modify-path",
            "--no-rustup",
        ],
        &[("CRUSTCOMP_BRANCH", Some("nightly"))],
    );
    assert!(
        out.status.success(),
        "CRUSTCOMP_BRANCH=nightly failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let curl_log = h.read_curl_log();
    assert!(
        !curl_log.contains("/releases/latest"),
        "CRUSTCOMP_BRANCH=nightly must skip /releases/latest, got:\n{curl_log}"
    );
    assert!(
        curl_log.contains("/archive/refs/heads/nightly.tar.gz"),
        "CRUSTCOMP_BRANCH=nightly must fetch nightly branch archive, got:\n{curl_log}"
    );
    let cargo_log = h.read_cargo_log();
    assert!(
        cargo_log.contains("bv=0.1.0-nightly "),
        "CRUSTCOMP_BRANCH=nightly expected bv=0.1.0-nightly, got:\n{cargo_log}"
    );
    assert_eq!(
        run_installed_version(&bin_dir.join("crustcomp"), "version"),
        "crustcomp 0.1.0-nightly"
    );
}

/// A PATH holding the stubs and only the host tools the installer needs, without `sha256sum`.
fn path_without_sha256sum(h: &InstallHarness) -> String {
    let tools = h._temp.path().join("tools");
    fs::create_dir_all(&tools).expect("tools dir");
    let host_path = std::env::var_os("PATH").expect("PATH");
    for name in [
        "awk", "basename", "bash", "cat", "chmod", "cp", "dirname", "env", "find", "grep", "gzip",
        "head", "id", "mkdir", "mktemp", "mv", "rm", "sed", "tar", "touch", "uname",
    ] {
        let target = std::env::split_paths(&host_path)
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .unwrap_or_else(|| panic!("host tool {name} not found"));
        std::os::unix::fs::symlink(target, tools.join(name)).expect("symlink host tool");
    }
    format!("{}:{}", h.stub_bin_dir.display(), tools.display())
}

fn assert_release_refused_without_installing(
    h: &InstallHarness,
    release_args: &[&str],
    extra_envs: &[(&str, Option<&str>)],
) {
    let run_dir = TempDir::new().expect("run dir");
    let root_dir = run_dir.path().join("root");
    let bin_dir = run_dir.path().join("bin");

    let root_arg = root_dir.to_str().expect("root utf8");
    let bin_arg = bin_dir.to_str().expect("bin utf8");
    let mut args = release_args.to_vec();
    args.extend(["--root", root_arg, "--bin-dir", bin_arg]);
    args.extend(["--no-modify-path", "--no-rustup"]);
    let out = h.run_install(&args, extra_envs);

    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !out.status.success(),
        "install.sh must abort:\n{}\n{stderr}",
        String::from_utf8_lossy(&out.stdout)
    );
    let bad_argument = stderr.contains("release tag") || stderr.contains("requires an argument");
    assert!(
        bad_argument || stderr.contains("--from-source"),
        "message must name --from-source, got:\n{stderr}"
    );
    assert!(!root_dir.exists(), "nothing may be written to --root");
    assert!(!bin_dir.exists(), "nothing may be written to --bin-dir");
    assert!(
        h.read_cargo_log().is_empty(),
        "must not fall back to a source build: {}",
        h.read_cargo_log()
    );
}

#[test]
fn install_script_refuses_a_release_without_its_sha256_file() {
    let h = InstallHarness::new();
    h.create_release_musl_tarball("0.1.0", "0.1.0");
    fs::remove_file(
        h.releases_dir
            .join("crustcomp-0.1.0-x86_64-unknown-linux-musl.tar.gz.sha256"),
    )
    .expect("remove sha256");

    assert_release_refused_without_installing(&h, &["--version", "0.1.0"], &[]);
}

#[test]
fn install_script_needs_sha256sum_for_a_release_but_not_for_a_source_build() {
    let h = InstallHarness::new();
    h.create_release_musl_tarball("0.1.0", "0.1.0");
    let path = path_without_sha256sum(&h);

    assert_release_refused_without_installing(
        &h,
        &["--version", "0.1.0"],
        &[("PATH", Some(&path))],
    );

    let src_dir = h.create_source_dir("src-no-sha256sum", "0.1.0");
    let run_dir = TempDir::new().expect("run dir");
    let out = h.run_install(
        &[
            "--from-source",
            "--source-dir",
            src_dir.to_str().expect("src utf8"),
            "--root",
            run_dir.path().join("root").to_str().expect("root utf8"),
            "--bin-dir",
            run_dir.path().join("bin").to_str().expect("bin utf8"),
            "--no-init",
            "--no-modify-path",
            "--no-rustup",
        ],
        &[("PATH", Some(&path))],
    );
    assert!(
        out.status.success(),
        "--from-source must not need sha256sum:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn install_script_stops_when_a_release_cannot_be_downloaded() {
    let h = InstallHarness::new();
    h.create_branch_archive("stable", "0.1.0");

    // No answer, or an unexpected one, to "which is the newest release".
    for latest in ["offline", "404"] {
        h.write_latest_tag(latest);
        assert_release_refused_without_installing(&h, &[], &[]);
    }
    // A redirect or an argument that does not name a version is no release tag.
    for tag in ["", "v1.0", "v1.0.0/x", "v1.0.0;x"] {
        assert_release_refused_without_installing(&h, &["--version", tag], &[]);
    }
    for latest in ["v1.0.0/../x", "nightly", "trailing-slash"] {
        h.write_latest_tag(latest);
        assert_release_refused_without_installing(&h, &[], &[]);
    }
    // The newest release, or the one asked for, has no archive to download.
    h.write_latest_tag("v0.1.0");
    assert_release_refused_without_installing(&h, &[], &[]);
    assert_release_refused_without_installing(&h, &["--version", "v0.1.0"], &[]);
}

#[test]
fn install_script_defaults_to_the_stable_channel() {
    let h = InstallHarness::new();
    h.create_branch_archive("stable", "0.1.0");

    // Without a release, the default builds the stable branch with a plain version.
    for (release, expected_version) in [(false, "crustcomp 0.1.0"), (true, "crustcomp 9.9.9")] {
        if release {
            h.write_latest_tag("v9.9.9");
            h.create_release_musl_tarball("v9.9.9", "9.9.9");
        }
        let run_dir = TempDir::new().expect("run dir");
        let root_dir = run_dir.path().join("root");
        let bin_dir = run_dir.path().join("bin");

        let out = h.run_install(
            &[
                "--root",
                root_dir.to_str().expect("root utf8"),
                "--bin-dir",
                bin_dir.to_str().expect("bin utf8"),
                "--no-init",
                "--no-modify-path",
                "--no-rustup",
            ],
            &[],
        );
        assert!(
            out.status.success(),
            "install.sh failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert_eq!(
            stdout.contains("there is no release yet; building from source"),
            !release,
            "got:\n{stdout}"
        );
        let curl_log = h.read_curl_log();
        assert!(curl_log.contains("/releases/latest"), "got:\n{curl_log}");
        assert_eq!(
            curl_log.contains("/archive/refs/heads/stable.tar.gz"),
            !release,
            "got:\n{curl_log}"
        );
        assert_eq!(
            run_installed_version(&bin_dir.join("crustcomp"), "version"),
            expected_version
        );
    }
}

fn running_as_root() -> bool {
    let out = Command::new("id").arg("-u").output().expect("id -u");
    String::from_utf8_lossy(&out.stdout).trim() == "0"
}

fn assert_install_refused(h: &InstallHarness, args: &[&str], needle: &str) {
    let out = h.run_install(args, &[]);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{args:?} must be refused:\n{stderr}");
    assert!(stderr.contains(needle), "{args:?}: {stderr}");
    assert!(h.read_curl_log().is_empty(), "{}", h.read_curl_log());
    assert!(h.read_cargo_log().is_empty(), "{}", h.read_cargo_log());
}

#[test]
fn install_script_refuses_a_system_install_it_cannot_do() {
    // As root these would not be refused for the reason under test; see smoke-system-install.sh.
    if running_as_root() {
        return;
    }
    let h = InstallHarness::new();
    assert_install_refused(&h, &["--system"], "must run as root");
    for flag in ["--root", "--bin-dir"] {
        let dir = h._temp.path().join("target-dir");
        let args = ["--system", flag, dir.to_str().expect("dir utf8")];
        assert_install_refused(&h, &args, "cannot be combined");
        assert!(!dir.exists(), "nothing may be written");
    }
}

#[test]
fn install_script_refuses_a_root_owned_by_another_user_before_installing() {
    // Root owns `/usr`, so this needs a test user who is not root.
    if running_as_root() {
        return;
    }
    let h = InstallHarness::new();
    let bin_dir = h._temp.path().join("bin");
    let args = [
        "--root",
        "/usr",
        "--bin-dir",
        bin_dir.to_str().expect("bin utf8"),
        "--no-modify-path",
    ];
    assert_install_refused(&h, &args, "is owned by root");
    assert!(!bin_dir.exists(), "no binary may be installed");
}
