//! Regression coverage for phase-349 finding F-199-01: the REPL history
//! directory must remain owner-traversable even when the process-wide umask is
//! temporarily restrictive (the window rustyline used to open around its own
//! history file creation).

#![cfg(unix)]

use std::cell::RefCell;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::rc::Rc;

use redblue::repl::editor::{EditSource, LineSource};

/// Restores the process-wide umask when it goes out of scope.
struct UmaskGuard(libc::mode_t);

impl UmaskGuard {
    fn set(mask: libc::mode_t) -> Self {
        let previous = unsafe { libc::umask(mask) };
        Self(previous)
    }
}

impl Drop for UmaskGuard {
    fn drop(&mut self) {
        unsafe {
            libc::umask(self.0);
        }
    }
}

fn scratch_root() -> PathBuf {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/phase-349-history");
    if root.exists() {
        fs::remove_dir_all(&root).expect("a leftover scratch directory should be removable");
    }
    fs::create_dir_all(&root).expect("the scratch root should be creatable");
    root
}

#[test]
fn edge_history_directory_created_under_a_restrictive_umask_is_owner_traversable() {
    let root = scratch_root();
    let directory = root.join("first-run");
    let path = directory.join("history");

    let mut source = EditSource::new(Rc::new(RefCell::new(Vec::new())), Some(path.clone()))
        .expect("an editor that never reads a line should be creatable");
    source.record("set from_a_restrictive_umask to 1");

    // A concurrent rustyline save used to leave the process-wide umask at
    // 0o177 while another thread's first-run directory was created. Simulate
    // that window directly and require the save to survive it.
    let guard = UmaskGuard::set(0o177);
    let result = source.save(&path);
    drop(guard);

    result.expect("a first-run history directory must be created owner-traversable");

    let mode = fs::metadata(&directory)
        .expect("the history directory should exist")
        .permissions()
        .mode();
    assert_ne!(
        mode & 0o100,
        0,
        "a newly created history directory must keep owner execute, got mode {:o}",
        mode & 0o777
    );
    let file_mode = fs::metadata(&path)
        .expect("the history file should exist")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(
        file_mode, 0o600,
        "the history file keeps its private 0600 mode"
    );

    let restored = EditSource::new(Rc::new(RefCell::new(Vec::new())), Some(path))
        .expect("the saved history should load");
    assert!(
        LineSource::history(&restored)
            .iter()
            .any(|entry| entry == "set from_a_restrictive_umask to 1"),
        "and the line recorded under the restrictive umask survives the round trip"
    );
}
