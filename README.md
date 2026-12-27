# soft-rm

An `rm` replacement that moves files to a trash directory. Linux and macOS.

## Install

```sh
cargo install --path .
```

Then use either of these, so that every argument is treated as a file:

```sh
alias rm='soft-rm rm'
# or, for a link named rm in a directory early in PATH
ln -s "$(command -v soft-rm)" ~/.local/bin/rm
```

Do not use `alias rm='soft-rm'`: a file named `list`, `restore`, `config`,
`empty-trash` or `help` would be read as a command.

## Removing

`soft-rm [-rRfidv] <path>...` (flags as in GNU `rm`; `-i` asks once per argument,
not once per file inside a directory).

If a path is on a different filesystem from the trash, soft-rm asks before
copying it. Without a terminal it refuses, also with `-f`. A copy keeps content,
permissions, timestamps and symlinks, but not ownership, extended attributes or
hard links.

## Managing the trash

| Command | Effect |
|---|---|
| `soft-rm list` | ID, deletion time and original path of each item |
| `soft-rm restore <ID> [--to PATH]` | Put an item back; never overwrites |
| `soft-rm empty-trash` | Delete all items after confirmation |
| `soft-rm config view` | Show settings |
| `soft-rm config set <key> <value>` | Change `trash_path` or `retention_days` |

## Configuration

`~/.config/soft-rm/config.json`, created on first run:

| Key | Default | Rule |
|---|---|---|
| `trash_path` | `~/.trash` | absolute path or `~/...`, not `/` |
| `retention_days` | `30` | 1 to 36500 |

## Expiry

Items are stored as `<trash>/<YYYYMMDD>/<id>_<HHMMSS>_<name>/`. On the first
removal of each day, a background process deletes the dated directories that are
more than `retention_days` old. Nothing is purged on days without a removal.
Entries soft-rm did not create are left alone.

## Develop

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```
