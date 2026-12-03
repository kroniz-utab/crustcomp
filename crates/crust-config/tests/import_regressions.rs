use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use crust_config::import::import_seiscomp;
use crust_config::*;
use tempfile::TempDir;

fn write(p: &Path, s: &str) {
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, s).unwrap();
}
/// shm_dir() must be stable across init_root (the dir hash must not depend on whether root exists).
#[test]
fn shm_dir_stable_before_and_after_root_exists() {
    let base = TempDir::new().unwrap();
    let real = base.path().join("real");
    fs::create_dir(&real).unwrap();
    let link = base.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let root = CrustRoot::from_path(link.join("node")).unwrap();
    let before = root.shm_dir();
    init_root(&root).unwrap();
    let after = root.shm_dir();
    assert_eq!(before, after);
}
