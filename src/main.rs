use std::process::ExitCode;

use clap::Parser;

fn main() -> ExitCode {
    match wt_gc::run(wt_gc::cli::Cli::parse()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            eprintln!("error: {error:#}");
            ExitCode::FAILURE
        }
    }
}
