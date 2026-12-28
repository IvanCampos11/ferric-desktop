use super::*;

fn tree(root: &Path) {
    fs::create_dir_all(root.join("data/deep")).unwrap();
    fs::create_dir_all(root.join("empty")).unwrap();
    fs::write(root.join("game.bin"), vec![7u8; BUF * 2 + 123]).unwrap();
    fs::write(root.join("data/deep/a.txt"), b"hello").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        fs::write(root.join("run.sh"), b"#!/bin/sh\n").unwrap();
        fs::set_permissions(root.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
        symlink("game.bin", root.join("link")).unwrap();
    }
}

#[test]
fn copies_and_verifies_a_tree() {
    let tmp = tempfile::tempdir().unwrap();
    let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
    tree(&from);
    let entries = list(&from).unwrap();
    let mut copied = 0;
    copy_tree(&from, &to, &entries, &mut |n| copied += n).unwrap();
    assert_eq!(copied, file_bytes(&entries));
    assert!(to.join("empty").is_dir());
    assert_eq!(fs::read(to.join("data/deep/a.txt")).unwrap(), b"hello");
    assert!(verify_tree(&from, &to, &entries, &mut |_| {})
        .unwrap()
        .is_none());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(to.join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
        assert_eq!(
            fs::read_link(to.join("link")).unwrap(),
            Path::new("game.bin")
        );
    }
    // No half-written files left behind.
    assert!(!to.join("game.bin.ferric-part").exists());
}

#[test]
fn verify_catches_a_changed_or_missing_file() {
    let tmp = tempfile::tempdir().unwrap();
    let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
    tree(&from);
    let entries = list(&from).unwrap();
    copy_tree(&from, &to, &entries, &mut |_| {}).unwrap();

    // Same size, one byte different, far into the file.
    let mut bytes = fs::read(to.join("game.bin")).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(to.join("game.bin"), bytes).unwrap();
    let bad = verify_tree(&from, &to, &entries, &mut |_| {}).unwrap();
    assert_eq!(bad, Some(PathBuf::from("game.bin")));

    fs::remove_file(to.join("game.bin")).unwrap();
    let bad = verify_tree(&from, &to, &entries, &mut |_| {}).unwrap();
    assert_eq!(bad, Some(PathBuf::from("game.bin")));
}

#[test]
fn a_second_try_skips_finished_files_and_redoes_partial_ones() {
    let tmp = tempfile::tempdir().unwrap();
    let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
    tree(&from);
    let entries = list(&from).unwrap();
    copy_tree(&from, &to, &entries, &mut |_| {}).unwrap();

    // A crash left one file cut short under its part name, another gone.
    fs::remove_file(to.join("game.bin")).unwrap();
    fs::write(to.join("game.bin.ferric-part"), b"cut").unwrap();
    fs::remove_file(to.join("data/deep/a.txt")).unwrap();

    let mut copied = 0;
    copy_tree(&from, &to, &entries, &mut |n| copied += n).unwrap();
    assert_eq!(copied, file_bytes(&entries), "skipped files still count");
    assert!(verify_tree(&from, &to, &entries, &mut |_| {})
        .unwrap()
        .is_none());
    assert!(!to.join("game.bin.ferric-part").exists());
}

#[test]
fn one_move_at_a_time() {
    let m = Moving::default();
    assert!(m.begin("a"));
    assert!(m.is_moving("a"));
    assert!(!m.begin("b"));
    m.end("a");
    assert!(!m.is_moving("a"));
    assert!(m.begin("b"));
}
