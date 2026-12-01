//! Orca access through its own CLI: the bot list and handoffs.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::domain::BotId;
use crate::process::{self, Output, RunError, Runner};

/// The sender shown to the bot. A plugin worker has no Orca terminal or session, and Orca
/// requires every sender to name itself.
pub(crate) const SENDER: &str = "gitlab-mr-watch";

const LIST_TIMEOUT: Duration = Duration::from_secs(30);
const SEND_TIMEOUT: Duration = Duration::from_secs(60);

/// Orca error codes after which a request id can never be sent again.
const SPENT_REQUEST_CODES: [&str; 2] = ["operation_unknown", "request_mismatch"];

/// What the watcher asks of Orca.
pub(crate) trait Orca {
    fn bots(&self) -> Result<Vec<Bot>, OrcaError>;
    /// Delivers `mail` at most once per request id.
    fn hand_off(&self, mail: &Handoff) -> Result<(), OrcaError>;
    /// Whether Orca recorded that the request was carried out. Read-only.
    fn has_landed(&self, request_id: Uuid) -> Result<bool, OrcaError>;
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Bot {
    pub(crate) id: BotId,
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) paused: bool,
}

/// One message, frozen once attempted: Orca replays a request id only for identical content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Handoff {
    pub(crate) request_id: Uuid,
    pub(crate) bot: BotId,
    pub(crate) subject: String,
    pub(crate) body: String,
}

impl Handoff {
    /// Whether sending `self` again is sending `other`.
    pub(crate) fn says_the_same(&self, other: &Self) -> bool {
        self.bot == other.bot && self.subject == other.subject && self.body == other.body
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum OrcaError {
    #[error("orca {action} did not run")]
    Run {
        action: &'static str,
        #[source]
        source: RunError,
    },
    #[error("orca {action} was refused: {message}")]
    Refused {
        action: &'static str,
        code: String,
        message: String,
    },
    #[error("orca {action} failed: {reason}")]
    Failed {
        action: &'static str,
        reason: String,
    },
    #[error("orca {action} printed unexpected data")]
    Decode {
        action: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

impl OrcaError {
    /// Whether the request id must be replaced before the next attempt.
    pub(crate) fn spends_request_id(&self) -> bool {
        matches!(self, Self::Refused { code, .. } if SPENT_REQUEST_CODES.contains(&code.as_str()))
    }
}

/// [`Orca`] over the `orca` executable, always on this computer's own runtime.
#[derive(Debug)]
pub(crate) struct OrcaClient {
    program: PathBuf,
    runner: Runner,
}

impl OrcaClient {
    pub(crate) fn new(program: PathBuf, runner: Runner) -> Self {
        Self { program, runner }
    }

    fn call(
        &self,
        action: &'static str,
        args: impl IntoIterator<Item = OsString>,
        stdin: Option<Vec<u8>>,
        timeout: Duration,
    ) -> Result<Output, OrcaError> {
        let mut command = process::command(&self.program, args);
        // Set by Orca for its plugin workers; the launcher picks its own runtime.
        command.env_remove("ELECTRON_RUN_AS_NODE");
        self.runner
            .run(command, stdin, timeout)
            .map_err(|source| OrcaError::Run { action, source })
    }
}

impl Orca for OrcaClient {
    fn bots(&self) -> Result<Vec<Bot>, OrcaError> {
        const ACTION: &str = "bot list";
        let args = ["bot", "list", "--environment", "local", "--json"];
        let output = self.call(ACTION, args.map(Into::into), None, LIST_TIMEOUT)?;
        answer::<BotList>(ACTION, &output).map(|list| list.bots)
    }

    fn hand_off(&self, mail: &Handoff) -> Result<(), OrcaError> {
        const ACTION: &str = "orchestration send";
        let args: [OsString; 17] = [
            "orchestration".into(),
            "send".into(),
            "--environment".into(),
            "local".into(),
            "--from".into(),
            SENDER.into(),
            "--to".into(),
            format!("bot:{}", mail.bot.as_str()).into(),
            "--type".into(),
            "handoff".into(),
            "--subject".into(),
            mail.subject.clone().into(),
            "--body-file".into(),
            "-".into(),
            "--retry-request".into(),
            mail.request_id.to_string().into(),
            "--json".into(),
        ];
        let body = mail.body.clone().into_bytes();
        let output = self.call(ACTION, args, Some(body), SEND_TIMEOUT)?;
        answer::<serde::de::IgnoredAny>(ACTION, &output).map(|_| ())
    }

    fn has_landed(&self, request_id: Uuid) -> Result<bool, OrcaError> {
        const ACTION: &str = "orchestration request-show";
        let args: [OsString; 7] = [
            "orchestration".into(),
            "request-show".into(),
            "--environment".into(),
            "local".into(),
            "--request".into(),
            request_id.to_string().into(),
            "--json".into(),
        ];
        let output = self.call(ACTION, args, None, LIST_TIMEOUT)?;
        answer::<Request>(ACTION, &output).map(|request| request.state == RequestState::Completed)
    }
}

#[derive(Debug, Deserialize)]
struct BotList {
    bots: Vec<Bot>,
}

#[derive(Debug, Deserialize)]
struct Request {
    state: RequestState,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum RequestState {
    Completed,
    /// Still running, or its outcome was lost in a restart.
    Pending,
    /// Orca has no trace of it.
    Absent,
}

#[derive(Deserialize)]
struct Envelope<T> {
    ok: bool,
    result: Option<T>,
    error: Option<Refusal>,
}

#[derive(Deserialize)]
struct Refusal {
    code: String,
    message: String,
}

/// Judges a `--json` answer. Success needs both the exit status and the envelope to say so.
fn answer<T: for<'de> Deserialize<'de>>(
    action: &'static str,
    output: &Output,
) -> Result<T, OrcaError> {
    let envelope: Envelope<T> = match serde_json::from_slice(&output.stdout) {
        Ok(envelope) => envelope,
        Err(source) if output.status.success() => {
            return Err(OrcaError::Decode { action, source });
        }
        // A command that died before its answer explains itself on stderr, if at all.
        Err(_) => {
            return Err(OrcaError::Failed {
                action,
                reason: process::failure_reason(output),
            });
        }
    };
    match envelope {
        Envelope {
            ok: true,
            result: Some(result),
            ..
        } if output.status.success() => Ok(result),
        Envelope {
            error: Some(Refusal { code, message }),
            ..
        } => Err(OrcaError::Refused {
            action,
            code,
            message,
        }),
        _ => Err(OrcaError::Failed {
            action,
            reason: process::failure_reason(output),
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    use super::*;

    fn output(exit: i32, stdout: &str, stderr: &str) -> Output {
        Output {
            status: ExitStatus::from_raw(exit << 8),
            stdout: stdout.into(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn bot_list_keeps_ids_names_and_paused_flags() {
        let stdout = r#"{"id":"r","ok":true,"result":{"bots":[
            {"id":"b-1","name":"Un","agent":"claude","paused":false,"linked":[]},
            {"id":"b-2","name":"Deux","paused":true},
            {"id":"b-3","name":"Trois"}],"unreachable":[]}}"#;
        let bots = answer::<BotList>("bot list", &output(0, stdout, ""))
            .unwrap()
            .bots;
        let seen: Vec<_> = bots
            .iter()
            .map(|bot| (bot.id.as_str(), bot.name.as_str(), bot.paused))
            .collect();
        assert_eq!(
            seen,
            [
                ("b-1", "Un", false),
                ("b-2", "Deux", true),
                ("b-3", "Trois", false)
            ]
        );
    }

    #[test]
    fn a_refusal_keeps_its_code_and_message() {
        let stdout = r#"{"ok":false,"error":{"code":"runtime_error","message":"There is no bot","data":{}}}"#;
        let error = answer::<BotList>("bot list", &output(1, stdout, "")).unwrap_err();
        assert_eq!(
            error.to_string(),
            "orca bot list was refused: There is no bot"
        );
        assert!(!error.spends_request_id());
    }

    #[test]
    fn only_dead_request_ids_are_replaced() {
        for (code, spent) in [
            ("operation_unknown", true),
            ("request_mismatch", true),
            ("runtime_timeout", false),
            ("runtime_unavailable", false),
        ] {
            let stdout = format!(r#"{{"ok":false,"error":{{"code":"{code}","message":"m"}}}}"#);
            let error = answer::<BotList>("send", &output(1, &stdout, "")).unwrap_err();
            assert_eq!(error.spends_request_id(), spent, "{code}");
        }
    }

    #[test]
    fn a_request_state_orca_does_not_document_is_an_error() {
        let state = |state: &str| {
            let stdout = format!(r#"{{"ok":true,"result":{{"requestId":"r","state":"{state}"}}}}"#);
            answer::<Request>("request-show", &output(0, &stdout, "")).map(|request| request.state)
        };
        assert_eq!(state("completed").unwrap(), RequestState::Completed);
        assert_eq!(state("pending").unwrap(), RequestState::Pending);
        assert_eq!(state("absent").unwrap(), RequestState::Absent);
        assert!(matches!(
            state("replayed").unwrap_err(),
            OrcaError::Decode { .. }
        ));
    }

    #[test]
    fn a_repeat_has_the_same_bot_and_text() {
        let mail = |bot: &str, subject: &str, body: &str| Handoff {
            request_id: Uuid::new_v4(),
            bot: bot.parse().unwrap(),
            subject: subject.into(),
            body: body.into(),
        };
        assert!(mail("a", "s", "b").says_the_same(&mail("a", "s", "b")));
        for other in [
            mail("x", "s", "b"),
            mail("a", "x", "b"),
            mail("a", "s", "x"),
        ] {
            assert!(!mail("a", "s", "b").says_the_same(&other));
        }
    }

    #[test]
    fn success_needs_exit_status_and_envelope() {
        let ok = r#"{"ok":true,"result":{"bots":[]}}"#;
        assert!(answer::<BotList>("x", &output(0, ok, "")).is_ok());
        assert!(answer::<BotList>("x", &output(1, ok, "")).is_err());
        assert!(answer::<BotList>("x", &output(0, r#"{"ok":false}"#, "")).is_err());
        assert!(matches!(
            answer::<BotList>("x", &output(0, "not json", "")).unwrap_err(),
            OrcaError::Decode { .. }
        ));
        assert_eq!(
            answer::<BotList>("x", &output(127, "", "orca: not running\n"))
                .unwrap_err()
                .to_string(),
            "orca x failed: orca: not running"
        );
    }
}
