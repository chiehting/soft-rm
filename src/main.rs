mod cli;
mod config;
mod fsops;
mod purge;
mod trash;

use std::process::ExitCode;

fn main() -> ExitCode {
    cli::run()
}
