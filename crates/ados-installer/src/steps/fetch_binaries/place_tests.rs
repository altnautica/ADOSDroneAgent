//! Tests for placing a binary and keeping the one it replaces.

use super::*;

/// Place `body` at `dest` the way a fetched asset is placed.
fn place(tx: &mut Transaction, dest: &Path, body: &str) -> Placed {
    let staged = dl_sibling(dest);
    std::fs::write(&staged, body).unwrap();
    place_binary(tx, &staged, dest).unwrap()
}

/// A transaction that is not open, as on a first install.
pub(super) fn closed() -> Transaction {
    Transaction::at("/nonexistent/ados-rollback")
}

#[test]
fn an_unusable_binary_is_taken_back_before_the_next_one_is_placed() {
    let dir = tempfile::tempdir().unwrap();
    for open in [false, true] {
        let dest = dir.path().join(format!("ados-vision-{open}"));
        let mut tx = Transaction::at(dir.path().join("rollback"));
        if open {
            tx.open(None, &[]).unwrap();
        }
        std::fs::write(&dest, "running").unwrap();
        // The variant lands, turns out unusable, and the default build follows.
        let placed = place(&mut tx, &dest, "unusable variant");
        assert_eq!(placed, Placed::Replaced);
        undo_placement(&dest, placed);
        assert_eq!(std::fs::read(&dest).unwrap(), b"running");
        assert_eq!(place(&mut tx, &dest, "default build"), Placed::Replaced);
        assert_eq!(std::fs::read(&dest).unwrap(), b"default build");
        assert_eq!(
            std::fs::read(prev_sibling(&dest)).unwrap(),
            b"running",
            "a rollback must return to the binary that was running"
        );
    }

    // On a fresh node there is nothing to return to, so nothing is kept.
    let dest = dir.path().join("ados-vision-fresh");
    let placed = place(&mut closed(), &dest, "unusable variant");
    assert_eq!(placed, Placed::Added);
    undo_placement(&dest, placed);
    assert_eq!(place(&mut closed(), &dest, "default build"), Placed::Added);
    assert!(!prev_sibling(&dest).exists());
}

/// Regression: installing the same build again replaced `.prev`, the one copy
/// of the previous build, with another copy of the installed one.
#[test]
fn placing_the_installed_bytes_keeps_the_previous_build() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("ados-video");
    std::fs::write(&dest, "build 1").unwrap();
    assert_eq!(place(&mut closed(), &dest, "build 2"), Placed::Replaced);
    assert_eq!(place(&mut closed(), &dest, "build 2"), Placed::Unchanged);
    assert_eq!(std::fs::read(&dest).unwrap(), b"build 2");
    assert_eq!(std::fs::read(prev_sibling(&dest)).unwrap(), b"build 1");
    assert!(!dl_sibling(&dest).exists(), "the staged copy is cleared");
}

#[test]
fn a_binary_that_cannot_be_retained_is_not_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("ados-video");
    std::fs::write(&dest, "running").unwrap();
    // A directory in the way: neither a link nor a copy can land there.
    std::fs::create_dir_all(prev_sibling(&dest).join("x")).unwrap();
    let staged = dl_sibling(&dest);
    std::fs::write(&staged, "new").unwrap();
    assert!(place_binary(&mut closed(), &staged, &dest).is_err());
    assert_eq!(std::fs::read(&dest).unwrap(), b"running");
}
