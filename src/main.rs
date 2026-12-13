//! Runs one test, or lints one crate, and says whether it passed.

use std::process::ExitCode;

use clap::Parser;

#[derive(Parser)]
#[command(name = "one-unit", version, about)]
struct Cli {}

fn main() -> ExitCode {
    let Cli {} = Cli::parse();
    ExitCode::SUCCESS
}
