//! On-disk layout: `<trash>/<YYYYMMDD>/<id>_<HHMMSS>_<name>/{info.json,data}`.

use std::ffi::OsString;
use std::fs::{self, DirBuilder, File};
use std::io::{self, ErrorKind, Read};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Local, NaiveDate};
use serde::{Deserialize, Serialize};

use crate::fsops;

const INFO: &str = "info.json";
const DATA: &str = "data";
const BUCKET_FORMAT: &str = "%Y%m%d";
/// Keeps item directory names well under the usual 255 byte limit.
const MAX_NAME_BYTES: usize = 200;

/// A path that survives JSON even when it is not valid UTF-8.
#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum StoredPath {
    Text(String),
    Bytes(Vec<u8>),
}

#[derive(Serialize, Deserialize)]
struct Info {
    original_path: StoredPath,
    deleted_at: i64,
}

pub struct Item {
    pub id: String,
    pub dir: PathBuf,
    pub original_path: PathBuf,
    pub deleted_at: i64,
}

impl Item {
    pub fn deleted_at_local(&self) -> String {
        DateTime::from_timestamp(self.deleted_at, 0)
            .map(|t| {
                t.with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M:%S")
                    .to_string()
            })
            .unwrap_or_else(|| "?".into())
    }
}

/// Absolute form of `path` with the parent resolved but the last component kept,
/// so a symlink stays a symlink.
pub fn absolute(path: &Path) -> io::Result<PathBuf> {
    let name = match path.components().next_back() {
        Some(Component::Normal(name)) => name,
        _ => return Err(io::Error::other("refusing to operate on '.', '..' or '/'")),
    };
    let parent = match path.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    };
    Ok(fs::canonicalize(parent)?.join(name))
}

fn random_id() -> io::Result<String> {
    let mut bytes = [0u8; 4];
    File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(format!("{:08x}", u32::from_le_bytes(bytes)))
}

fn truncated(name: &[u8]) -> &[u8] {
    if name.len() <= MAX_NAME_BYTES {
        return name;
    }
    let mut end = MAX_NAME_BYTES;
    // Do not split a UTF-8 character.
    while end > 0 && (name[end] & 0b1100_0000) == 0b1000_0000 {
        end -= 1;
    }
    &name[..end]
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// Creates a new, empty item directory. `create_dir` fails on an existing name,
/// so two items can never share one.
fn create_item_dir(bucket: &Path, time: &str, name: &[u8]) -> io::Result<PathBuf> {
    loop {
        let mut dir_name = format!("{}_{time}_", random_id()?).into_bytes();
        dir_name.extend_from_slice(truncated(name));
        let dir = bucket.join(OsString::from_vec(dir_name));
        match fs::create_dir(&dir) {
            Ok(()) => return Ok(dir),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

/// Moves `path` into the trash.
pub fn put(root: &Path, path: &Path) -> io::Result<()> {
    let source = absolute(path)?;
    let meta = fs::symlink_metadata(&source)?;
    create_private_dir(root)?;
    let real_root = fs::canonicalize(root)?;
    if real_root == source || (meta.is_dir() && real_root.starts_with(&source)) {
        return Err(io::Error::other("it is or contains the trash directory"));
    }

    let now = Local::now();
    let bucket = root.join(now.format(BUCKET_FORMAT).to_string());
    create_private_dir(&bucket)?;
    let name = source.file_name().unwrap_or_default().as_bytes();
    let dir = create_item_dir(&bucket, &now.format("%H%M%S").to_string(), name)?;

    let info = Info {
        original_path: match source.to_str() {
            Some(text) => StoredPath::Text(text.to_owned()),
            None => StoredPath::Bytes(source.as_os_str().as_bytes().to_vec()),
        },
        deleted_at: now.timestamp(),
    };
    let data = dir.join(DATA);
    let result = serde_json::to_vec(&info)
        .map_err(io::Error::from)
        .and_then(|json| fs::write(dir.join(INFO), json))
        .and_then(|()| fsops::move_path(&source, &data));
    if result.is_err() && fs::symlink_metadata(&data).is_err() {
        // Nothing was moved in, so drop the empty entry.
        let _ = fs::remove_file(dir.join(INFO));
        let _ = fs::remove_dir(&dir);
    }
    result
}

/// Date buckets under `root`. Other entries are not ours and are never touched.
pub fn buckets(root: &Path) -> io::Result<Vec<(NaiveDate, PathBuf)>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.len() != 8 || !name.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        if let Ok(date) = NaiveDate::parse_from_str(name, BUCKET_FORMAT)
            && entry.file_type()?.is_dir()
        {
            found.push((date, entry.path()));
        }
    }
    Ok(found)
}

/// Items in one bucket, recognised by a readable `info.json`.
pub fn items_in(bucket: &Path) -> io::Result<Vec<Item>> {
    let mut items = Vec::new();
    for entry in fs::read_dir(bucket)? {
        let entry = entry?;
        if !entry.file_type()?.is_dir() {
            continue;
        }
        let dir = entry.path();
        let Ok(json) = fs::read(dir.join(INFO)) else {
            continue;
        };
        let Ok(info) = serde_json::from_slice::<Info>(&json) else {
            continue;
        };
        let name = entry.file_name();
        let id = name
            .as_bytes()
            .split(|&b| b == b'_')
            .next()
            .unwrap_or_default();
        items.push(Item {
            id: String::from_utf8_lossy(id).into_owned(),
            dir,
            original_path: match info.original_path {
                StoredPath::Text(text) => PathBuf::from(text),
                StoredPath::Bytes(bytes) => PathBuf::from(OsString::from_vec(bytes)),
            },
            deleted_at: info.deleted_at,
        });
    }
    Ok(items)
}

/// Every restorable item, oldest first.
pub fn list(root: &Path) -> io::Result<Vec<Item>> {
    let mut items = Vec::new();
    for (_, bucket) in buckets(root)? {
        items.extend(items_in(&bucket)?);
    }
    items.retain(|item| fs::symlink_metadata(item.dir.join(DATA)).is_ok());
    items.sort_by(|a, b| (a.deleted_at, &a.id).cmp(&(b.deleted_at, &b.id)));
    Ok(items)
}

/// Removes an item's bookkeeping, and its bucket if that leaves it empty.
fn discard_entry(dir: &Path) {
    let _ = fs::remove_file(dir.join(INFO));
    let _ = fs::remove_dir(dir);
    if let Some(bucket) = dir.parent() {
        let _ = fs::remove_dir(bucket);
    }
}

/// Permanently deletes an item. `info.json` goes last, so a partial failure
/// leaves the item listed and retried later.
pub fn delete(item: &Item) -> io::Result<()> {
    match fsops::remove_all(&item.dir.join(DATA)) {
        Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
        _ => {
            discard_entry(&item.dir);
            Ok(())
        }
    }
}

/// Restores the item with `id`, to its original path unless `to` is given.
pub fn restore(root: &Path, id: &str, to: Option<&Path>) -> io::Result<PathBuf> {
    let mut matches = list(root)?.into_iter().filter(|item| item.id == id);
    let item = matches
        .next()
        .ok_or_else(|| io::Error::other(format!("no trashed item with id '{id}'")))?;
    if matches.next().is_some() {
        return Err(io::Error::other(format!("id '{id}' is ambiguous")));
    }
    let target = to.map_or_else(|| item.original_path.clone(), Path::to_path_buf);
    if fs::symlink_metadata(&target).is_ok() {
        return Err(io::Error::other(format!(
            "'{}' already exists; choose another path with --to",
            target.display()
        )));
    }
    if let Some(parent) = target.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    fsops::move_path(&item.dir.join(DATA), &target)?;
    discard_entry(&item.dir);
    Ok(target)
}
