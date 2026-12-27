//! Expiry runs at most once per calendar day, in a detached child process.

use std::fs::{self, File};
use std::io;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};

use chrono::{Days, Local, NaiveDate};

use crate::config::Config;
use crate::trash;

pub const INTERNAL_FLAG: &str = "--internal-purge";
const STAMP: &str = ".last_purge";
const LOCK: &str = ".lock";

fn today() -> NaiveDate {
    Local::now().date_naive()
}

/// Starts the background purge unless one already completed today.
pub fn spawn_if_due(config: &Config) {
    let done = fs::read_to_string(config.trash_path.join(STAMP));
    if done.is_ok_and(|d| d == today().to_string()) {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    // Best effort: a failure here must not fail the removal that already happened.
    let _ = Command::new(exe)
        .arg(INTERNAL_FLAG)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn();
}

/// Deletes items in buckets dated more than `retention_days` before today.
pub fn run(config: &Config) -> io::Result<()> {
    let root = &config.trash_path;
    let Some(_lock) = lock(root)? else {
        return Ok(());
    };
    let today = today();
    let Some(cutoff) = today.checked_sub_days(Days::new(config.retention_days.into())) else {
        return Ok(());
    };
    let mut failure = None;
    for (date, bucket) in trash::buckets(root)? {
        if date >= cutoff {
            continue;
        }
        for item in trash::items_in(&bucket)? {
            if let Err(e) = trash::delete(&item) {
                failure = Some(e);
            }
        }
        let _ = fs::remove_dir(&bucket);
    }
    match failure {
        Some(e) => Err(e),
        None => fs::write(root.join(STAMP), today.to_string()),
    }
}

/// `None` when another purge holds the lock.
fn lock(root: &Path) -> io::Result<Option<File>> {
    let file = File::options()
        .create(true)
        .append(true)
        .open(root.join(LOCK))?;
    Ok(file.try_lock().is_ok().then_some(file))
}
