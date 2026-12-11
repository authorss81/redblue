//! The phase-155 resume merged onto a newer `main` that already carried the
//! `rbops: phase-203` checkpoint (`d6068a3`). The merge left that commit out of
//! both acknowledgement lists, so `checkpoint_ancestry_on_main_is_acknowledged`
//! and `unreviewed_work_in_head_history_is_acknowledged` both refused the tree.
//!
//! These tests pin the repair: every checkpoint main carries is named by both
//! lists, and a list that drops one is reported rather than silently tolerated.

use std::fs;
use std::path::PathBuf;

const PHASE_203_CHECKPOINT: &str = "d6068a3f8df6938c7a7838be1f20201b5b7482bd";

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(relative: &str) -> String {
    fs::read_to_string(repo_root().join(relative))
        .unwrap_or_else(|e| panic!("could not read {relative}: {e}"))
}

/// SHA-pinned entries in `tests/checkpoint_ancestry_ack.txt` (`sha|reason`).
fn checkpoint_list_shas(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#') && line.contains('|'))
        .map(|line| line.split('|').next().unwrap_or("").to_string())
        .collect()
}

/// SHA-pinned entries in `tests/unreviewed_work_ack_test.rs`'s table.
fn unreviewed_list_shas(text: &str) -> Vec<String> {
    text.lines()
        .map(str::trim)
        .filter(|line| line.starts_with("(\""))
        .filter_map(|line| line.split('"').nth(1))
        .filter(|sha| sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_string)
        .collect()
}

/// Return the checkpoint SHAs that `listed` omits, or `Ok(())` when every one
/// is present.
fn unacknowledged(checkpoints: &[&str], listed: &[String]) -> Result<(), String> {
    let missing: Vec<&str> = checkpoints
        .iter()
        .copied()
        .filter(|sha| !listed.iter().any(|entry| entry == sha))
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(missing.join(", "))
    }
}

#[test]
fn phase_203_checkpoint_is_acknowledged_by_both_lists() {
    let checkpoint = checkpoint_list_shas(&read("tests/checkpoint_ancestry_ack.txt"));
    let unreviewed = unreviewed_list_shas(&read("tests/unreviewed_work_ack_test.rs"));

    assert!(
        checkpoint.iter().any(|sha| sha == PHASE_203_CHECKPOINT),
        "the phase-203 checkpoint must stay in tests/checkpoint_ancestry_ack.txt"
    );
    assert!(
        unreviewed.iter().any(|sha| sha == PHASE_203_CHECKPOINT),
        "the phase-203 checkpoint must stay in tests/unreviewed_work_ack_test.rs"
    );
}

#[test]
fn edge_a_checkpoint_missing_from_one_list_is_reported() {
    let stray = "f".repeat(40);
    let listed = vec![PHASE_203_CHECKPOINT.to_string()];

    let error = unacknowledged(&[PHASE_203_CHECKPOINT, stray.as_str()], &listed)
        .expect_err("a checkpoint the list omits must be reported, not tolerated");
    assert!(
        error.contains(&stray),
        "the failure must name the missing checkpoint, got: {error}"
    );
}

#[test]
fn edge_an_empty_checkpoint_set_is_complete_but_an_unlisted_one_is_not() {
    assert!(
        unacknowledged(&[], &[]).is_ok(),
        "no checkpoints is vacuously complete"
    );
    assert!(
        unacknowledged(&[PHASE_203_CHECKPOINT], &[]).is_err(),
        "a checkpoint with no list entries must fail"
    );
}
