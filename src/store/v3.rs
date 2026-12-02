//! State written by version 0.4.0 (format 3) and 0.3.0 (format 2, without approvals and merges).
//!
//! Those versions watched only the user's own merge requests and review requests, wherever they
//! were. Their alerts are kept as they were attempted, and what they did not read counts as never
//! read, so it is silent.

use std::collections::BTreeMap;

use serde::Deserialize;

use crate::domain::MrId;
use crate::merges::MergeLog;
use crate::watch::{Known, PendingAlert, ReviewState, Targets, WatchState, WatchedMr};

pub(super) const FORMAT_VERSION: u32 = 3;
/// Format 3 without approvals and merges.
pub(super) const FORMAT_WITHOUT_APPROVALS: u32 = 2;

#[derive(Deserialize)]
pub(super) struct State {
    pub(super) authored: Known<Authored>,
    pub(super) reviews: Known<BTreeMap<MrId, ReviewState>>,
    #[serde(default)]
    pub(super) merges: Known<MergeLog>,
    pub(super) outbox: Vec<PendingAlert>,
}

/// The user's open merge requests, the newest and what was known of each.
#[derive(Deserialize)]
pub(super) struct Authored {
    highest_id: Option<MrId>,
    mrs: BTreeMap<MrId, WatchedMr>,
}

impl State {
    pub(super) fn upgrade(self) -> WatchState {
        let (authored, watched) = match self.authored {
            Known::Yes(Authored { highest_id, mrs }) => (Known::Yes(highest_id), mrs),
            Known::No => (Known::No, BTreeMap::new()),
        };
        WatchState {
            authored,
            watched,
            reviews: self.reviews,
            merges: self.merges,
            targets: Targets::default(),
            outbox: self.outbox,
        }
    }
}
