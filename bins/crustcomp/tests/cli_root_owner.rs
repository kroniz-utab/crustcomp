//! A state-changing command run by a user who does not own the root is refused.

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

/// A root owned by someone else, its `sudo -u` argument, and the temp dir keeping it alive.
/// As a normal user it is `/usr`, so run only commands there that fail or only read.
fn foreign_root() -> (PathBuf, &'static str, TempDir) {
    let temp = TempDir::new().expect("tempdir");
    if fs::metadata(temp.path()).expect("stat").uid() == 0 {
        // A uid without a passwd entry that is still mapped in a rootless container.
        chown(temp.path(), Some(65_533), None).expect("chown");
        (temp.path().to_path_buf(), "'#65533'", temp)
    } else {
        (PathBuf::from("/usr"), "root", temp)
    }
}

fn run(root: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_crustcomp"))
        .arg("--root")
        .arg(root)
        .args(args)
        .output()
        .expect("run crustcomp")
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn state_changing_command_on_a_foreign_root_is_refused() {
    let (root, sudo_user, _temp) = foreign_root();
    // A symlink of the caller's own: the owner of its target counts.
    let own = TempDir::new().expect("tempdir");
    let link = own.path().join("link");
    symlink(&root, &link).expect("symlink");

    for path in [&root, &link] {
        let out = run(path, &["enable", "no-such-plugin"]);
        assert!(!out.status.success());
        let err = stderr(&out);
        assert!(
            err.contains(&format!("sudo -u {sudo_user} crustcomp ...")),
            "{err}"
        );
        assert!(
            err.contains(&format!("(with --root {})", path.display())),
            "{err}"
        );
    }
}

#[test]
fn foreground_start_and_read_only_commands_skip_the_owner_check() {
    let (root, _, _temp) = foreign_root();

    // Fails later, on the Plugin that is not installed.
    let out = run(&root, &["start", "--foreground", "no-such-plugin"]);
    assert!(!out.status.success());
    assert!(!stderr(&out).contains("sudo -u"), "{}", stderr(&out));

    let out = run(&root, &["status"]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn status_does_not_say_stopped_when_it_cannot_look() {
    let temp = TempDir::new().expect("tempdir");
    let run_dir = temp.path().join("var/run");
    fs::create_dir_all(&run_dir).expect("mkdir");
    if fs::metadata(&run_dir).expect("stat").uid() == 0 {
        return; // root can always look
    }
    fs::set_permissions(&run_dir, fs::Permissions::from_mode(0o000)).expect("chmod");

    let out = run(temp.path(), &["status"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("cannot check"), "{}", stderr(&out));
}

#[test]
fn per_user_install_is_unchanged() {
    let temp = TempDir::new().expect("tempdir");
    let root = temp.path().join("root");
    // The first run has no root yet, so no owner; the second runs on the caller's own root.
    for _ in 0..2 {
        let out = run(&root, &["init"]);
        assert!(out.status.success(), "{}", stderr(&out));
    }
}
