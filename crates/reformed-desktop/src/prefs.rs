//! A profile's yes/no settings: one small file each in its home, saying `yes` or `no`.

use std::io::{self, Write};
use std::path::Path;

/// The flag `name` in `home`: `Some(true)` for `yes`, `Some(false)` for `no`, and `None` when
/// the file is missing or says neither.
pub fn read_flag(home: &Path, name: &str) -> Option<bool> {
    match std::fs::read_to_string(home.join(name)).ok()?.trim() {
        "yes" => Some(true),
        "no" => Some(false),
        _ => None,
    }
}

/// Saves the flag `name` in `home`. It is written to a new `<name>.tmp` and renamed over the file,
/// so a link at either path is replaced rather than written through; if that fails, removing the
/// copy is attempted.
pub fn write_flag(home: &Path, name: &str, on: bool) -> io::Result<()> {
    let tmp = home.join(format!("{name}.tmp"));
    // A copy left by a crash, or a link put there, goes first: the copy is always a new file.
    let _ = std::fs::remove_file(&tmp);
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .and_then(|mut file| file.write_all(if on { b"yes\n" } else { b"no\n" }))
        .and_then(|()| std::fs::rename(&tmp, home.join(name)))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

#[cfg(test)]
mod tests {
    use super::{read_flag, write_flag};

    #[test]
    fn a_flag_replaces_the_file_before_it() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("flag"), "maybe").unwrap();
        assert_eq!(read_flag(home.path(), "flag"), None);
        write_flag(home.path(), "flag", true).unwrap();
        assert_eq!(read_flag(home.path(), "flag"), Some(true));
        write_flag(home.path(), "flag", false).unwrap();
        let saved = std::fs::read_to_string(home.path().join("flag")).unwrap();
        assert_eq!(saved, "no\n");
        assert!(!home.path().join("flag.tmp").exists());
    }

    #[test]
    fn a_copy_left_behind_is_replaced() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("flag.tmp"), "junk").unwrap();
        write_flag(home.path(), "flag", true).unwrap();
        assert_eq!(read_flag(home.path(), "flag"), Some(true));
        assert!(!home.path().join("flag.tmp").exists());
    }

    #[test]
    fn a_flag_that_cannot_be_saved_leaves_no_copy() {
        let home = tempfile::tempdir().unwrap();
        // A folder where the flag goes cannot be replaced by a file.
        std::fs::create_dir(home.path().join("flag")).unwrap();
        assert!(write_flag(home.path(), "flag", true).is_err());
        assert!(home.path().join("flag").is_dir());
        assert!(!home.path().join("flag.tmp").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_where_the_flag_goes_is_replaced_not_followed() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = home.path().join("elsewhere");
        std::fs::write(&elsewhere, "untouched").unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.path().join("flag")).unwrap();
        write_flag(home.path(), "flag", true).unwrap();
        let link = std::fs::symlink_metadata(home.path().join("flag")).unwrap();
        assert!(link.file_type().is_file());
        assert_eq!(read_flag(home.path(), "flag"), Some(true));
        assert_eq!(std::fs::read_to_string(elsewhere).unwrap(), "untouched");
    }

    #[cfg(unix)]
    #[test]
    fn a_link_where_the_copy_goes_is_not_followed() {
        let home = tempfile::tempdir().unwrap();
        let elsewhere = home.path().join("elsewhere");
        std::fs::write(&elsewhere, "untouched").unwrap();
        std::os::unix::fs::symlink(&elsewhere, home.path().join("flag.tmp")).unwrap();
        write_flag(home.path(), "flag", true).unwrap();
        assert_eq!(read_flag(home.path(), "flag"), Some(true));
        assert_eq!(std::fs::read_to_string(elsewhere).unwrap(), "untouched");
    }
}
