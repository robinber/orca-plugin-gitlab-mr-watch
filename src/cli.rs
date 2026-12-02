//! Command line: arguments, streams and exit codes.

use std::env;
use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Args, Parser, Subcommand};
use serde::Serialize;

use crate::domain::{BotId, Host};
use crate::gitlab::GlabClient;
use crate::orca::{Bot, Orca, OrcaClient, OrcaError};
use crate::process::{Cancel, Runner};
use crate::report::{Status, describe};
use crate::scan::{Mode, Scan};
use crate::scope::Scope;
use crate::tools::{self, ToolError};

/// Upper bound of one scan, below the five minutes after which the plugin gives up on it.
const SCAN_BUDGET: Duration = Duration::from_secs(240);
const LIST_BUDGET: Duration = Duration::from_secs(40);

/// Documented in the README; the plugin reads them.
#[derive(Debug, Clone, Copy)]
#[repr(u8)]
enum Exit {
    Ok = 0,
    Failed = 1,
    Usage = 2,
    Partial = 3,
    Busy = 4,
}

impl From<Exit> for ExitCode {
    fn from(exit: Exit) -> Self {
        Self::from(exit as u8)
    }
}

#[derive(Debug, Parser)]
#[command(
    name = "gitlab-mr-watch",
    version,
    about = "Watch GitLab merge requests and hand new activity to an Orca bot"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Read GitLab once and deliver what is new since the previous scan
    Scan(ScanArgs),
    /// List the bots of this computer
    Bots(BotsArgs),
}

#[derive(Debug, Args)]
struct ScanArgs {
    /// GitLab host `glab` is signed in to
    #[arg(long)]
    host: Host,
    /// Id of the bot that receives alerts; without one, alerts wait
    #[arg(long)]
    bot_id: Option<BotId>,
    /// What to follow, as a JSON object of `projects`, each with a `path` such as
    /// `group/project` and optionally `everyone` and a `label`, and of `pins` such as
    /// `group/project!12`, and `excludeArchived`. Without projects, the user's own merge requests
    /// and review requests are followed wherever they are. Unless `excludeArchived` is false,
    /// merge requests of archived projects are left out
    #[arg(long)]
    scope: Option<Scope>,
    /// Show what would be sent; record and send nothing
    #[arg(long)]
    dry_run: bool,
    /// Where scans keep their state
    #[arg(long)]
    state_dir: Option<PathBuf>,
    /// Path of the glab executable
    #[arg(long)]
    glab: Option<PathBuf>,
    /// Path of the orca executable
    #[arg(long)]
    orca: Option<PathBuf>,
    /// Stop when standard input closes, so the scan never outlives its caller
    #[arg(long)]
    stop_with_stdin: bool,
}

#[derive(Debug, Args)]
struct BotsArgs {
    /// Path of the orca executable
    #[arg(long)]
    orca: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
enum CliError {
    #[error(transparent)]
    Tool(#[from] ToolError),
    #[error("HOME is not set to an absolute path; pass --state-dir")]
    NoHome,
    #[error("the system clock is set before 1970")]
    Clock(#[source] std::time::SystemTimeError),
    #[error("cannot watch standard input")]
    Stdin(#[source] io::Error),
    #[error("cannot print the result")]
    Print(#[source] io::Error),
    #[error("cannot encode the result")]
    Encode(#[source] serde_json::Error),
    #[error("cannot list the bots")]
    Bots(#[source] OrcaError),
}

/// Runs the command line `args`, program name included, and returns its exit code.
pub fn run(args: impl IntoIterator<Item = OsString>) -> ExitCode {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            let exit = if error.use_stderr() {
                Exit::Usage
            } else {
                Exit::Ok
            };
            // Nothing is left to tell the caller when even the usage text cannot be printed.
            drop(error.print());
            return exit.into();
        }
    };
    let result = match cli.command {
        Command::Scan(args) => scan(args),
        Command::Bots(args) => bots(&args),
    };
    match result {
        Ok(exit) => exit.into(),
        // The reader of the result went away: there is nobody left to report to.
        Err(CliError::Print(error)) if error.kind() == io::ErrorKind::BrokenPipe => Exit::Ok.into(),
        Err(error) => {
            diagnose(&describe(&error));
            Exit::Failed.into()
        }
    }
}

fn scan(args: ScanArgs) -> Result<Exit, CliError> {
    let cancel = Cancel::default();
    if args.stop_with_stdin {
        stop_with_stdin(&cancel)?;
    }
    let state_dir = match args.state_dir {
        Some(dir) => dir,
        None => default_state_dir()?,
    };
    let runner = Runner::new(cancel.clone(), SCAN_BUDGET);
    let glab = tools::locate("glab", args.glab.as_deref())?;
    let orca = tools::locate("orca", args.orca.as_deref())?;
    let scan = Scan {
        gitlab: &GlabClient::new(glab, args.host.clone(), runner.clone()),
        orca: &OrcaClient::new(orca, runner),
        host: &args.host,
        scope: &args.scope.unwrap_or_default(),
        state_dir: &state_dir,
        bot: args.bot_id.as_ref(),
        mode: if args.dry_run {
            Mode::DryRun
        } else {
            Mode::Live
        },
        now_ms: now_ms()?,
        cancel: &cancel,
    };
    let mut report = match scan.run() {
        Ok(report) => report,
        Err(error) => {
            let reason = describe(&error);
            diagnose(&reason);
            scan.empty_report(Status::Failed, vec![reason])
        }
    };
    report.finished_at = now_ms()?;
    print_json(&report)?;
    Ok(match report.status {
        Status::Ok => Exit::Ok,
        Status::Partial => Exit::Partial,
        Status::Failed => Exit::Failed,
        Status::Busy => Exit::Busy,
    })
}

#[derive(Serialize)]
struct BotsReport {
    bots: Vec<Bot>,
}

fn bots(args: &BotsArgs) -> Result<Exit, CliError> {
    let runner = Runner::new(Cancel::default(), LIST_BUDGET);
    let orca = OrcaClient::new(tools::locate("orca", args.orca.as_deref())?, runner);
    let bots = orca.bots().map_err(CliError::Bots)?;
    print_json(&BotsReport { bots })?;
    Ok(Exit::Ok)
}

/// `~/Library/Application Support` on macOS, the XDG state folder elsewhere.
fn default_state_dir() -> Result<PathBuf, CliError> {
    let home = env::home_dir()
        .filter(|home| home.is_absolute())
        .ok_or(CliError::NoHome)?;
    let base = if cfg!(target_os = "macos") {
        home.join("Library/Application Support")
    } else {
        home.join(".local/state")
    };
    Ok(base.join("gitlab-mr-watch"))
}

fn now_ms() -> Result<u64, CliError> {
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(CliError::Clock)?;
    Ok(u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
}

/// Cancels the scan once standard input reaches its end, as it does when the caller exits.
fn stop_with_stdin(cancel: &Cancel) -> Result<(), CliError> {
    let cancel = cancel.clone();
    thread::Builder::new()
        .spawn(move || {
            let mut sink = [0_u8; 256];
            let mut stdin = io::stdin().lock();
            loop {
                match stdin.read(&mut sink) {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                    // An unreadable input means the caller cannot be followed any more.
                    Err(_) => break,
                }
            }
            cancel.trigger();
        })
        .map(drop)
        .map_err(CliError::Stdin)
}

fn print_json(value: &impl Serialize) -> Result<(), CliError> {
    let mut text = serde_json::to_string_pretty(value).map_err(CliError::Encode)?;
    text.push('\n');
    let mut stdout = io::stdout().lock();
    stdout
        .write_all(text.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(CliError::Print)
}

fn diagnose(message: &str) {
    // Diagnostics are best effort: the exit code carries the outcome.
    drop(writeln!(io::stderr().lock(), "gitlab-mr-watch: {message}"));
}
