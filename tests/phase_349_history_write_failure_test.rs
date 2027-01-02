//! Regression coverage for phase-349 history-writer failure handling: a write
//! that fails after the sibling temporary file has been created must remove the
//! temporary file and leave the previous history untouched.

#![cfg(unix)]

use std::cell::RefCell;
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use redblue::repl::editor::EditSource;

/// Lowers this process's file-size limit for one write and restores it on drop.
///
/// This binary holds a single test, so the process-wide rlimit and `SIGXFSZ`
/// disposition cannot race any sibling test.
struct FileSizeLimitGuard {
    previous_limit: libc::rlimit,
    previous_handler: libc::sighandler_t,
}

impl FileSizeLimitGuard {
    fn set(limit: libc::rlim_t) -> Self {
        let previous_handler = unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
        assert_ne!(
            previous_handler,
            libc::SIG_ERR,
            "ignoring SIGXFSZ should succeed"
        );

        let mut previous_limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        let got = unsafe { libc::getrlimit(libc::RLIMIT_FSIZE, &mut previous_limit) };
        assert_eq!(got, 0, "reading RLIMIT_FSIZE should succeed");

        let lowered = libc::rlimit {
            rlim_cur: limit.min(previous_limit.rlim_max),
            rlim_max: previous_limit.rlim_max,
        };
        let set = unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &lowered) };
        assert_eq!(set, 0, "lowering RLIMIT_FSIZE should succeed");

        Self {
            previous_limit,
            previous_handler,
        }
    }
}

impl Drop for FileSizeLimitGuard {
    fn drop(&mut self) {
        let restored = unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &self.previous_limit) };
        assert_eq!(restored, 0, "restoring RLIMIT_FSIZE should succeed");
        unsafe {
            libc::signal(libc::SIGXFSZ, self.previous_handler);
        }
    }
}

#[test]
fn edge_a_failed_history_write_removes_its_temp_file_and_keeps_previous_history() {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("target/tmp/phase-349-write-failure");
    if root.exists() {
        fs::remove_dir_all(&root).expect("a leftover scratch directory should be removable");
    }
    fs::create_dir_all(&root).expect("the scratch directory should be creatable");
    let path = root.join("history");
    let previous = "#V2\nset before_failure to 1\n";
    fs::write(&path, previous).expect("the previous history file should be writable");

    let mut source = EditSource::new(Rc::new(RefCell::new(Vec::new())), Some(path.clone()))
        .expect("an editor that never reads a line should be creatable");
    source.record("set after_failure to 2");

    let guard = FileSizeLimitGuard::set(0);
    let result = source.save(&path);
    drop(guard);

    let error = result.expect_err("a write past RLIMIT_FSIZE must fail the save");
    let contents =
        fs::read_to_string(&path).expect("the previous history should still be readable");
    let leftovers: Vec<String> = fs::read_dir(&root)
        .expect("the scratch directory should be readable")
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".redblue-history-") && name.ends_with(".tmp"))
        .collect();
    let _ = fs::remove_dir_all(&root);

    assert!(
        !error.to_string().is_empty(),
        "the failed write should report its OS error"
    );
    assert_eq!(
        contents, previous,
        "a failed write must leave the previous history byte-for-byte intact"
    );
    assert!(
        leftovers.is_empty(),
        "a failed write must remove its sibling temporary file, left {leftovers:?}"
    );
}
