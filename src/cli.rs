use std::ffi::OsString;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use crate::config::{self, Config};
use crate::{fsops, purge, trash};

const SUBCOMMANDS: [&str; 5] = ["list", "restore", "empty-trash", "config", "help"];

/// Move files to the trash instead of deleting them.
#[derive(Parser)]
#[command(
    name = "soft-rm",
    version,
    after_help = "Other commands: list, restore <ID>, empty-trash, config (see `soft-rm help`).\n\
                  `soft-rm rm ...` or a link named `rm` treats every argument as a file."
)]
struct Remove {
    /// Remove directories and their contents
    #[arg(short, long, visible_short_alias = 'R', overrides_with = "recursive")]
    recursive: bool,
    /// Ignore missing files and never prompt before removing
    #[arg(short, long, overrides_with_all = ["force", "interactive"])]
    force: bool,
    /// Prompt before each removal
    #[arg(short, overrides_with_all = ["force", "interactive"])]
    interactive: bool,
    /// Remove empty directories
    #[arg(short, long, overrides_with = "dir")]
    dir: bool,
    /// Report what is being done
    #[arg(short, long, overrides_with = "verbose")]
    verbose: bool,
    files: Vec<PathBuf>,
}

#[derive(Parser)]
#[command(name = "soft-rm", version)]
struct Manage {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Show what is in the trash
    List,
    /// Put a trashed item back
    Restore {
        id: String,
        /// Restore to this path instead of the original one
        #[arg(long)]
        to: Option<PathBuf>,
    },
    /// Permanently delete everything in the trash
    EmptyTrash,
    /// View or change settings
    #[command(subcommand)]
    Config(ConfigCommand),
}

#[derive(Subcommand)]
enum ConfigCommand {
    View,
    Set { key: String, value: String },
}

pub fn run() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    if args.len() == 2 && args[1] == purge::INTERNAL_FLAG {
        return report(config::load().and_then(|c| purge::run(&c)).map(|()| true));
    }
    let as_rm = args.first().and_then(|a| Path::new(a).file_name()) == Some("rm".as_ref());
    if !as_rm {
        match args.get(1).and_then(|a| a.to_str()) {
            Some("rm") => {
                args.remove(1);
            }
            Some(word) if SUBCOMMANDS.contains(&word) => {
                return report(manage(Manage::parse_from(args).command));
            }
            _ => {}
        }
    }
    report(remove(Remove::parse_from(args)))
}

fn report(result: io::Result<bool>) -> ExitCode {
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("soft-rm: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `Ok(false)` means at least one operand failed and was already reported.
fn remove(options: Remove) -> io::Result<bool> {
    if options.files.is_empty() {
        if options.force {
            return Ok(true);
        }
        eprintln!("soft-rm: missing operand (try --help)");
        return Ok(false);
    }
    let config = config::load()?;
    let mut ok = true;
    let mut trashed = false;
    for file in &options.files {
        match remove_one(&config, &options, file) {
            Ok(moved) => trashed |= moved,
            Err(e) => {
                eprintln!("soft-rm: cannot remove '{}': {e}", file.display());
                ok = false;
            }
        }
    }
    if trashed {
        purge::spawn_if_due(&config);
    }
    Ok(ok)
}

fn remove_one(config: &Config, options: &Remove, file: &Path) -> io::Result<bool> {
    let meta = match fs::symlink_metadata(file) {
        Ok(meta) => meta,
        Err(e) if options.force && e.kind() == ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    // `link/` resolves to the target; moving the link itself would surprise.
    if file.as_os_str().as_encoded_bytes().ends_with(b"/") {
        let bare: PathBuf = file.components().collect();
        if fs::symlink_metadata(bare)?.is_symlink() {
            return Err(io::Error::other(
                "Not a directory (symlink with trailing slash)",
            ));
        }
    }
    if meta.is_dir() && !options.recursive {
        if !options.dir {
            return Err(io::Error::other("Is a directory"));
        }
        if fs::read_dir(file)?.next().is_some() {
            return Err(io::Error::other("Directory not empty"));
        }
    }
    if options.interactive && !fsops::confirm(&format!("soft-rm: remove '{}'?", file.display())) {
        return Ok(false);
    }
    trash::put(&config.trash_path, file)?;
    if options.verbose {
        println!("removed '{}'", file.display());
    }
    Ok(true)
}

fn manage(command: Command) -> io::Result<bool> {
    match command {
        Command::Config(ConfigCommand::Set { key, value }) => config::set(&key, &value)?,
        Command::Config(ConfigCommand::View) => {
            let config = config::load()?;
            println!("trash_path: {}", config.trash_path.display());
            println!("retention_days: {}", config.retention_days);
        }
        Command::List => {
            for item in trash::list(&config::load()?.trash_path)? {
                println!(
                    "{}  {}  {}",
                    item.id,
                    item.deleted_at_local(),
                    item.original_path.display()
                );
            }
        }
        Command::Restore { id, to } => {
            let target = trash::restore(&config::load()?.trash_path, &id, to.as_deref())?;
            println!("restored '{}'", target.display());
        }
        Command::EmptyTrash => return empty_trash(&config::load()?),
    }
    Ok(true)
}

fn empty_trash(config: &Config) -> io::Result<bool> {
    let mut items = Vec::new();
    for (_, bucket) in trash::buckets(&config.trash_path)? {
        items.extend(trash::items_in(&bucket)?);
    }
    if items.is_empty() {
        println!("Trash is already empty.");
        return Ok(true);
    }
    let question = format!("Permanently delete {} items?", items.len());
    if !fsops::confirm(&question) {
        println!("Operation cancelled.");
        return Ok(true);
    }
    let mut failed = 0;
    for item in &items {
        if let Err(e) = trash::delete(item) {
            eprintln!("soft-rm: cannot delete '{}': {e}", item.dir.display());
            failed += 1;
        }
    }
    println!("Deleted {} items.", items.len() - failed);
    Ok(failed == 0)
}
