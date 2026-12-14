use super::*;
use tempfile::tempdir;

/// Yields `data`, running `hook` once before the first byte is staged.
struct HookReader<F: FnOnce()> {
    hook: Option<F>,
    data: &'static [u8],
}

impl<F: FnOnce()> Read for HookReader<F> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(hook) = self.hook.take() {
            hook();
        }
        self.data.read(buf)
    }
}

fn write(root: &Path, rel: &str) -> Result<WrittenFileOutcome, ConfinedFsError> {
    write_confined_file(root, Path::new(rel), &mut &b"data"[..], RestoredFileMeta::default())
}

#[test]
fn relative_roots_directory_leaves_and_invalid_names_are_refused() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("dir")).unwrap();

    assert!(matches!(
        write(Path::new("relative"), "file.txt"),
        Err(ConfinedFsError::CreateDir(e)) if e.kind() == ErrorKind::InvalidInput
    ));
    let err = write(&root, "dir").unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("not a regular file")),
        "{err:?}"
    );
    let err = write(&root, "bad*name").unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("inspect existing leaf failed")),
        "{err:?}"
    );
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
}

#[test]
fn temp_creation_and_rename_failures_are_reported() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    std::fs::write(root.join("plain.txt"), b"plain").unwrap();
    std::fs::create_dir(root.join("occupied")).unwrap();

    // A file handle cannot serve as the parent directory of a relative create.
    let not_dir = File::open(root.join("plain.txt")).unwrap();
    let err = create_sibling_temp_file(&not_dir, None).unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("create temp file failed")),
        "{err:?}"
    );

    // A rename never replaces a directory.
    let parent = ensure_confined_dir(&root, Path::new("")).unwrap();
    let tmp_file = create_sibling_temp_file(&parent, None).unwrap();
    let err =
        rename_handle_in_same_dir(&parent, &tmp_file, OsStr::new("occupied"), true).unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("rename temp file failed")),
        "{err:?}"
    );
    // Nor does a rename for an absent leaf replace a file.
    let err =
        rename_handle_in_same_dir(&parent, &tmp_file, OsStr::new("plain.txt"), false).unwrap_err();
    mark_delete_on_close(&tmp_file);
    drop(tmp_file);
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("rename temp file failed")),
        "{err:?}"
    );
    assert!(root.join("occupied").is_dir());
    assert_eq!(std::fs::read(root.join("plain.txt")).unwrap(), b"plain");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
}

fn assert_restore_refused(root: &Path, mut reader: impl Read) {
    let meta = RestoredFileMeta::default();
    let err = write_confined_file(root, Path::new("new.txt"), &mut reader, meta).unwrap_err();
    assert!(
        matches!(&err, ConfinedFsError::Extract(e) if e.to_string().contains("rename temp file failed")),
        "{err:?}"
    );
    assert_eq!(std::fs::read_dir(root).unwrap().count(), 2);
}

#[test]
fn a_leaf_that_appears_after_inspection_is_never_replaced() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (outside, competitor) = (root.join("outside.txt"), root.join("new.txt"));
    std::fs::write(&outside, b"outside").unwrap();

    let create_file = || std::fs::write(&competitor, b"competing").unwrap();
    assert_restore_refused(&root, HookReader { hook: Some(create_file), data: b"restored" });
    assert_eq!(std::fs::read(&competitor).unwrap(), b"competing");
    std::fs::remove_file(&competitor).unwrap();

    let create_link = || std::os::windows::fs::symlink_file(&outside, &competitor).unwrap();
    assert_restore_refused(&root, HookReader { hook: Some(create_link), data: b"restored" });
    assert_eq!(std::fs::read_link(&competitor).unwrap(), outside);
    assert_eq!(std::fs::read(&outside).unwrap(), b"outside");
}

#[test]
fn file_index_fallback_identifies_files_stably() {
    let tmp = tempdir().unwrap();
    let (a, b) = (tmp.path().join("a.txt"), tmp.path().join("b.txt"));
    std::fs::write(&a, b"a").unwrap();
    std::fs::write(&b, b"b").unwrap();

    let id_a = file_index_from_handle(&File::open(&a).unwrap()).unwrap();
    assert_eq!(id_a, file_index_from_handle(&File::open(&a).unwrap()).unwrap());
    assert_ne!(id_a, file_index_from_handle(&File::open(&b).unwrap()).unwrap());
}
