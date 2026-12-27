use std::fs;
use std::io::{self, ErrorKind};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const DEFAULT_RETENTION_DAYS: u32 = 30;
const MAX_RETENTION_DAYS: u32 = 36_500;

#[derive(Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub trash_path: PathBuf,
    pub retention_days: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            trash_path: PathBuf::from("~/.trash"),
            retention_days: DEFAULT_RETENTION_DAYS,
        }
    }
}

fn home() -> io::Result<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("HOME is not set to an absolute path"))
}

fn file_path() -> io::Result<PathBuf> {
    Ok(home()?.join(".config/soft-rm/config.json"))
}

fn expand(path: PathBuf) -> io::Result<PathBuf> {
    match path.strip_prefix("~") {
        Ok(rest) => Ok(home()?.join(rest)),
        Err(_) => Ok(path),
    }
}

/// Reads the file as written (no `~` expansion), creating it with defaults if missing.
fn read_raw() -> io::Result<Config> {
    let path = file_path()?;
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::other(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == ErrorKind::NotFound => {
            let config = Config {
                trash_path: expand(Config::default().trash_path)?,
                ..Config::default()
            };
            write(&config)?;
            Ok(config)
        }
        Err(e) => Err(io::Error::other(format!("{}: {e}", path.display()))),
    }
}

fn validate(config: &Config) -> io::Result<()> {
    if !config.trash_path.is_absolute() {
        return Err(io::Error::other("trash_path must be an absolute path"));
    }
    if config.trash_path.parent().is_none() {
        return Err(io::Error::other("trash_path must not be /"));
    }
    if !(1..=MAX_RETENTION_DAYS).contains(&config.retention_days) {
        return Err(io::Error::other(format!(
            "retention_days must be between 1 and {MAX_RETENTION_DAYS}"
        )));
    }
    Ok(())
}

fn write(config: &Config) -> io::Result<()> {
    let path = file_path()?;
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    let mut json = serde_json::to_vec_pretty(config)?;
    json.push(b'\n');
    // Write then rename so a concurrent reader never sees a partial file.
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    fs::write(&tmp, json)?;
    fs::rename(&tmp, &path)
}

pub fn load() -> io::Result<Config> {
    let mut config = read_raw()?;
    config.trash_path = expand(config.trash_path)?;
    validate(&config)?;
    Ok(config)
}

pub fn set(key: &str, value: &str) -> io::Result<()> {
    let mut config = read_raw()?;
    match key {
        "trash_path" => config.trash_path = expand(PathBuf::from(value))?,
        "retention_days" => {
            config.retention_days = value
                .parse()
                .map_err(|_| io::Error::other(format!("not a whole number: '{value}'")))?
        }
        _ => {
            return Err(io::Error::other(format!(
                "unknown key '{key}' (expected trash_path or retention_days)"
            )));
        }
    }
    config.trash_path = expand(config.trash_path)?;
    validate(&config)?;
    write(&config)
}
