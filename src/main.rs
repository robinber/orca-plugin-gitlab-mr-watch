//! Command-line entry point; everything testable lives in the library.

use std::process::ExitCode;

fn main() -> ExitCode {
    gitlab_mr_watch::run(std::env::args_os())
}
