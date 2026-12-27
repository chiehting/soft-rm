use std::fs;
use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use tempfile::TempDir;

/// Every test gets its own HOME, so the real config and trash are never used.
struct Env {
    home: TempDir,
}

impl Env {
    fn new() -> Self {
        Env {
            home: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.home.path().join(rel)
    }

    fn file(&self, rel: &str, body: &str) -> PathBuf {
        let path = self.path(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, body).unwrap();
        path
    }

    fn run_with(&self, args: &[&str], input: &str) -> Output {
        let mut child = Command::new(env!("CARGO_BIN_EXE_soft-rm"))
            .args(args)
            .env("HOME", self.home.path())
            .current_dir(self.home.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        // The child may exit without reading, which closes the pipe.
        let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
        child.wait_with_output().unwrap()
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_with(args, "")
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.run(args);
        assert!(out.status.success(), "{args:?}: {out:?}");
        String::from_utf8(out.stdout).unwrap()
    }

    fn ids(&self) -> Vec<String> {
        self.ok(&["list"])
            .lines()
            .map(|l| l.split_whitespace().next().unwrap().to_owned())
            .collect()
    }

    /// Plants an item dated far in the past.
    fn old_item(&self) -> PathBuf {
        let dir = self.path(".trash/20000101/deadbeef_000000_old");
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("info.json"),
            r#"{"original_path":"/x/old","deleted_at":946684800}"#,
        )
        .unwrap();
        fs::write(dir.join("data"), "old").unwrap();
        dir
    }
}

fn wait_until(mut done: impl FnMut() -> bool) -> bool {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

#[test]
fn first_run_creates_default_config() {
    let env = Env::new();
    let view = env.ok(&["config", "view"]);
    assert!(view.contains("retention_days: 30"));
    assert!(view.contains(env.path(".trash").to_str().unwrap()));
    assert!(env.path(".config/soft-rm/config.json").is_file());
}

#[test]
fn same_name_items_are_both_kept_and_restorable() {
    let env = Env::new();
    env.file("a/f", "1");
    env.file("b/f", "2");
    env.ok(&["a/f", "b/f"]);
    let ids = env.ids();
    assert_eq!(ids.len(), 2);
    for id in &ids {
        env.ok(&["restore", id]);
    }
    assert_eq!(fs::read_to_string(env.path("a/f")).unwrap(), "1");
    assert_eq!(fs::read_to_string(env.path("b/f")).unwrap(), "2");
    assert!(env.ids().is_empty());
}

#[test]
fn restore_never_overwrites() {
    let env = Env::new();
    env.file("f", "old");
    env.ok(&["f"]);
    env.file("f", "new");
    let id = env.ids().remove(0);
    assert!(!env.run(&["restore", &id]).status.success());
    assert_eq!(fs::read_to_string(env.path("f")).unwrap(), "new");
    env.ok(&["restore", &id, "--to", "g"]);
    assert_eq!(fs::read_to_string(env.path("g")).unwrap(), "old");
}

#[test]
fn rm_flags() {
    let env = Env::new();
    env.file("d/f", "");
    fs::create_dir(env.path("empty")).unwrap();

    assert!(!env.run(&["d"]).status.success());
    assert!(!env.run(&["-d", "d"]).status.success());
    assert!(env.path("d/f").exists());
    env.ok(&["-d", "empty"]);
    assert!(env.ok(&["-rfv", "d"]).contains("removed 'd'"));

    assert!(!env.run(&["missing"]).status.success());
    env.ok(&["-f", "missing"]);
    env.ok(&["-f"]);
    assert!(!env.run(&[]).status.success());

    env.file("keep", "");
    assert!(env.run_with(&["-i", "keep"], "n\n").status.success());
    assert!(env.path("keep").exists());
    assert!(env.run_with(&["-f", "-i", "keep"], "y\n").status.success());
    assert!(!env.path("keep").exists());
}

#[test]
fn refuses_dot_and_the_trash_itself() {
    let env = Env::new();
    env.file("f", "");
    env.ok(&["f"]);
    for target in [".", "..", ".trash", env.home.path().to_str().unwrap()] {
        assert!(!env.run(&["-r", target]).status.success(), "{target}");
    }
    assert_eq!(env.ids().len(), 1);
}

#[test]
fn symlinks_are_moved_not_followed() {
    let env = Env::new();
    env.file("d/f", "");
    symlink("d", env.path("link")).unwrap();
    assert!(!env.run(&["-r", "link/"]).status.success());
    env.ok(&["link"]);
    assert!(env.path("d/f").exists());
    assert!(fs::symlink_metadata(env.path("link")).is_err());
}

#[test]
fn rm_mode_treats_subcommand_names_as_files() {
    let env = Env::new();
    env.file("list", "");
    env.file("config", "");
    env.ok(&["rm", "list", "config"]);
    assert!(!env.path("list").exists() && !env.path("config").exists());

    env.file("restore", "");
    symlink(env!("CARGO_BIN_EXE_soft-rm"), env.path("rm")).unwrap();
    let status = Command::new(env.path("rm"))
        .arg("restore")
        .env("HOME", env.home.path())
        .current_dir(env.home.path())
        .status()
        .unwrap();
    assert!(status.success() && !env.path("restore").exists());
}

#[test]
fn long_and_non_ascii_names() {
    let env = Env::new();
    let name = "長".repeat(85);
    env.file(&name, "x");
    env.ok(&[&name]);
    let id = env.ids().remove(0);
    env.ok(&["restore", &id]);
    assert!(env.path(&name).exists());
}

#[test]
fn background_purge_removes_only_expired_items() {
    let env = Env::new();
    let old = env.old_item();
    let foreign = env.file(".trash/20000101/not-ours/keep", "");
    let loose = env.file(".trash/loose", "");
    let file = env.file("fresh", "");
    // An old mtime must not make a just-trashed file expire.
    fs::File::open(&file)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    env.ok(&["fresh"]);
    assert!(wait_until(|| env.path(".trash/.last_purge").exists()));
    assert!(!old.exists());
    assert!(foreign.exists() && loose.exists());
    assert_eq!(env.ids().len(), 1);
}

#[test]
fn empty_trash_asks_first_and_handles_read_only_dirs() {
    let env = Env::new();
    env.file("d/sub/f", "");
    fs::set_permissions(env.path("d/sub"), fs::Permissions::from_mode(0o500)).unwrap();
    env.ok(&["-r", "d"]);
    assert!(env.run_with(&["empty-trash"], "n\n").status.success());
    assert_eq!(env.ids().len(), 1);
    assert!(env.run_with(&["empty-trash"], "y\n").status.success());
    assert!(env.ids().is_empty());
}

#[test]
fn config_set_validates() {
    let env = Env::new();
    for (key, value) in [
        ("retention_days", "abc"),
        ("retention_days", "0"),
        ("trash_path", "relative"),
        ("trash_path", "/"),
        ("nokey", "1"),
    ] {
        assert!(!env.run(&["config", "set", key, value]).status.success());
    }
    env.ok(&["config", "set", "retention_days", "7"]);
    env.ok(&["config", "set", "trash_path", "~/t"]);
    let view = env.ok(&["config", "view"]);
    assert!(view.contains("retention_days: 7"));
    assert!(view.contains(env.path("t").to_str().unwrap()));
}

#[test]
fn cross_filesystem_without_terminal_changes_nothing() {
    let env = Env::new();
    let Ok(other) = tempfile::tempdir_in("/dev/shm") else {
        return;
    };
    let device = |p: &std::path::Path| fs::metadata(p).unwrap().dev();
    if device(other.path()) == device(env.home.path()) {
        return;
    }
    let file = other.path().join("f");
    fs::write(&file, "x").unwrap();
    for args in [
        vec![file.to_str().unwrap()],
        vec!["-f", file.to_str().unwrap()],
    ] {
        assert!(!env.run_with(&args, "y\n").status.success());
    }
    assert!(file.exists());
    assert!(env.ids().is_empty());
}
