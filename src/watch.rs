//! The pure core: compares one observation of GitLab with what earlier scans knew.
//!
//! The first successful reading of anything is its baseline and is silent. A reading that
//! failed leaves what was known untouched, so the next scan compares against the same facts.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::domain::{
    MrId, MrRef, Note, NoteId, OpenMr, Pipeline, PipelineId, ReviewProgress, UserId,
};
use crate::orca::Handoff;

/// Comments named per merge request; the rest is counted.
const NAMED_COMMENTS: usize = 5;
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
}

#[derive(Debug)]
pub(crate) struct AuthoredMr {
    pub(crate) mr: MrRef,
    pub(crate) notes: Known<Vec<Note>>,
    /// The merge request may have no pipeline at all.
    pub(crate) pipeline: Known<Option<Pipeline>>,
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
    /// The oldest of them, at most [`NAMED_COMMENTS`].
    pub(crate) notes: Vec<NoteId>,
}

impl News {
    fn is_empty(&self) -> bool {
        self.review_request.is_none() && self.comments.total == 0 && self.failed_pipeline.is_none()
    }

    /// Adds later news about the same merge request.
    fn absorb(&mut self, later: Self) {
        self.review_request = later.review_request.or(self.review_request.take());
        self.comments.total += later.comments.total;
        let room = NAMED_COMMENTS.saturating_sub(self.comments.notes.len());
        self.comments
            .notes
            .extend(later.comments.notes.into_iter().take(room));
        self.failed_pipeline = later.failed_pipeline.or(self.failed_pipeline.take());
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
        if let Known::Yes(authored) = observation.authored {
            for (mr, found) in self.observe_authored(authored, me, now_ms) {
                add(mr, found);
            }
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
        me: UserId,
        now_ms: u64,
    ) -> Vec<(MrRef, News)> {
        let (mut known, is_baseline) = match std::mem::take(&mut self.authored) {
            Known::Yes(known) => (known, false),
            Known::No => (AuthoredState::default(), true),
        };
        let newest_before = known.highest_id;
        let mut found = Vec::new();
        for AuthoredMr {
            mr,
            notes,
            pipeline,
        } in listed
        {
            let is_new = !is_baseline && Some(mr.id) > newest_before;
            let entry = known.mrs.entry(mr.id).or_insert_with(|| AuthoredMrState {
                notes: if is_new {
                    Known::Yes(BTreeSet::new())
                } else {
                    Known::No
                },
                pipeline: if is_new { Known::Yes(None) } else { Known::No },
                last_seen_ms: now_ms,
            });
            entry.last_seen_ms = now_ms;
            let mut news = News::default();
            if let Known::Yes(notes) = notes {
                news.comments = entry.observe_notes(&notes, me);
            }
            if let Known::Yes(pipeline) = pipeline {
                news.failed_pipeline = entry.observe_pipeline(pipeline);
            }
            known.highest_id = known.highest_id.max(Some(mr.id));
            found.push((mr, news));
        }
        known
            .mrs
            .retain(|_, entry| is_retained(entry.last_seen_ms, now_ms));
        self.authored = Known::Yes(known);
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

impl AuthoredMrState {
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
            notes: fresh.into_iter().take(NAMED_COMMENTS).collect(),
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
}

fn is_retained(last_seen_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(last_seen_ms) <= RETENTION_MS
}

#[cfg(test)]
mod tests {
    use crate::domain::{MrIid, ProjectId};

    use super::*;

    const NOW: u64 = 1_000_000_000_000;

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
        }
    }

    fn unread(id: u64) -> AuthoredMr {
        AuthoredMr {
            mr: mr(id),
            notes: Known::No,
            pipeline: Known::No,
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
            reviews: Known::No,
        };
        state.observe(observation, ME, NOW)
    }

    fn see_reviews(state: &mut WatchState, listed: Vec<ReviewRequest>) -> Vec<Alert> {
        let observation = Observation {
            authored: Known::No,
            reviews: Known::Yes(listed),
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
            authored: Known::Yes(vec![authored(10, &[100, 101], Some(pipeline(7, "failed")))]),
            reviews: Known::Yes(vec![review(20, Known::Yes(ReviewProgress::Awaiting))]),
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
        assert_eq!(state.outbox.len(), 1);
        assert_eq!(state.outbox[0].alert.news.comments.total, 2);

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
            reviews: Known::No,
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
