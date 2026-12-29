//! `scripts/compat-gate.sh` keeps test sockets short whatever the checkout path is.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;

use tempfile::TempDir;

#[test]
fn scratch_directory_is_short_in_a_long_checkout_and_is_removed() {
    let temp = TempDir::new().expect("tempdir");
    let repo = temp.path().join("long-checkout-name".repeat(5));
    let seedcrust = temp.path().join("seedcrust");
    let fake_bin = temp.path().join("bin");
    for dir in [&repo.join("scripts"), &seedcrust, &fake_bin] {
        fs::create_dir_all(dir).expect("mkdir");
    }
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/compat-gate.sh"),
        repo.join("scripts/compat-gate.sh"),
    )
    .expect("copy script");
    fs::write(repo.join("Cargo.toml"), "").expect("manifest");
    fs::write(seedcrust.join("Cargo.toml"), "").expect("manifest");
    let seen = temp.path().join("seen");
    let cargo = fake_bin.join("cargo");
    fs::write(
        &cargo,
        format!(
            "#!/bin/sh\n[ \"$1\" = test ] && printf %s \"$TMPDIR\" > '{}'\nexit 0\n",
            seen.display()
        ),
    )
    .expect("fake cargo");
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).expect("chmod");

    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(args)
            .status()
            .expect("git")
            .success();
        assert!(ok, "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["commit", "-q", "--allow-empty", "-m", "base"]);

    // The gate skips unless something under bins/ differs from the base.
    fs::create_dir_all(repo.join("bins")).expect("bins");
    fs::write(repo.join("bins/change"), "").expect("change");

    let path = std::env::var("PATH").expect("PATH");
    let out = Command::new("bash")
        .arg("scripts/compat-gate.sh")
        .arg(&seedcrust)
        .current_dir(&repo)
        .env("PATH", format!("{}:{path}", fake_bin.display()))
        .env("COMPAT_BASE", "HEAD")
        .env_remove("CARGO_TARGET_DIR")
        .output()
        .expect("run compat-gate.sh");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );

    let scratch = fs::read_to_string(&seen).expect("cargo test saw TMPDIR");
    assert!(scratch.len() <= 32, "TMPDIR too long: {scratch}");
    assert!(!Path::new(&scratch).exists(), "left behind: {scratch}");
}
