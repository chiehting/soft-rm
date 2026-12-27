//! Filesystem moves that never overwrite silently or lose data.

use std::fs::{self, DirBuilder, File, FileTimes, Metadata};
use std::io::{self, BufRead, ErrorKind, IsTerminal, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt, symlink};
use std::path::Path;

/// Asks a yes/no question on stderr. Anything but `y`/`yes` means no.
pub fn confirm(question: &str) -> bool {
    eprint!("{question} [y/N] ");
    let _ = io::stderr().flush();
    let mut answer = String::new();
    if io::stdin().lock().read_line(&mut answer).is_err() {
        return false;
    }
    matches!(answer.trim(), "y" | "Y" | "yes")
}

/// Moves `from` to `to`. Across filesystems this needs an interactive approval,
/// then copies and removes the source. `to` must not exist.
pub fn move_path(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Err(e) if e.kind() == ErrorKind::CrossesDevices => {
            if !io::stdin().is_terminal() {
                return Err(io::Error::other(
                    "destination is on another filesystem; copying needs confirmation from a terminal",
                ));
            }
            let question = format!(
                "soft-rm: '{}' is on another filesystem; copy it to '{}' and remove the original?",
                from.display(),
                to.display()
            );
            if !confirm(&question) {
                return Err(io::Error::other("copy declined; nothing was changed"));
            }
            copy_then_remove(from, to)
        }
        result => result,
    }
}

pub fn copy_then_remove(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(to).is_ok() {
        return Err(io::Error::other(format!(
            "'{}' already exists",
            to.display()
        )));
    }
    if let Err(e) = copy_tree(from, to) {
        let _ = remove_all(to);
        return Err(e);
    }
    let removed = if fs::symlink_metadata(from)?.is_dir() {
        fs::remove_dir_all(from)
    } else {
        fs::remove_file(from)
    };
    // The copy is complete at this point, so it is kept even if removal fails.
    removed.map_err(|e| {
        io::Error::other(format!(
            "copied to '{}', but removing the original failed: {e}",
            to.display()
        ))
    })
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        symlink(fs::read_link(from)?, to)
    } else if kind.is_dir() {
        // Private until the source permissions are applied.
        DirBuilder::new().mode(0o700).create(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
        // Applied last: the source mode may be read-only.
        set_times(&File::open(to)?, &meta)?;
        fs::set_permissions(to, meta.permissions())
    } else if kind.is_file() {
        let mut source = File::open(from)?;
        let mut target = File::options()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(to)?;
        io::copy(&mut source, &mut target)?;
        set_times(&target, &meta)?;
        target.set_permissions(meta.permissions())?;
        target.sync_all()
    } else {
        Err(io::Error::other(format!(
            "'{}' is a special file and cannot be copied",
            from.display()
        )))
    }
}

fn set_times(file: &File, meta: &Metadata) -> io::Result<()> {
    file.set_times(
        FileTimes::new()
            .set_accessed(meta.accessed()?)
            .set_modified(meta.modified()?),
    )
}

/// Permanently removes a file or tree, including read-only directories inside it.
/// Symlinks are removed, never followed.
pub fn remove_all(path: &Path) -> io::Result<()> {
    if !fs::symlink_metadata(path)?.is_dir() {
        return fs::remove_file(path);
    }
    if fs::remove_dir_all(path).is_ok() {
        return Ok(());
    }
    make_writable(path);
    fs::remove_dir_all(path)
}

fn make_writable(dir: &Path) {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return;
    };
    if !meta.is_dir() {
        return;
    }
    let mode = meta.permissions().mode();
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(mode | 0o700));
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        make_writable(&entry.path());
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::net::UnixListener;
    use std::time::UNIX_EPOCH;

    use super::*;

    #[test]
    fn copy_keeps_content_modes_times_and_links() {
        let tmp = tempfile::tempdir().unwrap();
        let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
        fs::create_dir_all(from.join("sub")).unwrap();
        fs::write(from.join("sub/f"), "body").unwrap();
        fs::set_permissions(from.join("sub/f"), fs::Permissions::from_mode(0o640)).unwrap();
        File::open(from.join("sub/f"))
            .unwrap()
            .set_modified(UNIX_EPOCH)
            .unwrap();
        symlink("sub/f", from.join("link")).unwrap();

        copy_then_remove(&from, &to).unwrap();

        assert!(!from.exists());
        assert_eq!(fs::read_to_string(to.join("sub/f")).unwrap(), "body");
        let meta = fs::metadata(to.join("sub/f")).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o640);
        assert_eq!(meta.modified().unwrap(), UNIX_EPOCH);
        assert_eq!(fs::read_link(to.join("link")).unwrap(), Path::new("sub/f"));
    }

    #[test]
    fn failed_copy_keeps_the_source_and_leaves_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let (from, to) = (tmp.path().join("from"), tmp.path().join("to"));
        fs::create_dir(&from).unwrap();
        fs::write(from.join("f"), "body").unwrap();
        // A socket cannot be copied.
        let _socket = UnixListener::bind(from.join("s")).unwrap();

        assert!(copy_then_remove(&from, &to).is_err());

        assert!(from.join("f").exists());
        assert!(!to.exists());
    }
}
