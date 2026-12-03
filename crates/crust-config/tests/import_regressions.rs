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
/// Re-import must succeed when the SeisComP inventory files are read-only (0444).
#[test]
fn reimport_with_readonly_inventory_files_succeeds() {
    let sc = TempDir::new().unwrap();
    let cr = TempDir::new().unwrap();
    let inv = sc.path().join("etc/inventory/net.xml");
    write(&inv, "<x/>");
    fs::set_permissions(&inv, fs::Permissions::from_mode(0o444)).unwrap();
    let root = CrustRoot::from_path(cr.path()).unwrap();
    import_seiscomp(sc.path(), &root).unwrap();
    import_seiscomp(sc.path(), &root).expect("second import failed");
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

/// `--root /opt/seiscomp import seiscomp /opt/seiscomp` (in-place migration): the source
/// inventory must never be modified.
#[test]
fn import_into_same_dir_does_not_truncate_source_inventory() {
    let sc = TempDir::new().unwrap();
    let inv = sc.path().join("etc/inventory/net.xml");
    write(&inv, "<seiscomp><Inventory/></seiscomp>");
    let root = CrustRoot::from_path(sc.path()).unwrap();
    assert!(import_seiscomp(sc.path(), &root).is_err(), "same-root import must be refused");
    let after = fs::read_to_string(&inv).unwrap();
    assert_eq!(after, "<seiscomp><Inventory/></seiscomp>", "source inventory destroyed");
}

/// Same, when `$CRUSTCOMP_ROOT/etc/inventory` is a symlink to the SeisComP inventory dir.
#[test]
fn import_through_symlinked_inventory_does_not_truncate_source() {
    let sc = TempDir::new().unwrap();
    let cr = TempDir::new().unwrap();
    let inv = sc.path().join("etc/inventory/net.xml");
    write(&inv, "<seiscomp><Inventory/></seiscomp>");
    fs::create_dir_all(cr.path().join("etc")).unwrap();
    std::os::unix::fs::symlink(sc.path().join("etc/inventory"), cr.path().join("etc/inventory")).unwrap();
    let root = CrustRoot::from_path(cr.path()).unwrap();
    let report = import_seiscomp(sc.path(), &root).unwrap();
    assert!(
        report.warnings.iter().any(|w| w.message.contains("same file")),
        "expected a skip warning: {:?}",
        report.warnings
    );
    let after = fs::read_to_string(&inv).unwrap();
    assert_eq!(after, "<seiscomp><Inventory/></seiscomp>", "source inventory destroyed");
}

/// A CrustComP root nested inside the SeisComP root (or vice versa) is refused up front.
/// `init_root` must not have created anything inside the SeisComP tree.
#[test]
fn import_refuses_root_nested_in_seiscomp_root() {
    let sc = TempDir::new().unwrap();
    write(&sc.path().join("etc/global.cfg"), "agencyID = GFZ\n");
    let root = CrustRoot::from_path(sc.path().join("crust")).unwrap();
    assert!(import_seiscomp(sc.path(), &root).is_err());
    assert!(!sc.path().join("crust").exists(), "SeisComP tree was mutated");
}

