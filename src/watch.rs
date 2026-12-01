//! The pure core: compares one observation of GitLab with what earlier scans knew.
//!
//! The first successful reading of anything is its baseline and is silent. A reading that
//! failed leaves what was known untouched, so the next scan compares against the same facts.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::domain::{
    Approval, MergedMr, MrId, MrRef, Note, NoteId, OpenMr, Pipeline, PipelineId, ReviewProgress,
    UserId,
};
use crate::merges::MergeLog;
use crate::orca::Handoff;
use crate::timestamp::Timestamp;

/// Comments, and approvals, named per merge request; the rest is counted.
pub(crate) const NAMED_IDS: usize = 5;
/// How long a merge request that is no longer listed is remembered, for when it reopens.
const RETENTION_MS: u64 = 180 * 24 * 60 * 60 * 1000;

/// A fact that may not have been read: ever, in [`WatchState`], or by one scan, in an
/// [`Observation`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Known<T> {
    #[default]
    No,
    Yes(T),
}

impl<T> Known<T> {
    pub(crate) fn is_known(&self) -> bool {
        matches!(self, Self::Yes(_))
    }

    pub(crate) fn map<U>(self, change: impl FnOnce(T) -> U) -> Known<U> {
        match self {
            Self::Yes(value) => Known::Yes(change(value)),
            Self::No => Known::No,
        }
    }
}

/// Everything remembered between scans.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WatchState {
    pub(crate) authored: Known<AuthoredState>,
    pub(crate) reviews: Known<BTreeMap<MrId, ReviewState>>,
    /// Absent from state format 2, hence not known.
    #[serde(default)]
    pub(crate) merges: Known<MergeLog>,
    /// Alerts no bot has received yet, oldest first.
    pub(crate) outbox: Vec<PendingAlert>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct AuthoredState {
    /// Newest merge request seen so far. Ids follow creation order, so an unknown one above it is
    /// new, and an unknown one below it was closed at the baseline and reopened since.
    highest_id: Option<MrId>,
    mrs: BTreeMap<MrId, AuthoredMrState>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct AuthoredMrState {
    notes: Known<BTreeSet<NoteId>>,
    pipeline: Known<Option<Pipeline>>,
    /// When each person approved, for approvals withdrawn since too. Absent from state format 2,
    /// hence not known.
    #[serde(default)]
    approvals: Known<BTreeMap<UserId, Option<Timestamp>>>,
    last_seen_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReviewState {
    /// Whether the last listing held it.
    requested: bool,
    progress: Known<ReviewProgress>,
    last_seen_ms: u64,
}

/// One reading of GitLab. What could not be read is not known.
#[derive(Debug, Default)]
pub(crate) struct Observation {
    pub(crate) authored: Known<Vec<AuthoredMr>>,
    pub(crate) reviews: Known<Vec<ReviewRequest>>,
    /// Listed as [`WatchState::merges`] asks: the last ones while it is not known, all those that
    /// may be new after that.
    pub(crate) merged: Known<Vec<MergedMr>>,
    /// The merge requests [`WatchState::merged_to_read`] named.
    pub(crate) last_readings: Vec<AuthoredMr>,
}

#[derive(Debug)]
pub(crate) struct AuthoredMr {
    pub(crate) mr: MrRef,
    pub(crate) notes: Known<Vec<Note>>,
    /// The merge request may have no pipeline at all.
    pub(crate) pipeline: Known<Option<Pipeline>>,
    pub(crate) approvals: Known<Vec<Approval>>,
}

impl AuthoredMr {
    fn is_whole(&self) -> bool {
        self.notes.is_known() && self.pipeline.is_known() && self.approvals.is_known()
    }
}

#[derive(Debug)]
pub(crate) struct ReviewRequest {
    pub(crate) open: OpenMr,
    pub(crate) progress: Known<ReviewProgress>,
}

/// All that is new on one merge request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Alert {
    pub(crate) mr: MrRef,
    pub(crate) news: News,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct News {
    pub(crate) review_request: Option<ReviewRequestKind>,
    pub(crate) comments: NewComments,
    pub(crate) failed_pipeline: Option<PipelineId>,
    /// Who approved. Absent from state format 2, like the merge.
    #[serde(default)]
    pub(crate) approvals: BTreeSet<UserId>,
    #[serde(default)]
    pub(crate) merged: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReviewRequestKind {
    First,
    /// Asked again after a submitted review.
    Again,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct NewComments {
    pub(crate) total: usize,
    /// The oldest of them, at most [`NAMED_IDS`].
    pub(crate) notes: Vec<NoteId>,
}

impl News {
    fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Adds later news about the same merge request.
    fn absorb(&mut self, later: Self) {
        self.review_request = later.review_request.or(self.review_request.take());
        self.comments.total += later.comments.total;
        let room = NAMED_IDS.saturating_sub(self.comments.notes.len());
        self.comments
            .notes
            .extend(later.comments.notes.into_iter().take(room));
        self.failed_pipeline = later.failed_pipeline.or(self.failed_pipeline.take());
        self.approvals.extend(later.approvals);
        self.merged |= later.merged;
    }
}

/// An alert waiting for its bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingAlert {
    pub(crate) alert: Alert,
    /// The message of the latest attempt, whose outcome may be unknown.
    pub(crate) attempt: Option<Handoff>,
}

impl WatchState {
    /// Queues an alert, joining it to one about the same merge request that was never sent.
    ///
    /// An attempted alert stays as it was sent: its outcome may be unknown, and Orca only
    /// recognizes a retry with identical content.
    pub(crate) fn enqueue(&mut self, alert: Alert) {
        let waiting = self
            .outbox
            .iter_mut()
            .find(|pending| pending.attempt.is_none() && pending.alert.mr.id == alert.mr.id);
        match waiting {
            Some(pending) => {
                pending.alert.mr = alert.mr;
                pending.alert.news.absorb(alert.news);
            }
            None => self.outbox.push(PendingAlert {
                alert,
                attempt: None,
            }),
        }
    }

    /// The merge requests to read a last time, given the merged ones just listed.
    pub(crate) fn merged_to_read(&self, merged: &[MergedMr]) -> Vec<MrRef> {
        match &self.merges {
            Known::Yes(log) => log.to_read(merged),
            Known::No => Vec::new(),
        }
    }

    /// Records `observation` and returns what is new in it, one alert per merge request.
    pub(crate) fn observe(
        &mut self,
        observation: Observation,
        me: UserId,
        now_ms: u64,
    ) -> Vec<Alert> {
        let mut news: BTreeMap<MrId, Alert> = BTreeMap::new();
        let mut add = |mr: MrRef, found: News| {
            if !found.is_empty() {
                news.entry(mr.id)
                    .or_insert_with(|| Alert {
                        mr,
                        news: News::default(),
                    })
                    .news
                    .absorb(found);
            }
        };
        // A merge request unknown until it merged is compared like those opened meanwhile.
        let newest_before = match &self.authored {
            Known::Yes(known) => Known::Yes(known.highest_id),
            Known::No => Known::No,
        };
        if let Known::Yes(authored) = observation.authored {
            for (mr, found) in self.observe_authored(authored, &newest_before, me, now_ms) {
                add(mr, found);
            }
        }
        if let Known::Yes(merged) = observation.merged {
            for (mr, found) in self.observe_merges(merged, now_ms) {
                add(mr, found);
            }
        }
        for (mr, found) in
            self.observe_last_readings(observation.last_readings, &newest_before, me, now_ms)
        {
            add(mr, found);
        }
        if let Known::Yes(reviews) = observation.reviews {
            for (mr, found) in self.observe_reviews(reviews, now_ms) {
                add(mr, found);
            }
        }
        news.into_values().collect()
    }

    fn observe_authored(
        &mut self,
        listed: Vec<AuthoredMr>,
        newest_before: &Known<Option<MrId>>,
        me: UserId,
        now_ms: u64,
    ) -> Vec<(MrRef, News)> {
        let mut known = match std::mem::take(&mut self.authored) {
            Known::Yes(known) => known,
            Known::No => AuthoredState::default(),
        };
        let found = listed
            .into_iter()
            .map(|read| known.observe(read, newest_before, me, now_ms))
            .collect();
        known
            .mrs
            .retain(|_, entry| is_retained(entry.last_seen_ms, now_ms));
        self.authored = Known::Yes(known);
        found
    }

    fn observe_merges(&mut self, merged: Vec<MergedMr>, now_ms: u64) -> Vec<(MrRef, News)> {
        let Known::Yes(log) = &mut self.merges else {
            self.merges = Known::Yes(MergeLog::starting_after(&merged));
            return Vec::new();
        };
        log.record(merged, now_ms)
            .into_iter()
            .map(|mr| {
                let news = News {
                    merged: true,
                    ..News::default()
                };
                (mr, news)
            })
            .collect()
    }

    /// What came to merged merge requests between the scan before and their merge.
    fn observe_last_readings(
        &mut self,
        readings: Vec<AuthoredMr>,
        newest_before: &Known<Option<MrId>>,
        me: UserId,
        now_ms: u64,
    ) -> Vec<(MrRef, News)> {
        let mut found = Vec::new();
        for read in readings {
            if read.is_whole()
                && let Known::Yes(log) = &mut self.merges
            {
                log.finish(read.mr.id);
            }
            // Without a listing of open ones there is nothing to compare with.
            if let Known::Yes(known) = &mut self.authored {
                found.push(known.observe(read, newest_before, me, now_ms));
            }
        }
        if let Known::Yes(log) = &mut self.merges {
            log.give_up_late_readings(now_ms);
        }
        found
    }

    fn observe_reviews(&mut self, listed: Vec<ReviewRequest>, now_ms: u64) -> Vec<(MrRef, News)> {
        let (mut known, is_baseline) = match std::mem::take(&mut self.reviews) {
            Known::Yes(known) => (known, false),
            Known::No => (BTreeMap::new(), true),
        };
        let listed: BTreeMap<MrId, ReviewRequest> = listed
            .into_iter()
            .map(|request| (request.open.mr.id, request))
            .collect();
        for (id, entry) in &mut known {
            entry.requested &= listed.contains_key(id);
        }
        let mut found = Vec::new();
        for (id, ReviewRequest { open, progress }) in listed {
            let entry = known.entry(id).or_insert_with(|| ReviewState {
                requested: is_baseline,
                progress: Known::No,
                last_seen_ms: now_ms,
            });
            let submitted_before = entry.progress == Known::Yes(ReviewProgress::Submitted);
            let asked_again = submitted_before && progress == Known::Yes(ReviewProgress::Awaiting);
            let review_request = (!entry.requested || asked_again).then_some(if submitted_before {
                ReviewRequestKind::Again
            } else {
                ReviewRequestKind::First
            });
            entry.requested = true;
            entry.last_seen_ms = now_ms;
            if progress.is_known() {
                entry.progress = progress;
            }
            found.push((
                open.mr,
                News {
                    review_request,
                    ..News::default()
                },
            ));
        }
        known.retain(|_, entry| is_retained(entry.last_seen_ms, now_ms));
        self.reviews = Known::Yes(known);
        found
    }
}

impl AuthoredState {
    /// Compares one reading with the one before. `newest_before` is the newest merge request of the
    /// previous scans, when there were any.
    fn observe(
        &mut self,
        read: AuthoredMr,
        newest_before: &Known<Option<MrId>>,
        me: UserId,
        now_ms: u64,
    ) -> (MrRef, News) {
        let AuthoredMr {
            mr,
            notes,
            pipeline,
            approvals,
        } = read;
        let is_new = matches!(newest_before, Known::Yes(newest) if Some(mr.id) > *newest);
        let entry = self.mrs.entry(mr.id).or_insert_with(|| {
            if is_new {
                AuthoredMrState::empty(now_ms)
            } else {
                AuthoredMrState::unread(now_ms)
            }
        });
        entry.last_seen_ms = now_ms;
        let mut news = News::default();
        if let Known::Yes(notes) = notes {
            news.comments = entry.observe_notes(&notes, me);
        }
        if let Known::Yes(pipeline) = pipeline {
            news.failed_pipeline = entry.observe_pipeline(pipeline);
        }
        if let Known::Yes(approvals) = approvals {
            news.approvals = entry.observe_approvals(&approvals);
        }
        self.highest_id = self.highest_id.max(Some(mr.id));
        (mr, news)
    }
}

impl AuthoredMrState {
    /// Everything read on it will be news.
    fn empty(now_ms: u64) -> Self {
        Self {
            notes: Known::Yes(BTreeSet::new()),
            pipeline: Known::Yes(None),
            approvals: Known::Yes(BTreeMap::new()),
            last_seen_ms: now_ms,
        }
    }

    /// The first reading of everything will be silent.
    fn unread(now_ms: u64) -> Self {
        Self {
            notes: Known::No,
            pipeline: Known::No,
            approvals: Known::No,
            last_seen_ms: now_ms,
        }
    }

    fn observe_notes(&mut self, notes: &[Note], me: UserId) -> NewComments {
        let comments = notes.iter().filter(|note| !note.system);
        let ids = comments.clone().map(|note| note.id);
        let Known::Yes(seen) = &mut self.notes else {
            self.notes = Known::Yes(ids.collect());
            return NewComments::default();
        };
        let mut fresh: Vec<NoteId> = comments
            .filter(|note| !seen.contains(&note.id) && note.author != Some(me))
            .map(|note| note.id)
            .collect();
        // Ids are kept even when a reading misses them, as one from a late replica may.
        seen.extend(ids);
        fresh.sort_unstable();
        NewComments {
            total: fresh.len(),
            notes: fresh.into_iter().take(NAMED_IDS).collect(),
        }
    }

    /// A failure is news once per run of a pipeline: a retry that fails again is news again.
    fn observe_pipeline(&mut self, pipeline: Option<Pipeline>) -> Option<PipelineId> {
        let Known::Yes(before) =
            std::mem::replace(&mut self.pipeline, Known::Yes(pipeline.clone()))
        else {
            return None;
        };
        let now = pipeline.filter(Pipeline::has_failed)?;
        let already_failed =
            before.is_some_and(|before| before.id == now.id && before.has_failed());
        (!already_failed).then_some(now.id)
    }

    /// An approval is news when it is the first of a person or dated after their last one. Those
    /// without a date are told apart by their withdrawal, when a scan saw it.
    fn observe_approvals(&mut self, approvals: &[Approval]) -> BTreeSet<UserId> {
        let Known::Yes(seen) = &mut self.approvals else {
            let seen = approvals.iter().map(|one| (one.approver, one.at));
            self.approvals = Known::Yes(seen.collect());
            return BTreeSet::new();
        };
        // A dated approval is remembered, so a reading that misses it does not make it new.
        seen.retain(|approver, at| {
            at.is_some() || approvals.iter().any(|one| one.approver == *approver)
        });
        let mut fresh = BTreeSet::new();
        for Approval { approver, at } in approvals {
            match seen.get_mut(approver) {
                None => {
                    seen.insert(*approver, *at);
                    fresh.insert(*approver);
                }
                Some(before) => {
                    if before.is_some() && *at > *before {
                        fresh.insert(*approver);
                    }
                    *before = (*at).max(*before);
                }
            }
        }
        fresh
    }
}

fn is_retained(last_seen_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(last_seen_ms) <= RETENTION_MS
}

#[cfg(test)]
mod tests {
    use crate::domain::{MrIid, ProjectId};

    use super::*;

    const NOW: u64 = 1_000_000_000_000;

    const NONE: [u64; 0] = [];

    const ME: UserId = UserId(1);
    const ALICE: UserId = UserId(2);

    fn mr(id: u64) -> MrRef {
        MrRef {
            id: MrId(id),
            iid: MrIid(id),
            project_id: ProjectId(3),
            link: None,
        }
    }

    fn note(id: u64, author: UserId) -> Note {
        Note {
            id: NoteId(id),
            author: Some(author),
            system: false,
        }
    }

    fn pipeline(id: u64, status: &str) -> Pipeline {
        Pipeline {
            id: PipelineId(id),
            status: status.into(),
        }
    }

    fn authored(id: u64, notes: &[u64], pipeline: Option<Pipeline>) -> AuthoredMr {
        AuthoredMr {
            mr: mr(id),
            notes: Known::Yes(notes.iter().map(|id| note(*id, ALICE)).collect()),
            pipeline: Known::Yes(pipeline),
            approvals: Known::Yes(Vec::new()),
        }
    }

    /// Approved by each account at a second of a given minute, or at an unknown time.
    fn approved(id: u64, approvals: &[(u64, Option<u32>)]) -> AuthoredMr {
        let approvals = approvals.iter().map(|(approver, second)| Approval {
            approver: UserId(*approver),
            at: second.map(at),
        });
        AuthoredMr {
            approvals: Known::Yes(approvals.collect()),
            ..authored(id, &[], None)
        }
    }

    fn at(second: u32) -> Timestamp {
        format!("2001-09-09T01:46:{second:02}Z").parse().unwrap()
    }

    fn merged(id: u64, second: u32) -> MergedMr {
        MergedMr {
            mr: mr(id),
            merged_at: Some(at(second)),
            updated_at: at(second),
        }
    }

    fn unread(id: u64) -> AuthoredMr {
        AuthoredMr {
            mr: mr(id),
            notes: Known::No,
            pipeline: Known::No,
            approvals: Known::No,
        }
    }

    fn review(id: u64, progress: Known<ReviewProgress>) -> ReviewRequest {
        ReviewRequest {
            open: OpenMr {
                mr: mr(id),
                author: UserId(5),
            },
            progress,
        }
    }

    fn see_authored(state: &mut WatchState, listed: Vec<AuthoredMr>) -> Vec<Alert> {
        let observation = Observation {
            authored: Known::Yes(listed),
            ..Observation::default()
        };
        state.observe(observation, ME, NOW)
    }

    /// A scan that lists open and merged merge requests and reads what it must of the merged ones.
    fn see_merged(
        state: &mut WatchState,
        open: Vec<AuthoredMr>,
        merged: Vec<MergedMr>,
        last_reading: impl Fn(u64) -> AuthoredMr,
    ) -> Vec<Alert> {
        let to_read = state.merged_to_read(&merged);
        let observation = Observation {
            authored: Known::Yes(open),
            merged: Known::Yes(merged),
            last_readings: to_read.iter().map(|mr| last_reading(mr.id.0)).collect(),
            ..Observation::default()
        };
        state.observe(observation, ME, NOW)
    }

    /// One scan with merge request 10 open and 5 merged before.
    fn after_merge_baseline() -> WatchState {
        let mut state = WatchState::default();
        let alerts = see_merged(
            &mut state,
            vec![authored(10, &[100], None)],
            vec![merged(5, 0)],
            unread,
        );
        assert_eq!(alerts, []);
        state
    }

    fn approvers(alerts: &[Alert]) -> Vec<u64> {
        alerts
            .iter()
            .flat_map(|alert| &alert.news.approvals)
            .map(|user| user.0)
            .collect()
    }

    fn merges(alerts: &[Alert]) -> Vec<u64> {
        alerts
            .iter()
            .filter(|alert| alert.news.merged)
            .map(|alert| alert.mr.id.0)
            .collect()
    }

    fn see_reviews(state: &mut WatchState, listed: Vec<ReviewRequest>) -> Vec<Alert> {
        let observation = Observation {
            reviews: Known::Yes(listed),
            ..Observation::default()
        };
        state.observe(observation, ME, NOW)
    }

    fn comment_ids(alerts: &[Alert]) -> Vec<u64> {
        alerts
            .iter()
            .flat_map(|alert| &alert.news.comments.notes)
            .map(|note| note.0)
            .collect()
    }

    #[test]
    fn first_reading_is_silent_and_an_identical_one_stays_silent() {
        let mut state = WatchState::default();
        let observation = || Observation {
            authored: Known::Yes(vec![AuthoredMr {
                approvals: approved(10, &[(2, Some(1)), (3, None)]).approvals,
                ..authored(10, &[100, 101], Some(pipeline(7, "failed")))
            }]),
            reviews: Known::Yes(vec![review(20, Known::Yes(ReviewProgress::Awaiting))]),
            merged: Known::Yes(vec![merged(5, 0), merged(6, 1)]),
            last_readings: Vec::new(),
        };
        assert_eq!(state.observe(observation(), ME, NOW), []);
        let baseline = state.clone();
        assert_eq!(state.observe(observation(), ME, NOW), []);
        assert_eq!(state, baseline);
    }

    #[test]
    fn comments_are_news_once_unless_mine_or_written_by_gitlab() {
        let mut state = WatchState::default();
        see_authored(&mut state, vec![authored(10, &[100], None)]);
        let mut next = authored(10, &[100], None);
        let system = Note {
            system: true,
            ..note(103, ALICE)
        };
        let anonymous = Note {
            author: None,
            ..note(104, ME)
        };
        next.notes = Known::Yes(vec![
            note(100, ALICE),
            note(102, ALICE),
            note(101, ME),
            system,
            anonymous,
        ]);
        let alerts = see_authored(&mut state, vec![next]);
        assert_eq!(comment_ids(&alerts), [102, 104]);
        let seen = authored(10, &[100, 101, 102, 104], None);
        assert_eq!(see_authored(&mut state, vec![seen]), []);
    }

    #[test]
    fn a_comment_with_a_lower_id_than_a_seen_one_is_still_news() {
        let mut state = WatchState::default();
        see_authored(&mut state, vec![authored(10, &[100, 105], None)]);
        let alerts = see_authored(&mut state, vec![authored(10, &[100, 103, 105], None)]);
        assert_eq!(comment_ids(&alerts), [103]);
    }

    #[test]
    fn a_comment_one_reading_missed_is_not_news_again() {
        let mut state = WatchState::default();
        see_authored(&mut state, vec![authored(10, &[100, 101], None)]);
        assert_eq!(
            see_authored(&mut state, vec![authored(10, &[100], None)]),
            []
        );
        assert_eq!(
            see_authored(&mut state, vec![authored(10, &[100, 101], None)]),
            []
        );
    }

    #[test]
    fn a_merge_request_opened_after_the_baseline_brings_all_its_news() {
        let mut state = WatchState::default();
        see_authored(&mut state, vec![authored(10, &[], None)]);
        let new = authored(11, &[110], Some(pipeline(8, "failed")));
        let alerts = see_authored(&mut state, vec![authored(10, &[], None), new]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].mr.id, MrId(11));
        assert_eq!(alerts[0].news.comments.total, 1);
        assert!(alerts[0].news.failed_pipeline.is_some());
    }

    #[test]
    fn an_old_merge_request_that_reopens_unknown_starts_with_a_baseline() {
        let mut state = WatchState::default();
        see_authored(&mut state, vec![authored(10, &[], None)]);
        let reopened = || authored(4, &[40], Some(pipeline(2, "failed")));
        assert_eq!(see_authored(&mut state, vec![reopened()]), []);
        let alerts = see_authored(&mut state, vec![authored(4, &[40, 41], None)]);
        assert_eq!(comment_ids(&alerts), [41]);
    }

    #[test]
    fn a_known_merge_request_that_reopens_brings_what_was_written_meanwhile() {
        let mut state = WatchState::default();
        see_authored(&mut state, vec![authored(10, &[100], None)]);
        assert_eq!(see_authored(&mut state, vec![]), []);
        let alerts = see_authored(&mut state, vec![authored(10, &[100, 101], None)]);
        assert_eq!(comment_ids(&alerts), [101]);
    }

    #[test]
    fn a_pipeline_failure_is_news_once_per_run() {
        let mut state = WatchState::default();
        let mut failure = |now: Option<Pipeline>| {
            see_authored(&mut state, vec![authored(10, &[], now)])
                .first()
                .and_then(|alert| alert.news.failed_pipeline)
                .map(|id| id.0)
        };
        assert_eq!(failure(None), None, "baseline");
        assert_eq!(failure(Some(pipeline(7, "running"))), None);
        assert_eq!(failure(Some(pipeline(7, "failed"))), Some(7));
        assert_eq!(failure(Some(pipeline(7, "failed"))), None, "same failure");
        assert_eq!(failure(Some(pipeline(7, "running"))), None, "retried");
        assert_eq!(
            failure(Some(pipeline(7, "failed"))),
            Some(7),
            "retry failed"
        );
        assert_eq!(
            failure(Some(pipeline(8, "failed"))),
            Some(8),
            "new pipeline"
        );
        assert_eq!(failure(Some(pipeline(8, "success"))), None);
        assert_eq!(failure(Some(pipeline(9, "canceled"))), None);
    }

    #[test]
    fn review_requests_are_news_when_added_repeated_or_asked_again() {
        use ReviewProgress::{Awaiting, Started, Submitted};
        let mut state = WatchState::default();
        let mut ask = |listed: &[(u64, ReviewProgress)]| -> Vec<(u64, bool)> {
            let listed = listed
                .iter()
                .map(|(id, progress)| review(*id, Known::Yes(*progress)))
                .collect();
            see_reviews(&mut state, listed)
                .iter()
                .filter_map(|alert| {
                    let kind = alert.news.review_request?;
                    Some((alert.mr.id.0, kind == ReviewRequestKind::Again))
                })
                .collect()
        };
        assert_eq!(ask(&[(20, Awaiting)]), [], "baseline");
        assert_eq!(
            ask(&[(20, Started), (21, Awaiting)]),
            [(21, false)],
            "added"
        );
        assert_eq!(ask(&[(20, Awaiting), (21, Awaiting)]), [], "draft dropped");
        assert_eq!(ask(&[(20, Submitted), (21, Awaiting)]), [], "reviewed");
        assert_eq!(
            ask(&[(20, Awaiting), (21, Awaiting)]),
            [(20, true)],
            "again"
        );
        assert_eq!(ask(&[(20, Awaiting)]), [], "removed");
        assert_eq!(
            ask(&[(20, Awaiting), (21, Awaiting)]),
            [(21, false)],
            "added back"
        );
    }

    #[test]
    fn an_approval_is_news_once_whoever_gives_it() {
        let mut state = WatchState::default();
        let mut see = |approvals: &[(u64, Option<u32>)]| -> Vec<u64> {
            approvers(&see_authored(&mut state, vec![approved(10, approvals)]))
        };
        assert_eq!(see(&[(2, Some(1))]), NONE, "baseline");
        assert_eq!(see(&[(2, Some(1)), (3, Some(2)), (ME.0, Some(3))]), [1, 3]);
        assert_eq!(see(&[(2, Some(1)), (3, Some(2)), (ME.0, Some(3))]), NONE);
        assert_eq!(see(&[(2, Some(1))]), NONE, "withdrawn");
        assert_eq!(see(&[(2, Some(1)), (3, Some(2))]), NONE, "late replica");
        assert_eq!(see(&[(2, Some(1)), (3, Some(9))]), [3], "approved again");
        assert_eq!(see(&[(2, None), (3, None)]), NONE, "no longer dated");
        assert_eq!(see(&[(2, Some(1)), (3, Some(9))]), NONE);
    }

    #[test]
    fn an_undated_approval_is_news_again_after_its_withdrawal() {
        let mut state = WatchState::default();
        let mut see = |approvals: &[(u64, Option<u32>)]| -> Vec<u64> {
            approvers(&see_authored(&mut state, vec![approved(10, approvals)]))
        };
        assert_eq!(see(&[]), NONE, "baseline");
        assert_eq!(see(&[(2, None)]), [2]);
        assert_eq!(see(&[(2, None)]), NONE);
        assert_eq!(see(&[(2, Some(1))]), NONE, "dated from now on");
        assert_eq!(see(&[(2, Some(1)), (3, None)]), [3]);
        assert_eq!(see(&[(2, Some(1))]), NONE, "withdrawn");
        assert_eq!(see(&[(2, Some(1)), (3, None)]), [3]);
    }

    #[test]
    fn a_merge_between_two_scans_is_news_once_and_a_closing_is_not() {
        let mut state = after_merge_baseline();
        let open = vec![authored(10, &[100], None), authored(11, &[], None)];
        assert_eq!(see_authored(&mut state, open), []);
        // 10 merged, 11 closed: neither is open any more, and GitLab lists only 10 as merged.
        let listed = || vec![merged(5, 0), merged(10, 30)];
        let last = |id| authored(id, &[100], None);
        let alerts = see_merged(&mut state, Vec::new(), listed(), last);
        assert_eq!(merges(&alerts), [10]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(see_merged(&mut state, Vec::new(), listed(), last), []);
        // A listing that still shows it open changes nothing.
        let open = vec![authored(10, &[100], None)];
        assert_eq!(see_merged(&mut state, open, listed(), last), []);
    }

    #[test]
    fn what_came_just_before_a_merge_travels_with_it() {
        let mut state = after_merge_baseline();
        let last = |id| AuthoredMr {
            notes: Known::Yes(vec![note(100, ALICE), note(101, ALICE)]),
            ..approved(id, &[(2, Some(20))])
        };
        let alerts = see_merged(&mut state, Vec::new(), vec![merged(10, 30)], last);
        assert_eq!(alerts.len(), 1);
        assert_eq!(merges(&alerts), [10]);
        assert_eq!(approvers(&alerts), [2]);
        assert_eq!(comment_ids(&alerts), [101]);
    }

    #[test]
    fn a_merge_request_opened_approved_and_merged_between_scans_is_told_whole() {
        let mut state = after_merge_baseline();
        let last = |id| approved(id, &[(2, Some(20))]);
        let open = vec![authored(10, &[100], None), authored(12, &[], None)];
        let alerts = see_merged(&mut state, open, vec![merged(11, 30)], last);
        assert_eq!((merges(&alerts), approvers(&alerts)), (vec![11], vec![2]));

        // An old one that was closed all along has no baseline of its own.
        let alerts = see_merged(&mut state, Vec::new(), vec![merged(4, 40)], last);
        assert_eq!((merges(&alerts), approvers(&alerts)), (vec![4], vec![]));
    }

    #[test]
    fn a_merge_listed_before_any_open_one_is_told_alone() {
        let mut state = WatchState::default();
        let mut see = |merged: Vec<MergedMr>| {
            let to_read = state.merged_to_read(&merged);
            let readings = to_read.iter().map(|mr| authored(mr.id.0, &[1], None));
            let observation = Observation {
                merged: Known::Yes(merged),
                last_readings: readings.collect(),
                ..Observation::default()
            };
            state.observe(observation, ME, NOW)
        };
        assert_eq!(see(vec![merged(5, 0)]), []);
        let alerts = see(vec![merged(10, 30)]);
        assert_eq!(merges(&alerts), [10]);
        assert_eq!(comment_ids(&alerts), NONE);
        assert_eq!(see(vec![merged(10, 30)]), []);
        assert_eq!(state.authored, Known::No, "the next listing is the first");
    }

    #[test]
    fn a_last_reading_that_failed_is_completed_by_a_later_scan() {
        let mut state = after_merge_baseline();
        let listed = || vec![merged(10, 30)];
        let alerts = see_merged(&mut state, Vec::new(), listed(), unread);
        assert_eq!(merges(&alerts), [10]);

        // The listing may no longer hold it.
        let last = |id| approved(id, &[(2, Some(20))]);
        let alerts = see_merged(&mut state, Vec::new(), Vec::new(), last);
        assert_eq!((merges(&alerts), approvers(&alerts)), (vec![], vec![2]));
        assert_eq!(state.merged_to_read(&listed()), []);
    }

    #[test]
    fn a_failed_listing_of_merges_is_caught_up() {
        let mut state = after_merge_baseline();
        let before = state.merges.clone();
        assert_eq!(see_authored(&mut state, Vec::new()), []);
        assert_eq!(state.merges, before);
        let last = |id| authored(id, &[100], None);
        let alerts = see_merged(&mut state, Vec::new(), vec![merged(10, 30)], last);
        assert_eq!(merges(&alerts), [10]);
    }

    #[test]
    fn a_failed_reading_changes_nothing_and_loses_nothing() {
        let mut state = WatchState::default();
        see_authored(&mut state, vec![authored(10, &[100], None)]);
        see_reviews(&mut state, vec![review(20, Known::No)]);
        let before = state.clone();

        assert_eq!(state.observe(Observation::default(), ME, NOW), []);
        assert_eq!(state, before, "both listings failed");
        assert_eq!(see_authored(&mut state, vec![unread(10), unread(11)]), []);

        let alerts = see_authored(
            &mut state,
            vec![
                authored(10, &[100, 101], Some(pipeline(7, "failed"))),
                authored(11, &[110], None),
            ],
        );
        assert_eq!(comment_ids(&alerts), [101, 110]);
        assert!(alerts[0].news.failed_pipeline.is_some());
        let alerts = see_reviews(
            &mut state,
            vec![review(20, Known::Yes(ReviewProgress::Submitted))],
        );
        assert_eq!(alerts, []);
    }

    #[test]
    fn a_baseline_that_failed_in_part_is_silent_when_it_completes() {
        let mut state = WatchState::default();
        see_authored(&mut state, vec![unread(10)]);
        let first = || authored(10, &[100], Some(pipeline(7, "failed")));
        assert_eq!(see_authored(&mut state, vec![first()]), []);
        let alerts = see_authored(&mut state, vec![authored(10, &[100, 101], None)]);
        assert_eq!(comment_ids(&alerts), [101]);
        assert_eq!(see_reviews(&mut state, vec![review(20, Known::No)]), []);
    }

    #[test]
    fn news_of_one_merge_request_makes_one_alert_naming_a_few_comments() {
        let mut state = WatchState::default();
        see_authored(&mut state, vec![authored(10, &[], None)]);
        let notes: Vec<u64> = (100..112).collect();
        let alerts = see_authored(
            &mut state,
            vec![authored(10, &notes, Some(pipeline(7, "failed")))],
        );
        assert_eq!(alerts.len(), 1);
        assert_eq!(alerts[0].news.comments.total, 12);
        assert_eq!(comment_ids(&alerts), [100, 101, 102, 103, 104]);
        assert!(alerts[0].news.failed_pipeline.is_some());
    }

    #[test]
    fn unsent_news_joins_the_waiting_alert_but_not_an_attempted_one() {
        let mut state = WatchState::default();
        see_authored(&mut state, vec![authored(10, &[], None)]);
        for notes in [&[100][..], &[100, 101]] {
            for alert in see_authored(&mut state, vec![authored(10, notes, None)]) {
                state.enqueue(alert);
            }
        }
        for approvals in [&[(2, None)][..], &[(2, None), (3, None)]] {
            for alert in see_authored(&mut state, vec![approved(10, approvals)]) {
                state.enqueue(alert);
            }
        }
        let alerts = see_merged(&mut state, Vec::new(), vec![merged(5, 0)], unread);
        assert_eq!(alerts, []);
        let merge = vec![merged(5, 0), merged(10, 30)];
        for alert in see_merged(&mut state, Vec::new(), merge, unread) {
            state.enqueue(alert);
        }
        assert_eq!(state.outbox.len(), 1);
        let news = &state.outbox[0].alert.news;
        assert_eq!(news.comments.total, 2);
        assert_eq!(news.approvals, [UserId(2), UserId(3)].into());
        assert!(news.merged);

        state.outbox[0].attempt = Some(Handoff {
            request_id: uuid::Uuid::nil(),
            bot: "bot-a".parse().unwrap(),
            subject: String::new(),
            body: String::new(),
        });
        for alert in see_authored(&mut state, vec![authored(10, &[100, 101, 102], None)]) {
            state.enqueue(alert);
        }
        assert_eq!(state.outbox.len(), 2);
        assert_eq!(state.outbox[0].alert.news.comments.total, 2);
        assert_eq!(state.outbox[1].alert.news.comments.total, 1);
    }

    #[test]
    fn merge_requests_gone_for_long_are_forgotten() {
        let mut state = WatchState::default();
        see_authored(&mut state, vec![authored(10, &[100], None)]);
        let empty = || Observation {
            authored: Known::Yes(Vec::new()),
            ..Observation::default()
        };
        let remembered = |state: &WatchState| match &state.authored {
            Known::Yes(known) => known.mrs.len(),
            Known::No => 0,
        };
        state.observe(empty(), ME, NOW + RETENTION_MS);
        assert_eq!(remembered(&state), 1);
        state.observe(empty(), ME, NOW + RETENTION_MS + 1);
        assert_eq!(remembered(&state), 0);
        let reopened = authored(10, &[100, 101], None);
        assert_eq!(see_authored(&mut state, vec![reopened]), [], "new baseline");
    }
}
