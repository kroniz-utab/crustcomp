//! `scripts/publish-release.sh` publishes only a draft whose downloaded assets pass the checks.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

/// A `gh` that keeps one release as a directory: `draft` holds `true` or `false`.
const FAKE_GH: &str = r#"#!/bin/bash
set -eu
rel="$FAKE_RELEASE"
case "$2" in
  view) cat "$rel/draft" 2>/dev/null || exit 1 ;;
  create)
    mkdir -p "$rel/assets"
    for arg in "${@:4}"; do [ -f "$arg" ] && [ "$arg" != notes.md ] && cp "$arg" "$rel/assets/"; done
    echo true >"$rel/draft" ;;
  download) cp "$rel"/assets/* "$5/" ;;
  delete) rm -rf "$rel" ;;
  edit) echo false >"$rel/draft" ;;
esac
"#;

fn run(dir: &Path, program: &str, args: &[&str]) {
    let ok = Command::new(program)
        .args(args)
        .current_dir(dir)
        .status()
        .expect(program)
        .success();
    assert!(ok, "{program} {args:?}");
}

fn executable(path: &Path, body: &str) {
    fs::write(path, body).expect("write");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("chmod");
}

/// Fill `dist/` as the package job does.
fn pack(repo: &Path, binary_version: &str) {
    let name = "crustcomp-9.9.9-x86_64-unknown-linux-musl";
    let dir = repo.join("dist").join(name);
    fs::create_dir_all(&dir).expect("dist");
    for file in ["LICENSE", "NOTICE", "THIRD-PARTY-LICENSES.txt"] {
        fs::write(dir.join(file), "text\n").expect("licence");
    }
    executable(
        &dir.join("crustcomp"),
        &format!("#!/bin/sh\necho 'crustcomp {binary_version}'\n"),
    );
    let dist = repo.join("dist");
    run(&dist, "tar", &["-czf", &format!("{name}.tar.gz"), name]);
    run(
        &dist,
        "sh",
        &[
            "-c",
            &format!("sha256sum {name}.tar.gz >{name}.tar.gz.sha256"),
        ],
    );
}

#[test]
fn a_failed_check_leaves_a_draft_and_the_rerun_publishes() {
    let temp = TempDir::new().expect("tempdir");
    let repo = temp.path().join("repo");
    let fake_bin = temp.path().join("bin");
    let release = temp.path().join("release");
    let output = temp.path().join("github-output");
    fs::create_dir_all(repo.join("scripts")).expect("scripts");
    fs::create_dir_all(&fake_bin).expect("bin");
    let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts");
    fs::copy(
        scripts.join("publish-release.sh"),
        repo.join("scripts/publish-release.sh"),
    )
    .expect("copy");
    executable(
        &repo.join("scripts/release-notes.sh"),
        "#!/bin/sh\necho notes\n",
    );
    executable(&fake_bin.join("gh"), FAKE_GH);
    run(&repo, "git", &["init", "-q"]);
    run(&repo, "git", &["remote", "add", "origin", "."]);

    let publish = || {
        let path = std::env::var("PATH").expect("PATH");
        Command::new("bash")
            .arg("scripts/publish-release.sh")
            .current_dir(&repo)
            .env("PATH", format!("{}:{path}", fake_bin.display()))
            .env("FAKE_RELEASE", &release)
            .env("TAG", "v9.9.9")
            .env("GITHUB_SHA", "0".repeat(40))
            .env("GITHUB_OUTPUT", &output)
            .status()
            .expect("publish-release.sh")
            .success()
    };
    let draft = || fs::read_to_string(release.join("draft")).expect("release");

    pack(&repo, "9.9.8");
    assert!(!publish(), "a wrong binary version must fail");
    assert_eq!(draft(), "true\n");
    assert!(!output.exists());

    pack(&repo, "9.9.9");
    assert!(publish(), "the re-run must succeed");
    assert_eq!(draft(), "false\n");

    assert!(
        publish(),
        "a re-run after publishing checks the install again"
    );
    assert_eq!(
        fs::read_to_string(&output).expect("output"),
        "published=true\npublished=true\n"
    );
}
