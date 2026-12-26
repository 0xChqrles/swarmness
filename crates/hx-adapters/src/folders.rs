//! Deleting a folder that a tool or an agent has filled.

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// Deletes a folder, also when files or folders in it are read-only. A link in it, or in its place,
/// goes, and not what it leads to.
pub fn remove_tree_force(root: &Path) -> io::Result<()> {
    match open_folders(root).and_then(|()| fs::remove_dir_all(root)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        done => done,
    }
}

/// What is in a folder can be deleted once the owner may write in the folder itself.
fn open_folders(root: &Path) -> io::Result<()> {
    let found = fs::symlink_metadata(root)?;
    if found.is_dir() {
        let mode = found.permissions().mode();
        if mode & 0o700 != 0o700 {
            fs::set_permissions(root, Permissions::from_mode(mode | 0o700))?;
        }
        for entry in fs::read_dir(root)? {
            open_folders(&entry?.path())?;
        }
    }
    Ok(())
}
