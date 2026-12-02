//! What one scan did, as the JSON the plugin reads.

use std::error::Error;

use serde::Serialize;

use crate::domain::BotId;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Status {
    /// Everything was read, and nothing is left to deliver.
    Ok,
    /// Something could not be read or delivered. Later scans catch up.
    Partial,
    /// Nothing was recorded.
    Failed,
    /// Another scan is running.
    Busy,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScanReport {
    pub(crate) status: Status,
    pub(crate) dry_run: bool,
    pub(crate) host: String,
    pub(crate) finished_at: u64,
    pub(crate) user: Option<String>,
    /// Whether anything was read for the first time, hence silently.
    pub(crate) baseline: bool,
    pub(crate) authored: usize,
    pub(crate) reviews: usize,
    /// Open merge requests of others watched through a followed project or a pin.
    pub(crate) followed: usize,
    pub(crate) alerts: Vec<AlertReport>,
    /// What needs the user now, already told or not: for the panel, never for a bot. Theirs come
    /// first; beyond [`crate::watch::ATTENTION_LIMIT`], the rest is only counted.
    pub(crate) attention: Vec<AttentionReport>,
    /// How many merge requests need the user, listed or not.
    pub(crate) attention_total: usize,
    /// Alerts kept for a later scan.
    pub(crate) pending: usize,
    pub(crate) recipient: Recipient,
    pub(crate) errors: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AlertReport {
    pub(crate) reference: String,
    /// The merge request's page, when GitLab gave the expected address.
    pub(crate) url: Option<String>,
    pub(crate) headlines: Vec<String>,
    pub(crate) delivery: Delivery,
    /// The message itself, in a dry run only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) message: Option<MessageReport>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AttentionReport {
    pub(crate) reference: String,
    pub(crate) url: Option<String>,
    pub(crate) problems: Vec<String>,
    /// This scan could not read it again: the problems are the last ones known.
    pub(crate) stale: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct MessageReport {
    pub(crate) subject: String,
    pub(crate) body: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Delivery {
    Sent,
    Pending,
    DryRun,
}

/// Where the selected bot stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "camelCase")]
pub(crate) enum Recipient {
    NotSelected,
    Available {
        id: BotId,
        name: String,
    },
    Paused {
        id: BotId,
        name: String,
    },
    /// No bot of this computer has this id.
    Missing {
        id: BotId,
    },
    /// The bot list could not be read, or was not needed.
    Unchecked {
        id: BotId,
    },
}

/// An error and every cause behind it, on one line.
pub(crate) fn describe(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut cause = error.source();
    while let Some(error) = cause {
        text.push_str(": ");
        text.push_str(&error.to_string());
        cause = error.source();
    }
    text
}
