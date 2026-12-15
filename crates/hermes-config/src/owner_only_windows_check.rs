use std::fs::File;
use std::io;

use super::{current_user, sddl, Current, Descriptor};

/// Whether `file` (opened with `READ_CONTROL`) is owned by the current user
/// with the protected owner-only DACL this module creates.
pub fn is_file_owner_only(file: &File) -> io::Result<bool> {
    let expected = Descriptor::parse(&sddl(&current_user()?, false))?;
    Current::read(file)?.matches(&expected)
}
