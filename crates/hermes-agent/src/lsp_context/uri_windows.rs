//! Windows NTFS reparse-point check for workspace-confined LSP paths.

use std::fs;
use std::os::windows::fs::MetadataExt as _;

const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;

pub(crate) fn is_link_metadata(meta: &fs::Metadata) -> bool {
    meta.file_type().is_symlink() || (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
}
