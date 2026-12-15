//! Windows-specific no-follow open and owner-only DACL checks for corrupt auth backups.

use std::fs::{self, File};
use std::io;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::path::Path;

const GENERIC_READ: u32 = 0x8000_0000;
const READ_CONTROL: u32 = 0x0002_0000;
const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

pub(super) fn open_slot_no_follow(slot: &Path) -> io::Result<Option<File>> {
    let meta = fs::symlink_metadata(slot)?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Ok(None);
    }
    fs::OpenOptions::new()
        .read(true)
        .access_mode(GENERIC_READ | READ_CONTROL)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
        .open(slot)
        .map(Some)
}

pub(super) fn is_private_regular_file(file: &File, meta: &fs::Metadata) -> io::Result<bool> {
    Ok(meta.is_file()
        && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0
        && hermes_config::owner_only::is_file_owner_only(file)?)
}
