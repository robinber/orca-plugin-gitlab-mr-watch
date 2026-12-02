//! The pure core: compares one observation of GitLab with what earlier scans knew.
//!
//! The first successful reading of anything is its baseline and is silent. A reading that
//! failed leaves what was known untouched, so the next scan compares against the same facts.
//!
//! A merge request is watched once, whatever brings it: being the user's own, asking their review
//! in a project they named, a project followed for everyone, or a pin. When no target brings it any more, it is forgotten, so naming that
//! target again starts with a silent baseline instead of the history of the time in between.
//!
//! While archived projects are excluded, what their merge requests bring is hidden instead:
//! kept but neither read, shown nor told. Seen again, once the project is active or archived
//! ones are included, such a merge request starts with a silent baseline too.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::archiving::Archiving;
use crate::domain::{
    Approval, MergedMr, MrDetail, MrId, MrRef, MrState, Note, NoteId, OpenMr, Pin, PinnedMr,
    Pipeline, PipelineId, ProjectId, ProjectPath, ReviewProgress, Reviewer, UserId,
};
use crate::merges::MergeLog;
use crate::orca::Handoff;
use crate::scope::{Archived, Coverage, Reach};
use crate::timestamp::Timestamp;

/// Comments, and approvals, named per merge request; the rest is counted.
pub(crate) const NAMED_IDS: usize = 5;
/// How long a merge request that is no longer listed is remembered, for when it reopens.
const RETENTION_MS: u64 = 180 * 24 * 60 * 60 * 1000;
/// How long a merge request gone from a followed project's listing is read again to learn why.
const DEPARTURE_MS: u64 = 24 * 60 * 60 * 1000;
/// Merge requests the report lists as needing attention, at most; it tells how many there are.
pub(crate) const ATTENTION_LIMIT: usize = 100;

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

    pub(crate) fn as_ref(&self) -> Known<&T> {
        match self {
            Self::Yes(value) => Known::Yes(value),
            Self::No => Known::No,
        }
    }

    fn ok(self) -> Option<T> {
        match self {
            Self::Yes(value) => Some(value),
            Self::No => None,
        }
    }
}

/// Everything remembered between scans.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WatchState {
    /// Newest of the user's open merge requests a listing held, once one succeeded. Ids follow
    /// creation order, so an unknown one above it is new, and an unknown one below it was closed
    /// at the baseline and reopened since.
    pub(crate) authored: Known<Option<MrId>>,
    /// Every merge request watched for its activity, whatever brings it.
    pub(crate) watched: BTreeMap<MrId, WatchedMr>,
    pub(crate) reviews: Known<BTreeMap<MrId, ReviewState>>,
    pub(crate) merges: Known<MergeLog>,
    pub(crate) targets: Targets,
    /// Alerts no bot has received yet, oldest first.
    pub(crate) outbox: Vec<PendingAlert>,
}

/// What the scans before knew of the targets named.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Targets {
    /// Ids GitLab gave the project paths named, kept while they are named.
    pub(crate) paths: BTreeMap<ProjectPath, ProjectId>,
    /// Newest merge request listed in each project followed for everyone, once a listing of it
    /// succeeded: until then, all it lists is history.
    projects: BTreeMap<ProjectId, Option<MrId>>,
    /// The merge request each pin names, once read.
    pins: BTreeMap<Pin, MrId>,
    /// Where review requests counted at the last listing of them, so those of a newly named
    /// target are history.
    reviewed: Reached,
    /// Whether the last listing of the user's merge requests left out those of archived
    /// projects, and likewise for their merges: the first listing to keep them again is compared
    /// with one without them. Absent before archived projects could be left out.
    #[serde(default)]
    authored_without_archived: bool,
    #[serde(default)]
    merged_without_archived: bool,
    /// Projects found archived while those are excluded, until a scan shows them again: the
    /// merges of theirs that a listing then shows were hidden.
    #[serde(default)]
    hidden: BTreeSet<ProjectId>,
}

/// Which listings include archived projects again after the last of their kind left them out.
/// Those are listed a second time without them, so what only the first holds is history.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Reveal {
    pub(crate) authored: bool,
    pub(crate) reviews: bool,
    pub(crate) merged: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Reached {
    reach: Reach,
    pins: BTreeSet<MrId>,
    /// Whether archived projects were left out: the first listing to include them again is
    /// compared with one without them. Absent before they could be.
    #[serde(default)]
    without_archived: bool,
}

impl Reached {
    fn holds(&self, mr: &MrRef) -> bool {
        self.reach.covers(mr.project_id) || self.pins.contains(&mr.id)
    }
}

/// What brings a merge request into the watch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    /// The user opened it.
    Mine,
    /// It asks the user's review, in a project they named.
    Review,
    /// Its project is followed for everyone.
    Project(ProjectId),
    /// It is pinned.
    Pin,
}

/// What brings a merge request of the user's that the watch did not know yet.
fn only_mine() -> BTreeSet<Source> {
    [Source::Mine].into()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WatchedMr {
    /// Its ids and page as last listed or read; absent from what version 0.5.0 converted from
    /// older states.
    mr: Option<MrRef>,
    sources: BTreeSet<Source>,
    notes: Known<BTreeSet<NoteId>>,
    pipeline: Known<Option<Pipeline>>,
    /// When each person approved, for approvals withdrawn since too.
    approvals: Known<BTreeMap<UserId, Option<Timestamp>>>,
    /// Whether GitLab last confirmed a conflict.
    conflict: Known<bool>,
    /// Who asks for changes.
    changes_requested: Known<BTreeSet<UserId>>,
    state: Known<MrState>,
    /// Whether unresolved discussions block its merge. Absent from the first states of format 4.
    #[serde(default)]
    blocking_discussions: Known<bool>,
    /// Whether the last listings able to tell held it: one that failed tells nothing. Absent
    /// from the first states of format 4, hence not shown until a listing holds it again.
    #[serde(default)]
    present: bool,
    /// Hidden since a scan found its project archived while those are excluded. Absent before
    /// they could be.
    #[serde(default)]
    archived: bool,
    /// Last scan a listing or a pin held it.
    last_seen_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReviewState {
    /// Whether the last listing held it.
    requested: bool,
    progress: Known<ReviewProgress>,
    /// As in [`WatchedMr`].
    mr: Option<MrRef>,
    /// Hidden, as in [`WatchedMr`].
    #[serde(default)]
    archived: bool,
    last_seen_ms: u64,
}

/// One reading of GitLab. What could not be read is not known.
#[derive(Debug, Default)]
pub(crate) struct Observation {
    /// The user's open merge requests, wherever they are.
    pub(crate) authored: Known<Vec<OpenMr>>,
    /// Open merge requests that ask the user's review, wherever they are.
    pub(crate) reviews: Known<Vec<OpenMr>>,
    /// Listed as [`WatchState::merges`] asks: the last ones while it is not known, all those that
    /// may be new after that. Wherever they are, so the log of merges stays whole.
    pub(crate) merged: Known<Vec<MergedMr>>,
    /// The open merge requests of each project followed for everyone.
    pub(crate) projects: BTreeMap<ProjectId, Known<Vec<OpenMr>>>,
    pub(crate) pins: BTreeMap<Pin, Known<PinnedMr>>,
    /// Which projects are archived, as far as the listings and the questions of
    /// [`WatchState::archiving_to_ask`] tell.
    pub(crate) archiving: Archiving,
    /// What [`WatchState::plan`] named, read.
    pub(crate) readings: Vec<Reading>,
}

/// A merge request to read, and how much of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Planned {
    pub(crate) mr: MrRef,
    /// When a listing or the reading of a pin already told.
    pub(crate) author: Option<UserId>,
    /// Read already, for a pin.
    pub(crate) detail: Option<MrDetail>,
    /// Comments, approvals, pipeline, mergeability and reviewers; else only the reviewers, for a
    /// review request.
    pub(crate) activity: bool,
}

#[derive(Debug)]
pub(crate) struct Reading {
    pub(crate) mr: MrRef,
    pub(crate) author: Option<UserId>,
    pub(crate) activity: bool,
    pub(crate) detail: Known<MrDetail>,
    pub(crate) notes: Known<Vec<Note>>,
    pub(crate) approvals: Known<Vec<Approval>>,
    pub(crate) reviewers: Known<Vec<Reviewer>>,
}

impl Reading {
    fn is_whole(&self) -> bool {
        self.detail.is_known()
            && self.notes.is_known()
            && self.approvals.is_known()
            && self.reviewers.is_known()
    }

    /// The author, from the reading itself or else from what named it.
    fn author(&self) -> Option<UserId> {
        match &self.detail {
            Known::Yes(MrDetail {
                author: Some(author),
                ..
            }) => Some(*author),
            _ => self.author,
        }
    }
}

/// All that is new on one merge request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Alert {
    pub(crate) mr: MrRef,
    pub(crate) news: News,
    /// Neither opened by the user nor asking their review: they follow it.
    pub(crate) followed: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct News {
    pub(crate) review_request: Option<ReviewRequestKind>,
    pub(crate) comments: NewComments,
    pub(crate) failed_pipeline: Option<PipelineId>,
    /// Who approved.
    pub(crate) approvals: BTreeSet<UserId>,
    pub(crate) merged: bool,
    /// Who newly asks for changes.
    pub(crate) changes_requested: BTreeSet<UserId>,
    pub(crate) conflict: bool,
    /// Absent from the first states of format 4.
    #[serde(default)]
    pub(crate) blocking_discussions: bool,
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
        self.changes_requested.extend(later.changes_requested);
        self.conflict |= later.conflict;
        self.blocking_discussions |= later.blocking_discussions;
    }
}

/// An alert waiting for its bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PendingAlert {
    pub(crate) alert: Alert,
    /// The message of the latest attempt, whose outcome may be unknown.
    pub(crate) attempt: Option<Handoff>,
}

/// A merge request that needs the user now, as the state after a scan tells.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Attention {
    pub(crate) mr: MrRef,
    pub(crate) problems: Vec<Problem>,
    /// The user opened it or is asked to review it.
    pub(crate) own: bool,
    /// The scan could not read it again: its problems are the last ones known.
    pub(crate) stale: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Problem {
    ReviewAwaited,
    ChangesRequested(usize),
    FailedPipeline(PipelineId),
    Conflict,
    BlockingDiscussions,
}

/// What one scan could not read: what it does not show there is not known to be gone.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Gaps {
    authored: bool,
    reviews: bool,
    projects: BTreeSet<ProjectId>,
    /// The merge requests of the pins whose reading failed, as earlier readings named them.
    pins: BTreeSet<MrId>,
    /// Merge requests whose reading failed in part.
    readings: BTreeSet<MrId>,
    /// Projects whose archiving could not be asked.
    unsure: BTreeSet<ProjectId>,
}

impl Gaps {
    /// Whether the listing that brings `id` through `source` failed.
    fn hides(&self, source: Source, id: MrId) -> bool {
        match source {
            Source::Mine => self.authored,
            Source::Review => self.reviews,
            Source::Project(project) => self.projects.contains(&project),
            Source::Pin => self.pins.contains(&id),
        }
    }

    /// Whether the scan could not tell where `entry` stands: a listing that brings it failed, or
    /// whether its project is archived could not be asked.
    fn hides_entry(&self, id: MrId, entry: &WatchedMr) -> bool {
        entry.sources.iter().any(|source| self.hides(*source, id))
            || entry
                .mr
                .as_ref()
                .is_some_and(|mr| self.unsure.contains(&mr.project_id))
    }
}

/// How many open merge requests one scan found within its coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Counts {
    pub(crate) authored: usize,
    pub(crate) reviews: usize,
    /// Those of others that a followed project or a pin brings.
    pub(crate) followed: usize,
}

/// News gathered during one scan, one alert per merge request.
#[derive(Default)]
struct Gathered(BTreeMap<MrId, Alert>);

impl Gathered {
    /// `own` tells whether the user opened the merge request or is asked to review it.
    fn add(&mut self, mr: MrRef, found: News, own: bool) {
        if found.is_empty() {
            return;
        }
        let alert = self.0.entry(mr.id).or_insert_with(|| Alert {
            mr,
            news: News::default(),
            followed: true,
        });
        alert.news.absorb(found);
        alert.followed &= !own;
    }
}

/// The merge requests a scan lists, and what brings each.
struct Brought {
    mr: MrRef,
    sources: BTreeSet<Source>,
    /// Opened since a listing that would have held it.
    is_new: bool,
    /// Held by a listing of open merge requests.
    is_open: bool,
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
                pending.alert.followed &= alert.followed;
            }
            None => self.outbox.push(PendingAlert {
                alert,
                attempt: None,
            }),
        }
    }

    /// The merge requests of the alerts waiting whose project `archiving` could not tell about.
    pub(crate) fn unsure_alerts(&self, archiving: &Archiving) -> BTreeSet<MrId> {
        self.outbox
            .iter()
            .map(|pending| &pending.alert.mr)
            .filter(|mr| archiving.is_unsure(mr.project_id))
            .map(|mr| mr.id)
            .collect()
    }

    /// What the scan under `coverage` lists a second time, without archived projects.
    pub(crate) fn reveal(&self, coverage: &Coverage) -> Reveal {
        let is_included = coverage.archived == Archived::Included;
        Reveal {
            authored: is_included && self.targets.authored_without_archived,
            reviews: is_included && self.targets.reviewed.without_archived,
            merged: is_included && self.targets.merged_without_archived && self.merges.is_known(),
        }
    }

    /// A merge that archiving hid: history, without a last reading.
    fn hid(&self, archiving: &Archiving, mr: &MrRef) -> bool {
        archiving.is_revealed(mr.id) || self.targets.hidden.contains(&mr.project_id)
    }

    /// The merge requests to read a last time, given the merged ones just listed.
    pub(crate) fn merged_to_read(&self, merged: &[MergedMr]) -> Vec<MrRef> {
        match &self.merges {
            Known::Yes(log) => log.to_read(merged),
            Known::No => Vec::new(),
        }
    }

    /// The pins `coverage` names and the merge requests they name, as read now or before.
    fn pinned(&self, coverage: &Coverage, observation: &Observation) -> BTreeSet<MrId> {
        coverage
            .pins
            .iter()
            .filter_map(|pin| match observation.pins.get(pin) {
                Some(Known::Yes(pinned)) => Some(pinned.mr.id),
                _ => self.targets.pins.get(pin).copied(),
            })
            .collect()
    }

    /// What `observation` could not read, before [`WatchState::observe`] records it.
    pub(crate) fn gaps(&self, observation: &Observation) -> Gaps {
        let failed = |listing: &Known<Vec<OpenMr>>| !listing.is_known();
        Gaps {
            authored: failed(&observation.authored),
            reviews: failed(&observation.reviews),
            projects: observation
                .projects
                .iter()
                .filter(|(_, listed)| failed(listed))
                .map(|(project, _)| *project)
                .collect(),
            pins: observation
                .pins
                .iter()
                .filter_map(|(pin, read)| match read {
                    Known::No => self.targets.pins.get(pin).copied(),
                    Known::Yes(pinned) => observation
                        .archiving
                        .is_unsure(pinned.mr.project_id)
                        .then_some(pinned.mr.id),
                })
                .collect(),
            readings: observation
                .readings
                .iter()
                .filter(|reading| {
                    !reading.reviewers.is_known() || (reading.activity && !reading.is_whole())
                })
                .map(|reading| reading.mr.id)
                .collect(),
            unsure: self
                .watched
                .values()
                .filter_map(|entry| entry.mr.as_ref().map(|mr| mr.project_id))
                .filter(|project| observation.archiving.is_unsure(*project))
                .collect(),
        }
    }

    /// The projects whose archiving a scan must ask, once each, before it reads further: those
    /// of the projects followed for everyone and of the pins, of the merge requests gone from a
    /// listing of the user's since the last scan, and of the last readings and alerts waiting.
    /// None while archived projects are included, nor any a listing across projects just held.
    pub(crate) fn archiving_to_ask(
        &self,
        coverage: &Coverage,
        observation: &Observation,
    ) -> BTreeSet<ProjectId> {
        if coverage.archived == Archived::Included {
            return BTreeSet::new();
        }
        let listed = |listing: &Known<Vec<OpenMr>>| match listing {
            Known::Yes(listed) => Some(listed.iter().map(|open| open.mr.clone()).collect()),
            Known::No => None,
        };
        let authored: Option<Vec<MrRef>> = listed(&observation.authored);
        let reviews: Option<Vec<MrRef>> = listed(&observation.reviews);
        let holds = |listing: &[MrRef], id: &MrId| listing.iter().any(|mr| mr.id == *id);
        let mut asked: BTreeSet<ProjectId> = coverage.everyone.keys().copied().collect();
        asked.extend(observation.pins.values().filter_map(|read| match read {
            Known::Yes(pinned) => Some(pinned.mr.project_id),
            Known::No => None,
        }));
        if let Some(authored) = &authored {
            let gone = self.watched.iter().filter(|(id, entry)| {
                entry.present && entry.sources.contains(&Source::Mine) && !holds(authored, id)
            });
            asked.extend(
                gone.filter_map(|(_, entry)| entry.mr.as_ref().map(|mr| mr.project_id))
                    .filter(|project| coverage.personal.covers(*project)),
            );
        }
        if let (Some(reviews), Known::Yes(known)) = (&reviews, &self.reviews) {
            let gone = known
                .iter()
                .filter(|(id, entry)| entry.requested && !entry.archived && !holds(reviews, id));
            asked.extend(gone.filter_map(|(_, entry)| entry.mr.as_ref().map(|mr| mr.project_id)));
        }
        asked.extend(self.merged_to_read(&[]).iter().map(|mr| mr.project_id));
        asked.extend(
            self.outbox
                .iter()
                .map(|pending| pending.alert.mr.project_id),
        );
        for mr in authored.iter().chain(&reviews).flatten() {
            asked.remove(&mr.project_id);
        }
        asked
    }

    /// Whether `observation` reads anything for the first time, hence silently: the user's own
    /// merge requests or review requests, a project followed for everyone, or a pin.
    pub(crate) fn is_first_reading(&self, observation: &Observation) -> bool {
        let new_project = observation.projects.iter().any(|(project, listed)| {
            listed.is_known() && !self.targets.projects.contains_key(project)
        });
        let new_pin = observation.pins.iter().any(|(pin, read)| match read {
            Known::Yes(pinned) => {
                !self.targets.pins.contains_key(pin)
                    && !observation.archiving.holds_back(pinned.mr.project_id)
            }
            Known::No => false,
        });
        !(self.authored.is_known() && self.reviews.is_known()) || new_project || new_pin
    }

    pub(crate) fn counts(
        &self,
        coverage: &Coverage,
        observation: &Observation,
        me: UserId,
    ) -> Counts {
        let listed = |listing: &Known<Vec<OpenMr>>| match listing {
            Known::Yes(listed) => listed.clone(),
            Known::No => Vec::new(),
        };
        let pinned = self.pinned(coverage, observation);
        let authored = listed(&observation.authored)
            .iter()
            .filter(|open| coverage.personal.covers(open.mr.project_id))
            .count();
        let reviews = listed(&observation.reviews)
            .iter()
            .filter(|open| {
                open.author != me
                    && (coverage.personal.covers(open.mr.project_id)
                        || pinned.contains(&open.mr.id))
            })
            .count();
        let in_projects = observation
            .projects
            .values()
            .flat_map(listed)
            .filter(|open| open.author != me)
            .map(|open| open.mr.id);
        let in_pins = observation.pins.values().filter_map(|read| match read {
            Known::Yes(pinned)
                if pinned.detail.state == Some(MrState::Opened)
                    && pinned.detail.author != Some(me)
                    && !observation.archiving.holds_back(pinned.mr.project_id) =>
            {
                Some(pinned.mr.id)
            }
            _ => None,
        });
        let followed: BTreeSet<MrId> = in_projects.chain(in_pins).collect();
        Counts {
            authored,
            reviews,
            followed: followed.len(),
        }
    }

    /// What to read of each merge request the listings of `observation` brought, the filters of
    /// `coverage` applied first: nothing is read of a merge request outside them.
    pub(crate) fn plan(
        &self,
        coverage: &Coverage,
        observation: &Observation,
        me: UserId,
    ) -> Vec<Planned> {
        let mut plan: BTreeMap<MrId, Planned> = BTreeMap::new();
        let mut add = |mr: &MrRef, author: Option<UserId>, detail: Option<&MrDetail>, activity| {
            let planned = plan.entry(mr.id).or_insert_with(|| Planned {
                mr: mr.clone(),
                author,
                detail: None,
                activity: false,
            });
            planned.activity |= activity;
            planned.author = planned.author.or(author);
            if let Some(detail) = detail {
                planned.detail = Some(detail.clone());
            }
        };
        if let Known::Yes(listed) = &observation.authored {
            for open in listed {
                if coverage.personal.covers(open.mr.project_id) {
                    add(&open.mr, Some(open.author), None, true);
                }
            }
        }
        let merged = match &observation.merged {
            Known::Yes(listed) => self.merged_to_read(listed),
            Known::No => self.merged_to_read(&[]),
        };
        let archiving = &observation.archiving;
        for mr in merged {
            if coverage.personal.covers(mr.project_id)
                && !archiving.holds_back(mr.project_id)
                && !self.hid(archiving, &mr)
            {
                add(&mr, Some(me), None, true);
            }
        }
        for listed in observation.projects.values() {
            if let Known::Yes(listed) = listed {
                for open in listed {
                    add(&open.mr, Some(open.author), None, true);
                }
            }
        }
        // Gone from the listing of a followed project: read once more to learn why.
        for (id, entry) in &self.watched {
            let Some(mr) = &entry.mr else {
                continue;
            };
            if entry.sources.iter().any(|source| {
                matches!(source, Source::Project(project)
                    if is_listed_without(observation.projects.get(project), *id))
            }) {
                add(mr, None, None, true);
            }
        }
        for pinned in observation.pins.values() {
            if let Known::Yes(pinned) = pinned {
                let known = self.watched.get(&pinned.mr.id);
                let is_settled = match pinned.detail.state {
                    Some(MrState::Closed) => true,
                    Some(MrState::Merged) => {
                        known.is_none_or(|entry| entry.state == Known::Yes(MrState::Merged))
                    }
                    _ => false,
                };
                if !is_settled && !archiving.holds_back(pinned.mr.project_id) {
                    add(&pinned.mr, pinned.detail.author, Some(&pinned.detail), true);
                }
            }
        }
        if let Known::Yes(listed) = &observation.reviews {
            let pinned = self.pinned(coverage, observation);
            for open in listed {
                let is_reached =
                    coverage.personal.covers(open.mr.project_id) || pinned.contains(&open.mr.id);
                // A review the user asked of themselves is on a merge request already watched.
                if is_reached && open.author != me {
                    let is_followed = coverage.personal.names(open.mr.project_id);
                    add(&open.mr, Some(open.author), None, is_followed);
                }
            }
        }
        plan.into_values().collect()
    }

    /// Records `observation` and returns what is new in it, one alert per merge request.
    pub(crate) fn observe(
        &mut self,
        observation: Observation,
        coverage: &Coverage,
        me: UserId,
        now_ms: u64,
    ) -> Vec<Alert> {
        let pinned = self.pinned(coverage, &observation);
        let gaps = self.gaps(&observation);
        let mut news = Gathered::default();
        // A merge request unknown until it merged is compared like those opened meanwhile.
        let authored_before = self.authored.clone();
        let merged_before: BTreeSet<MrId> = self
            .watched
            .iter()
            .filter(|(_, entry)| entry.state == Known::Yes(MrState::Merged))
            .map(|(id, _)| *id)
            .collect();

        self.follow(&observation, coverage, &pinned, &gaps, me, now_ms);
        let Observation {
            reviews,
            merged,
            projects,
            archiving,
            readings,
            ..
        } = observation;

        let shown_merged: Option<BTreeSet<ProjectId>> = merged
            .as_ref()
            .ok()
            .map(|listed| listed.iter().map(|merged| merged.mr.project_id).collect());
        let merged_now = self.record_merges(merged, now_ms);
        let mut concluded = BTreeMap::new();
        let mut reviewers = BTreeMap::new();
        for reading in readings {
            reviewers.insert(reading.mr.id, reading.reviewers.clone());
            if !reading.activity {
                continue;
            }
            if let Some(state) = reading.detail.as_ref().ok().and_then(|detail| detail.state) {
                concluded.insert(reading.mr.id, state);
            }
            let is_new = is_above(&authored_before, reading.mr.id);
            let (mr, found, own) = self.observe_reading(reading, is_new, me, now_ms);
            news.add(mr, found, own);
        }
        for mr in merged_now {
            if self.hid(&archiving, &mr) {
                if let Known::Yes(log) = &mut self.merges {
                    log.finish(mr.id);
                }
                continue;
            }
            if coverage.personal.covers(mr.project_id) && !merged_before.contains(&mr.id) {
                let is_new = is_above(&authored_before, mr.id);
                let entry = self.watched.entry(mr.id).or_insert_with(|| {
                    let mut entry = if is_new {
                        WatchedMr::empty(now_ms)
                    } else {
                        WatchedMr::unread(now_ms)
                    };
                    entry.sources = only_mine();
                    entry.mr = Some(mr.clone());
                    entry
                });
                entry.state = Known::Yes(MrState::Merged);
                let found = News {
                    merged: true,
                    ..News::default()
                };
                news.add(mr, found, true);
            }
        }
        if let Known::Yes(log) = &mut self.merges {
            log.give_up_late_readings(now_ms);
            log.abandon(|project| archiving.hides(project));
        }
        self.targets.hidden.extend(archiving.archived());
        if let Some(shown) = shown_merged {
            // Shown again, its hidden merges were just listed, or will never be.
            self.targets
                .hidden
                .retain(|project| !archiving.shows(*project) && !shown.contains(project));
            self.targets.merged_without_archived = archiving.is_excluded();
        }
        self.see_departures(&projects, &concluded, now_ms);
        if let Known::Yes(listed) = reviews {
            let reached = Reached {
                reach: coverage.personal.clone(),
                pins: pinned,
                without_archived: archiving.is_excluded(),
            };
            for (mr, found) in
                self.observe_reviews(listed, &reviewers, &reached, &archiving, me, now_ms)
            {
                news.add(mr, found, true);
            }
        }
        // What nothing brings any more is forgotten, so naming its target again starts silently.
        self.watched.retain(|_, entry| {
            !entry.sources.is_empty() && is_retained(entry.last_seen_ms, now_ms)
        });
        // Not told after all: once shown again, its merge request starts silently.
        self.outbox
            .retain(|pending| !archiving.hides(pending.alert.mr.project_id));
        news.0.into_values().collect()
    }

    /// Records the targets of `coverage` and watches what the listings and pins bring, forgetting
    /// what nothing brings any more.
    fn follow(
        &mut self,
        observation: &Observation,
        coverage: &Coverage,
        pinned: &BTreeSet<MrId>,
        gaps: &Gaps,
        me: UserId,
        now_ms: u64,
    ) {
        let pins = &observation.pins;
        let archiving = &observation.archiving;
        self.targets
            .projects
            .retain(|project, _| coverage.everyone.contains_key(project));
        self.targets
            .pins
            .retain(|pin, _| coverage.pins.contains(pin));
        for (pin, read) in pins {
            if let Known::Yes(pinned) = read {
                self.targets.pins.insert(pin.clone(), pinned.mr.id);
            }
        }
        // A closed pin is not read further; its reading tells its state all the same.
        let closed_pins: Vec<MrId> = pins
            .values()
            .filter_map(|read| match read {
                Known::Yes(pinned)
                    if pinned.detail.state == Some(MrState::Closed)
                        && !archiving.holds_back(pinned.mr.project_id) =>
                {
                    Some(pinned.mr.id)
                }
                _ => None,
            })
            .collect();
        let brought = self.bring(observation, coverage, me);
        for entry in self.watched.values_mut() {
            if entry
                .mr
                .as_ref()
                .is_some_and(|mr| archiving.hides(mr.project_id))
            {
                entry.archived = true;
            }
        }
        self.forget_unbrought(coverage, pinned, gaps, &brought, archiving);
        for (id, entry) in &mut self.watched {
            // Gone from every listing able to tell, it no longer needs the user.
            if !brought.contains_key(id) && !gaps.hides_entry(*id, entry) {
                entry.present = false;
            }
        }
        for (id, found) in brought {
            let entry = self.watched.entry(id).or_insert_with(|| {
                if found.is_new {
                    WatchedMr::empty(now_ms)
                } else {
                    WatchedMr::unread(now_ms)
                }
            });
            entry.sources.extend(found.sources);
            entry.mr = Some(found.mr);
            entry.present = true;
            entry.last_seen_ms = now_ms;
            // So a merge after a first reading that failed is still news.
            if found.is_open {
                entry.observe_state(MrState::Opened);
            }
        }
        for id in closed_pins {
            if let Some(entry) = self.watched.get_mut(&id) {
                entry.observe_state(MrState::Closed);
            }
        }
    }

    /// The merge requests the listings hold within `coverage`, and what brings each. Records the
    /// newest of each listing.
    fn bring(
        &mut self,
        observation: &Observation,
        coverage: &Coverage,
        me: UserId,
    ) -> BTreeMap<MrId, Brought> {
        let authored_before = &self.authored.clone();
        let archiving = &observation.archiving;
        let mut brought: BTreeMap<MrId, Brought> = BTreeMap::new();
        let mut bring = |mr: &MrRef, source: Source, is_new: bool| {
            let found = brought.entry(mr.id).or_insert_with(|| Brought {
                mr: mr.clone(),
                sources: BTreeSet::new(),
                is_new: false,
                is_open: false,
            });
            found.sources.insert(source);
            found.is_new |= is_new;
            // A pin's reading tells its state itself; a listing of open ones tells it is open.
            found.is_open |= source != Source::Pin;
        };
        if let Known::Yes(listed) = &observation.authored {
            // Those outside the coverage count too: when it widens, they are not new.
            let newest = listed.iter().map(|open| open.mr.id).max();
            let before = match authored_before {
                Known::Yes(newest) => *newest,
                Known::No => None,
            };
            self.authored = Known::Yes(before.max(newest));
            self.targets.authored_without_archived = archiving.is_excluded();
            for open in listed {
                if coverage.personal.covers(open.mr.project_id) {
                    bring(
                        &open.mr,
                        Source::Mine,
                        is_above(authored_before, open.mr.id) && !archiving.is_revealed(open.mr.id),
                    );
                }
            }
        }
        // What came before the review request is history, like any target newly named.
        if let Known::Yes(listed) = &observation.reviews {
            for open in listed {
                if open.author != me && coverage.personal.names(open.mr.project_id) {
                    bring(&open.mr, Source::Review, false);
                }
            }
        }
        for (project, listed) in &observation.projects {
            let Known::Yes(listed) = listed else {
                continue;
            };
            if !coverage.everyone.contains_key(project) {
                continue;
            }
            let before = self.targets.projects.get(project).copied();
            for open in listed {
                let is_new = matches!(before, Some(newest) if Some(open.mr.id) > newest);
                bring(&open.mr, Source::Project(*project), is_new);
            }
            let newest = listed.iter().map(|open| open.mr.id).max();
            self.targets
                .projects
                .insert(*project, before.flatten().max(newest));
        }
        for read in observation.pins.values() {
            if let Known::Yes(pinned) = read
                && !archiving.holds_back(pinned.mr.project_id)
            {
                bring(&pinned.mr, Source::Pin, false);
            }
        }
        brought
    }

    /// Drops the sources that `coverage` no longer names, and the review requests withdrawn.
    fn forget_unbrought(
        &mut self,
        coverage: &Coverage,
        pinned: &BTreeSet<MrId>,
        gaps: &Gaps,
        brought: &BTreeMap<MrId, Brought>,
        archiving: &Archiving,
    ) {
        for (id, entry) in &mut self.watched {
            if let Some(found) = brought.get(id) {
                entry.mr = Some(found.mr.clone());
            }
            let project = entry.mr.as_ref().map(|mr| mr.project_id);
            // A listing without archived projects cannot tell a withdrawal from a hidden one.
            let is_hidden = project.is_some_and(|project| archiving.holds_back(project))
                || (entry.archived && !project.is_some_and(|project| archiving.shows(project)));
            entry.sources.retain(|source| match source {
                // Without a project, as version 0.5.0 converted it, a merge request stays while
                // the user is followed everywhere, and comes back with one when it is listed.
                Source::Mine => project.map_or(coverage.personal == Reach::Everywhere, |project| {
                    coverage.personal.covers(project)
                }),
                Source::Review => {
                    let is_asked = gaps.reviews
                        || is_hidden
                        || brought
                            .get(id)
                            .is_some_and(|found| found.sources.contains(&Source::Review));
                    is_asked && project.is_some_and(|project| coverage.personal.names(project))
                }
                Source::Project(project) => coverage.everyone.contains_key(project),
                Source::Pin => pinned.contains(id),
            });
        }
    }

    /// Records the merges just listed, all of them, and returns the new ones.
    fn record_merges(&mut self, merged: Known<Vec<MergedMr>>, now_ms: u64) -> Vec<MrRef> {
        let Known::Yes(merged) = merged else {
            return Vec::new();
        };
        match &mut self.merges {
            Known::Yes(log) => log.record(merged, now_ms),
            Known::No => {
                self.merges = Known::Yes(MergeLog::starting_after(&merged));
                Vec::new()
            }
        }
    }

    /// Compares one reading with what was known. `is_new` tells whether a merge request the
    /// watch does not know yet is the user's and newer than the last listing of theirs.
    fn observe_reading(
        &mut self,
        reading: Reading,
        is_new: bool,
        me: UserId,
        now_ms: u64,
    ) -> (MrRef, News, bool) {
        if reading.is_whole()
            && let Known::Yes(log) = &mut self.merges
        {
            log.finish(reading.mr.id);
        }
        let author = reading.author();
        // Only a last reading of a merge of the user's can name a merge request not watched yet.
        let entry = self.watched.entry(reading.mr.id).or_insert_with(|| {
            let mut entry = if is_new {
                WatchedMr::empty(now_ms)
            } else {
                WatchedMr::unread(now_ms)
            };
            entry.sources = only_mine();
            entry
        });
        if entry.archived {
            entry.start_over();
        }
        entry.mr = Some(reading.mr.clone());
        let opened = entry.sources.contains(&Source::Mine) || author == Some(me);
        let own = opened || entry.sources.contains(&Source::Review);
        let Reading {
            mr,
            detail,
            notes,
            approvals,
            reviewers,
            ..
        } = reading;
        let mut news = News::default();
        if let Known::Yes(notes) = notes {
            news.comments = entry.observe_notes(&notes, me);
        }
        if let Known::Yes(detail) = detail {
            news.failed_pipeline = entry.observe_pipeline(detail.pipeline);
            if let Some(conflict) = detail.conflict {
                news.conflict = entry.observe_conflict(conflict);
            }
            if let Some(blocking) = detail.blocking_discussions {
                news.blocking_discussions = entry.observe_blocking_discussions(blocking);
            }
            if let Some(state) = detail.state {
                news.merged = entry.observe_state(state);
            }
        }
        if let Known::Yes(mut approvals) = approvals {
            // The user's own approval is news only on their own merge request.
            if !opened {
                approvals.retain(|approval| approval.approver != me);
            }
            news.approvals = entry.observe_approvals(&approvals);
        }
        if let Known::Yes(reviewers) = reviewers {
            let asking = reviewers
                .iter()
                .filter(|reviewer| reviewer.requests_changes && reviewer.user != me)
                .map(|reviewer| reviewer.user)
                .collect();
            news.changes_requested = entry.observe_changes_requested(&asking);
        }
        (mr, news, own)
    }

    /// A merge request gone from the listing of a followed project leaves it once a reading
    /// told why, or after a day of failed readings.
    fn see_departures(
        &mut self,
        projects: &BTreeMap<ProjectId, Known<Vec<OpenMr>>>,
        concluded: &BTreeMap<MrId, MrState>,
        now_ms: u64,
    ) {
        for (id, entry) in &mut self.watched {
            let is_told = concluded.contains_key(id);
            let is_late = now_ms.saturating_sub(entry.last_seen_ms) >= DEPARTURE_MS;
            entry.sources.retain(|source| match source {
                Source::Project(project) => {
                    !(is_listed_without(projects.get(project), *id) && (is_told || is_late))
                }
                Source::Mine | Source::Review | Source::Pin => true,
            });
        }
    }

    /// Compares the review requests `listed` with those known, within `reached`.
    fn observe_reviews(
        &mut self,
        listed: Vec<OpenMr>,
        readings: &BTreeMap<MrId, Known<Vec<Reviewer>>>,
        reached: &Reached,
        archiving: &Archiving,
        me: UserId,
        now_ms: u64,
    ) -> Vec<(MrRef, News)> {
        let reached_before = std::mem::replace(&mut self.targets.reviewed, reached.clone());
        let (mut known, is_baseline) = match std::mem::take(&mut self.reviews) {
            Known::Yes(known) => (known, false),
            Known::No => (BTreeMap::new(), true),
        };
        let listed: BTreeMap<MrId, OpenMr> = listed
            .into_iter()
            .filter(|open| open.author != me && reached.holds(&open.mr))
            .map(|open| (open.mr.id, open))
            .collect();
        known.retain(|_, entry| entry.mr.as_ref().is_none_or(|mr| reached.holds(mr)));
        for (id, entry) in &mut known {
            let project = entry.mr.as_ref().map(|mr| mr.project_id);
            let is_listed = listed.contains_key(id);
            if project.is_some_and(|project| archiving.hides(project)) {
                entry.archived = true;
            } else if is_listed
                || project.is_some_and(|project| archiving.is_unsure(project))
                || (entry.archived && !project.is_some_and(|project| archiving.shows(project)))
            {
                // Listed, or not known to be gone: left as it stands.
            } else {
                entry.requested = false;
                entry.archived = false;
            }
        }
        let mut found = Vec::new();
        for (id, open) in listed {
            let progress = match readings.get(&id) {
                Some(Known::Yes(reviewers)) => reviewers
                    .iter()
                    .find(|reviewer| reviewer.user == me)
                    .map_or(Known::No, |reviewer| Known::Yes(reviewer.progress)),
                Some(Known::No) | None => Known::No,
            };
            // What a newly named target holds is history, like what archiving hid.
            let was_hidden = known.get(&id).is_some_and(|entry| entry.archived);
            let is_history = is_baseline
                || archiving.is_revealed(id)
                || was_hidden
                || !reached_before.holds(&open.mr);
            let entry = known.entry(id).or_insert_with(|| ReviewState {
                requested: is_history,
                progress: Known::No,
                mr: None,
                archived: false,
                last_seen_ms: now_ms,
            });
            entry.archived = false;
            let submitted_before = entry.progress == Known::Yes(ReviewProgress::Submitted);
            let asked_again = submitted_before && progress == Known::Yes(ReviewProgress::Awaiting);
            let is_news = !is_history && (!entry.requested || asked_again);
            let review_request = is_news.then_some(if submitted_before {
                ReviewRequestKind::Again
            } else {
                ReviewRequestKind::First
            });
            entry.requested = true;
            entry.last_seen_ms = now_ms;
            entry.mr = Some(open.mr.clone());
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

    /// The merge requests within `coverage` that need the user after the scan of `now_ms`, which
    /// could not read `gaps`; theirs first. Those the scan could not read again keep their last
    /// known problems, marked stale; those it read without problems, or that left a listing able
    /// to tell, are not there.
    pub(crate) fn attention(
        &self,
        coverage: &Coverage,
        gaps: &Gaps,
        now_ms: u64,
    ) -> Vec<Attention> {
        let mut found: BTreeMap<MrId, Attention> = BTreeMap::new();
        let mut add = |mr: &MrRef, problems: Vec<Problem>, own: bool, stale: bool| {
            let attention = found.entry(mr.id).or_insert_with(|| Attention {
                mr: mr.clone(),
                problems: Vec::new(),
                own: false,
                stale: false,
            });
            attention.problems.extend(problems);
            attention.own |= own;
            attention.stale |= stale;
        };
        if let Known::Yes(reviews) = &self.reviews {
            let reached = Reached {
                reach: coverage.personal.clone(),
                pins: self.pinned(coverage, &Observation::default()),
                without_archived: coverage.archived == Archived::Excluded,
            };
            for entry in reviews.values() {
                let is_awaited =
                    entry.requested && entry.progress != Known::Yes(ReviewProgress::Submitted);
                if let (true, Some(mr)) = (is_awaited && !entry.archived, &entry.mr)
                    && reached.holds(mr)
                {
                    let stale = entry.last_seen_ms != now_ms || gaps.readings.contains(&mr.id);
                    add(mr, vec![Problem::ReviewAwaited], true, stale);
                }
            }
        }
        for (id, entry) in &self.watched {
            let Some(mr) = &entry.mr else {
                continue;
            };
            let is_open = matches!(entry.state, Known::Yes(MrState::Opened) | Known::No);
            let problems = entry.problems();
            if !entry.present
                || entry.archived
                || !is_open
                || entry.sources.is_empty()
                || problems.is_empty()
            {
                continue;
            }
            let own =
                entry.sources.contains(&Source::Mine) || entry.sources.contains(&Source::Review);
            let stale = entry.last_seen_ms != now_ms || gaps.readings.contains(id);
            add(mr, problems, own, stale);
        }
        let mut found: Vec<Attention> = found.into_values().collect();
        found.sort_by_key(|attention| (!attention.own, attention.mr.id));
        found
    }
}

/// Whether `listing` succeeded and does not hold `id`.
fn is_listed_without(listing: Option<&Known<Vec<OpenMr>>>, id: MrId) -> bool {
    matches!(listing, Some(Known::Yes(listed)) if listed.iter().all(|open| open.mr.id != id))
}

/// Whether `id` is above the newest of a listing that succeeded.
fn is_above(newest: &Known<Option<MrId>>, id: MrId) -> bool {
    matches!(newest, Known::Yes(newest) if Some(id) > *newest)
}

impl WatchedMr {
    /// Everything read on it will be news.
    fn empty(now_ms: u64) -> Self {
        Self {
            mr: None,
            sources: BTreeSet::new(),
            notes: Known::Yes(BTreeSet::new()),
            pipeline: Known::Yes(None),
            approvals: Known::Yes(BTreeMap::new()),
            conflict: Known::Yes(false),
            changes_requested: Known::Yes(BTreeSet::new()),
            state: Known::Yes(MrState::Opened),
            blocking_discussions: Known::Yes(false),
            present: true,
            archived: false,
            last_seen_ms: now_ms,
        }
    }

    /// The first reading of everything will be silent.
    fn unread(now_ms: u64) -> Self {
        Self {
            mr: None,
            sources: BTreeSet::new(),
            notes: Known::No,
            pipeline: Known::No,
            approvals: Known::No,
            conflict: Known::No,
            changes_requested: Known::No,
            state: Known::No,
            blocking_discussions: Known::No,
            present: true,
            archived: false,
            last_seen_ms: now_ms,
        }
    }

    /// Forgets what was read before its project was hidden as archived: its next reading is a
    /// silent baseline, so what happened meanwhile is not news.
    fn start_over(&mut self) {
        *self = Self {
            mr: self.mr.take(),
            sources: std::mem::take(&mut self.sources),
            present: self.present,
            ..Self::unread(self.last_seen_ms)
        };
    }

    fn problems(&self) -> Vec<Problem> {
        let mut problems = Vec::new();
        if let Known::Yes(asking) = &self.changes_requested
            && !asking.is_empty()
        {
            problems.push(Problem::ChangesRequested(asking.len()));
        }
        if let Known::Yes(Some(pipeline)) = &self.pipeline
            && pipeline.has_failed()
        {
            problems.push(Problem::FailedPipeline(pipeline.id));
        }
        if self.conflict == Known::Yes(true) {
            problems.push(Problem::Conflict);
        }
        if self.blocking_discussions == Known::Yes(true) {
            problems.push(Problem::BlockingDiscussions);
        }
        problems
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

    /// A conflict is news when GitLab confirms it after confirming there was none. One that
    /// lasts is not news again; one that comes back after a resolution is.
    fn observe_conflict(&mut self, conflict: bool) -> bool {
        let before = std::mem::replace(&mut self.conflict, Known::Yes(conflict));
        conflict && before == Known::Yes(false)
    }

    /// Like a conflict: news when blocking discussions follow a reading that found none, so one
    /// that lasts is not news again and one that comes back after a resolution is.
    fn observe_blocking_discussions(&mut self, blocking: bool) -> bool {
        let before = std::mem::replace(&mut self.blocking_discussions, Known::Yes(blocking));
        blocking && before == Known::Yes(false)
    }

    /// A merge is news when it follows a state known to be another. It is final: a late replica
    /// that still shows the merge request open does not undo it.
    fn observe_state(&mut self, state: MrState) -> bool {
        if self.state == Known::Yes(MrState::Merged) {
            return false;
        }
        let was_known = self.state.is_known();
        self.state = Known::Yes(state);
        state == MrState::Merged && was_known
    }

    /// A request for changes is news when its reviewer was not asking for any before.
    fn observe_changes_requested(&mut self, asking: &BTreeSet<UserId>) -> BTreeSet<UserId> {
        let before = std::mem::replace(&mut self.changes_requested, Known::Yes(asking.clone()));
        match before {
            Known::Yes(before) => asking.difference(&before).copied().collect(),
            Known::No => BTreeSet::new(),
        }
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

    fn map<T, U>(known: Known<T>, change: impl FnOnce(T) -> U) -> Known<U> {
        match known {
            Known::Yes(value) => Known::Yes(change(value)),
            Known::No => Known::No,
        }
    }

    const NONE: [u64; 0] = [];

    const ME: UserId = UserId(1);
    const ALICE: UserId = UserId(2);
    const BOB: UserId = UserId(5);

    fn mr(id: u64) -> MrRef {
        in_project(id, 3)
    }

    fn in_project(id: u64, project: u64) -> MrRef {
        MrRef {
            id: MrId(id),
            iid: MrIid(id),
            project_id: ProjectId(project),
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

    fn open_detail(author: UserId, pipeline: Option<Pipeline>) -> MrDetail {
        MrDetail {
            author: Some(author),
            state: Some(MrState::Opened),
            pipeline,
            conflict: None,
            blocking_discussions: None,
        }
    }

    /// A whole reading of an open merge request of the user's.
    fn authored(id: u64, notes: &[u64], pipeline: Option<Pipeline>) -> Reading {
        Reading {
            mr: mr(id),
            author: Some(ME),
            activity: true,
            detail: Known::Yes(open_detail(ME, pipeline)),
            notes: Known::Yes(notes.iter().map(|id| note(*id, ALICE)).collect()),
            approvals: Known::Yes(Vec::new()),
            reviewers: Known::Yes(Vec::new()),
        }
    }

    /// Approved by each account at a second of a given minute, or at an unknown time.
    fn approved(id: u64, approvals: &[(u64, Option<u32>)]) -> Reading {
        let approvals = approvals.iter().map(|(approver, second)| Approval {
            approver: UserId(*approver),
            at: second.map(at),
        });
        Reading {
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

    fn unread(id: u64) -> Reading {
        Reading {
            mr: mr(id),
            author: Some(ME),
            activity: true,
            detail: Known::No,
            notes: Known::No,
            approvals: Known::No,
            reviewers: Known::No,
        }
    }

    /// A merge request of someone else's, read whole, in `project`.
    fn others(id: u64, project: u64, notes: &[u64]) -> Reading {
        Reading {
            mr: in_project(id, project),
            author: Some(BOB),
            detail: Known::Yes(open_detail(BOB, None)),
            ..authored(id, notes, None)
        }
    }

    fn with_detail(reading: Reading, change: impl FnOnce(&mut MrDetail)) -> Reading {
        let detail = map(reading.detail, |mut detail| {
            change(&mut detail);
            detail
        });
        Reading { detail, ..reading }
    }

    fn review(id: u64, progress: Known<ReviewProgress>) -> (OpenMr, Reading) {
        review_in(id, 3, progress)
    }

    fn review_in(id: u64, project: u64, progress: Known<ReviewProgress>) -> (OpenMr, Reading) {
        let open = OpenMr {
            mr: in_project(id, project),
            author: BOB,
        };
        let reading = Reading {
            mr: open.mr.clone(),
            author: Some(BOB),
            activity: false,
            detail: Known::No,
            notes: Known::No,
            approvals: Known::No,
            reviewers: map(progress, |progress| {
                vec![Reviewer {
                    user: ME,
                    progress,
                    requests_changes: false,
                }]
            }),
        };
        (open, reading)
    }

    fn listing(readings: &[Reading]) -> Vec<OpenMr> {
        readings
            .iter()
            .map(|reading| OpenMr {
                mr: reading.mr.clone(),
                author: reading.author.unwrap_or(ME),
            })
            .collect()
    }

    fn see_authored(state: &mut WatchState, listed: Vec<Reading>) -> Vec<Alert> {
        let observation = Observation {
            authored: Known::Yes(listing(&listed)),
            readings: listed,
            ..Observation::default()
        };
        state.observe(observation, &Coverage::default(), ME, NOW)
    }

    /// A scan that lists open and merged merge requests and reads what it must of the merged ones,
    /// which GitLab says are merged.
    fn see_merged(
        state: &mut WatchState,
        open: Vec<Reading>,
        merged: Vec<MergedMr>,
        last_reading: impl Fn(u64) -> Reading,
    ) -> Vec<Alert> {
        let to_read = state.merged_to_read(&merged);
        let last = to_read.iter().map(|mr| {
            with_detail(last_reading(mr.id.0), |detail| {
                detail.state = Some(MrState::Merged);
            })
        });
        let observation = Observation {
            authored: Known::Yes(listing(&open)),
            merged: Known::Yes(merged),
            readings: open.into_iter().chain(last).collect(),
            ..Observation::default()
        };
        state.observe(observation, &Coverage::default(), ME, NOW)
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

    fn see_reviews(state: &mut WatchState, listed: Vec<(OpenMr, Reading)>) -> Vec<Alert> {
        let (listed, readings) = listed.into_iter().unzip();
        let observation = Observation {
            reviews: Known::Yes(listed),
            readings,
            ..Observation::default()
        };
        state.observe(observation, &Coverage::default(), ME, NOW)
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
        let observation = || {
            let (request, progress) = review(20, Known::Yes(ReviewProgress::Awaiting));
            let mine = Reading {
                approvals: approved(10, &[(2, Some(1)), (3, None)]).approvals,
                ..authored(10, &[100, 101], Some(pipeline(7, "failed")))
            };
            Observation {
                authored: Known::Yes(listing(std::slice::from_ref(&mine))),
                reviews: Known::Yes(vec![request]),
                merged: Known::Yes(vec![merged(5, 0), merged(6, 1)]),
                readings: vec![mine, progress],
                ..Observation::default()
            }
        };
        let coverage = Coverage::default();
        assert_eq!(state.observe(observation(), &coverage, ME, NOW), []);
        let baseline = state.clone();
        assert_eq!(state.observe(observation(), &coverage, ME, NOW), []);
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
        assert!(!alerts[0].followed);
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
                    assert!(!alert.followed);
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
        // A listing that still shows it open changes nothing, now or later.
        let open = vec![authored(10, &[100], None)];
        assert_eq!(see_merged(&mut state, open, listed(), last), []);
        let read_merged = with_detail(authored(10, &[100], None), |detail| {
            detail.state = Some(MrState::Merged);
        });
        assert_eq!(see_authored(&mut state, vec![read_merged]), []);
    }

    #[test]
    fn what_came_just_before_a_merge_travels_with_it() {
        let mut state = after_merge_baseline();
        let last = |id| Reading {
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
                readings: readings.collect(),
                ..Observation::default()
            };
            state.observe(observation, &Coverage::default(), ME, NOW)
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

        let coverage = Coverage::default();
        assert_eq!(
            state.observe(Observation::default(), &coverage, ME, NOW),
            []
        );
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
        let coverage = Coverage::default();
        state.observe(empty(), &coverage, ME, NOW + RETENTION_MS);
        assert_eq!(state.watched.len(), 1);
        state.observe(empty(), &coverage, ME, NOW + RETENTION_MS + 1);
        assert_eq!(state.watched.len(), 0);
        let reopened = authored(10, &[100, 101], None);
        assert_eq!(see_authored(&mut state, vec![reopened]), [], "new baseline");
    }

    // Targets: followed projects and pins.

    const FOLLOWED: u64 = 7;
    const ELSEWHERE: u64 = 9;

    /// The user's own in `mine` (everywhere when `None`), everyone's in `everyone`, and `pins`.
    fn coverage(mine: Option<&[u64]>, everyone: &[u64], pins: &[&str]) -> Coverage {
        Coverage {
            personal: mine.map_or(Reach::Everywhere, |projects| {
                Reach::Projects(projects.iter().copied().map(ProjectId).collect())
            }),
            everyone: everyone
                .iter()
                .map(|project| (ProjectId(*project), None))
                .collect(),
            pins: pins.iter().map(|pin| pin.parse().unwrap()).collect(),
            archived: Archived::Excluded,
        }
    }

    fn pin_of(id: u64) -> Pin {
        format!("g/p!{id}").parse().unwrap()
    }

    fn pinned_reading(reading: &Reading) -> PinnedMr {
        PinnedMr {
            mr: reading.mr.clone(),
            detail: match &reading.detail {
                Known::Yes(detail) => detail.clone(),
                Known::No => open_detail(BOB, None),
            },
        }
    }

    /// One scan through `coverage`: the user's own listed in `mine`, the open ones of the
    /// followed project in `project`, the `pinned` ones read by their pin, at `now`.
    struct Scan {
        coverage: Coverage,
        mine: Known<Vec<Reading>>,
        project: Known<Vec<Reading>>,
        pinned: Vec<Reading>,
        /// Read because a listing no longer holds them.
        departed: Vec<Reading>,
        reviews: Option<Vec<(OpenMr, Reading)>>,
        now: u64,
    }

    impl Scan {
        fn through(coverage: Coverage) -> Self {
            Self {
                coverage,
                mine: Known::Yes(Vec::new()),
                project: Known::No,
                pinned: Vec::new(),
                departed: Vec::new(),
                reviews: None,
                now: NOW,
            }
        }

        /// Plans as the scan does, then hands over only the readings planned.
        fn run(self, state: &mut WatchState) -> (Vec<Alert>, Vec<Planned>) {
            let mut readings: Vec<Reading> = Vec::new();
            let mut observation = Observation {
                authored: map(self.mine.as_ref(), |listed| listing(listed)),
                ..Observation::default()
            };
            if let Known::Yes(mine) = self.mine {
                readings.extend(mine);
            }
            if self.coverage.everyone.contains_key(&ProjectId(FOLLOWED)) {
                observation.projects.insert(
                    ProjectId(FOLLOWED),
                    map(self.project.as_ref(), |listed| listing(listed)),
                );
            }
            if let Known::Yes(project) = self.project {
                readings.extend(project);
            }
            for reading in self.pinned {
                observation.pins.insert(
                    pin_of(reading.mr.id.0),
                    Known::Yes(pinned_reading(&reading)),
                );
                readings.push(reading);
            }
            readings.extend(self.departed);
            if let Some(reviews) = self.reviews {
                let (listed, progress): (Vec<_>, Vec<_>) = reviews.into_iter().unzip();
                observation.reviews = Known::Yes(listed);
                readings.extend(progress);
            }
            let plan = state.plan(&self.coverage, &observation, ME);
            // The first reading given for a merge request stands for all.
            let mut by_id: BTreeMap<MrId, Reading> = BTreeMap::new();
            for reading in readings {
                by_id.entry(reading.mr.id).or_insert(reading);
            }
            observation.readings = plan
                .iter()
                .filter_map(|planned| {
                    let mut reading = by_id.remove(&planned.mr.id)?;
                    reading.activity = planned.activity;
                    Some(reading)
                })
                .collect();
            let alerts = state.observe(observation, &self.coverage, ME, self.now);
            (alerts, plan)
        }
    }

    fn planned_ids(plan: &[Planned]) -> Vec<(u64, bool)> {
        plan.iter()
            .map(|planned| (planned.mr.id.0, planned.activity))
            .collect()
    }

    #[test]
    fn a_followed_project_is_silent_at_first_then_tells_the_news_of_everyone() {
        let mut state = WatchState::default();
        let see = |state: &mut WatchState, listed: Vec<Reading>| {
            let mut scan = Scan::through(coverage(Some(&[FOLLOWED]), &[FOLLOWED], &[]));
            scan.project = Known::Yes(listed);
            scan.run(state).0
        };
        let failed = Reading {
            detail: Known::Yes(open_detail(BOB, Some(pipeline(4, "failed")))),
            ..others(30, FOLLOWED, &[300])
        };
        assert_eq!(see(&mut state, vec![failed]), [], "history");

        let commented = Reading {
            approvals: Known::Yes(vec![
                Approval {
                    approver: ME,
                    at: Some(at(1)),
                },
                Approval {
                    approver: ALICE,
                    at: Some(at(2)),
                },
            ]),
            ..others(30, FOLLOWED, &[300, 301])
        };
        let new = others(31, FOLLOWED, &[310]);
        let alerts = see(&mut state, vec![commented, new]);
        assert_eq!(comment_ids(&alerts), [301, 310]);
        assert_eq!(approvers(&alerts), [ALICE.0], "not the user's own");
        assert!(alerts.iter().all(|alert| alert.followed));
        assert_eq!(see(&mut state, vec![others(30, FOLLOWED, &[300, 301])]), []);
    }

    #[test]
    fn the_users_own_count_only_in_the_projects_named() {
        let mut state = WatchState::default();
        let elsewhere = || Reading {
            mr: in_project(12, ELSEWHERE),
            ..authored(12, &[120], None)
        };
        let mut scan = Scan::through(coverage(Some(&[3]), &[], &[]));
        scan.mine = Known::Yes(vec![authored(10, &[100], None), elsewhere()]);
        scan.reviews = Some(vec![
            review(20, Known::Yes(ReviewProgress::Awaiting)),
            review_in(21, ELSEWHERE, Known::Yes(ReviewProgress::Awaiting)),
        ]);
        let (alerts, plan) = scan.run(&mut state);
        assert_eq!(alerts, []);
        assert_eq!(
            planned_ids(&plan),
            [(10, true), (20, true)],
            "a review request in a project named is read whole"
        );
        assert_eq!(
            state.watched.keys().map(|id| id.0).collect::<Vec<_>>(),
            [10, 20]
        );
    }

    #[test]
    fn widening_back_to_everywhere_brings_the_rest_silently() {
        let mut state = WatchState::default();
        let elsewhere = |notes: &[u64]| Reading {
            mr: in_project(12, ELSEWHERE),
            ..authored(12, notes, None)
        };
        let request = |id| review_in(id, ELSEWHERE, Known::Yes(ReviewProgress::Awaiting));
        let mut scan = Scan::through(coverage(None, &[], &[]));
        scan.mine = Known::Yes(vec![elsewhere(&[120])]);
        scan.reviews = Some(vec![request(21)]);
        scan.run(&mut state);

        let mut scan = Scan::through(coverage(Some(&[3]), &[], &[]));
        scan.mine = Known::Yes(vec![elsewhere(&[120, 121])]);
        scan.reviews = Some(vec![request(21)]);
        assert_eq!(scan.run(&mut state).0, []);
        assert!(state.watched.is_empty(), "forgotten");

        let mut scan = Scan::through(coverage(None, &[], &[]));
        scan.mine = Known::Yes(vec![elsewhere(&[120, 121, 122])]);
        scan.reviews = Some(vec![request(21), request(22)]);
        let (alerts, _) = scan.run(&mut state);
        assert_eq!(
            alerts.len(),
            0,
            "what came while it was not followed is history"
        );

        let mut scan = Scan::through(coverage(None, &[], &[]));
        scan.mine = Known::Yes(vec![elsewhere(&[120, 121, 122, 123])]);
        scan.reviews = Some(vec![request(21), request(22), request(23)]);
        let (alerts, _) = scan.run(&mut state);
        assert_eq!(comment_ids(&alerts), [123]);
        let asked: Vec<u64> = alerts
            .iter()
            .filter(|alert| alert.news.review_request.is_some())
            .map(|alert| alert.mr.id.0)
            .collect();
        assert_eq!(asked, [23]);
    }

    #[test]
    fn a_pin_is_watched_wherever_it_is_silent_at_first_and_shown_as_it_stands() {
        let mut state = WatchState::default();
        let pinned = |notes: &[u64], conflict: Option<bool>| {
            with_detail(others(40, ELSEWHERE, notes), |detail| {
                detail.pipeline = Some(pipeline(6, "failed"));
                detail.conflict = conflict;
            })
        };
        let see = |state: &mut WatchState, reading: Reading| {
            let mut scan = Scan::through(coverage(Some(&[3]), &[], &["g/p!40"]));
            scan.pinned = vec![reading];
            scan.run(state)
        };
        let (alerts, plan) = see(&mut state, pinned(&[400], Some(true)));
        assert_eq!(alerts, [], "a new target is history");
        assert_eq!(planned_ids(&plan), [(40, true)]);
        assert_eq!(
            plan[0].detail.as_ref().map(|detail| detail.conflict),
            Some(Some(true)),
            "the pin's own reading is reused"
        );
        let attention = state.attention(
            &coverage(Some(&[3]), &[], &["g/p!40"]),
            &Gaps::default(),
            NOW,
        );
        assert_eq!(attention.len(), 1);
        assert_eq!(
            attention[0].problems,
            [Problem::FailedPipeline(PipelineId(6)), Problem::Conflict]
        );

        let (alerts, _) = see(&mut state, pinned(&[400, 401], None));
        assert_eq!(comment_ids(&alerts), [401]);
        assert!(alerts[0].followed);
        assert!(
            !alerts[0].news.conflict,
            "an unchecked state resolves nothing"
        );
        assert_eq!(
            state
                .attention(
                    &coverage(Some(&[3]), &[], &["g/p!40"]),
                    &Gaps::default(),
                    NOW
                )
                .len(),
            1
        );
    }

    #[test]
    fn a_conflict_is_news_when_confirmed_and_again_after_a_resolution() {
        let mut state = WatchState::default();
        let mut see = |conflict: Option<bool>| -> bool {
            let reading = with_detail(authored(10, &[], None), |detail| {
                detail.conflict = conflict;
            });
            see_authored(&mut state, vec![reading])
                .first()
                .is_some_and(|alert| alert.news.conflict)
        };
        assert!(!see(Some(true)), "baseline");
        assert!(!see(Some(true)), "it lasts");
        assert!(!see(None), "unchecked");
        assert!(!see(Some(true)), "still the same");
        assert!(!see(Some(false)), "resolved");
        assert!(!see(None));
        assert!(see(Some(true)), "back");
        assert!(!see(Some(true)));
    }

    #[test]
    fn blocking_discussions_are_news_when_confirmed_and_an_unknown_answer_resolves_nothing() {
        let mut state = WatchState::default();
        let mut see = |blocking: Option<bool>| -> (bool, Vec<Problem>) {
            let reading = with_detail(authored(10, &[], None), |detail| {
                detail.blocking_discussions = blocking;
            });
            let alerts = see_authored(&mut state, vec![reading]);
            let told = alerts
                .first()
                .is_some_and(|alert| alert.news.blocking_discussions);
            let shown = state.attention(&Coverage::default(), &Gaps::default(), NOW);
            (
                told,
                shown.into_iter().flat_map(|one| one.problems).collect(),
            )
        };
        let blocked = vec![Problem::BlockingDiscussions];
        assert_eq!(see(None), (false, vec![]), "nothing known");
        assert_eq!(see(Some(true)), (false, blocked.clone()), "baseline");
        assert_eq!(see(None), (false, blocked.clone()), "still the last known");
        assert_eq!(see(Some(true)), (false, blocked.clone()), "it lasts");
        assert_eq!(see(Some(false)), (false, vec![]), "resolved");
        assert_eq!(see(None), (false, vec![]));
        assert_eq!(see(Some(true)), (true, blocked.clone()), "back");
        assert_eq!(see(Some(true)), (false, blocked));
    }

    #[test]
    fn a_review_request_in_a_project_named_is_watched_while_asked() {
        let mut state = WatchState::default();
        let asked = |notes: &[u64]| {
            let (open, reading) = review(20, Known::Yes(ReviewProgress::Awaiting));
            let whole = Reading {
                reviewers: reading.reviewers,
                ..others(20, 3, notes)
            };
            (open, whole)
        };
        let see = |state: &mut WatchState, mine: Option<&[u64]>, reviews| {
            let mut scan = Scan::through(coverage(mine, &[], &[]));
            scan.reviews = reviews;
            scan.run(state)
        };
        let watched = |state: &WatchState| state.watched.keys().map(|id| id.0).collect::<Vec<_>>();
        let (alerts, plan) = see(&mut state, Some(&[3]), Some(vec![asked(&[200])]));
        assert_eq!((alerts, planned_ids(&plan)), (vec![], vec![(20, true)]));
        let (alerts, _) = see(&mut state, Some(&[3]), Some(vec![asked(&[200, 201])]));
        assert_eq!(comment_ids(&alerts), [201]);
        assert!(!alerts[0].followed, "the user is asked");

        let (alerts, plan) = see(&mut state, Some(&[3]), None);
        assert_eq!((alerts, plan), (vec![], vec![]), "the listing failed");
        assert_eq!(watched(&state), [20], "kept until a listing tells");
        let gaps = Gaps {
            reviews: true,
            ..Gaps::default()
        };
        let shown = state.attention(&coverage(Some(&[3]), &[], &[]), &gaps, NOW + 1);
        assert_eq!(
            shown
                .iter()
                .map(|one| (one.problems.clone(), one.stale))
                .collect::<Vec<_>>(),
            [(vec![Problem::ReviewAwaited], true)],
            "the review still awaited, as last known"
        );

        see(&mut state, Some(&[3]), Some(vec![]));
        assert_eq!(watched(&state), [] as [u64; 0], "no longer asked");
        let (alerts, _) = see(&mut state, Some(&[3]), Some(vec![asked(&[200, 201, 202])]));
        assert_eq!(
            alerts[0].news.review_request,
            Some(ReviewRequestKind::First)
        );
        assert_eq!(
            alerts[0].news.comments.total, 0,
            "asked again, silently read"
        );

        let (_, plan) = see(&mut state, None, Some(vec![asked(&[200, 201, 202])]));
        assert_eq!(planned_ids(&plan), [(20, false)], "everywhere, review only");
        assert_eq!(watched(&state), [] as [u64; 0]);
    }

    #[test]
    fn attention_keeps_what_a_failed_listing_hides_and_drops_what_one_shows_gone() {
        let mut state = WatchState::default();
        let failing = |id| Reading {
            detail: Known::Yes(open_detail(ME, Some(pipeline(6, "failed")))),
            ..authored(id, &[], None)
        };
        let covered = Coverage::default();
        see_authored(&mut state, vec![failing(10), failing(11)]);
        let shown = |state: &WatchState, gaps: &Gaps, now| {
            state
                .attention(&covered, gaps, now)
                .into_iter()
                .map(|one| (one.mr.id.0, one.stale))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            shown(&state, &Gaps::default(), NOW),
            [(10, false), (11, false)]
        );

        let later = NOW + 60_000;
        let observation = Observation::default();
        let gaps = state.gaps(&observation);
        state.observe(observation, &covered, ME, later);
        assert_eq!(shown(&state, &gaps, later), [(10, true), (11, true)]);

        let even_later = later + 60_000;
        let observation = Observation {
            authored: Known::Yes(listing(&[failing(10)])),
            readings: vec![unread(10)],
            ..Observation::default()
        };
        let gaps = state.gaps(&observation);
        state.observe(observation, &covered, ME, even_later);
        assert_eq!(
            shown(&state, &gaps, even_later),
            [(10, true)],
            "11 left the listing; 10 could not be read"
        );
    }

    #[test]
    fn a_request_for_changes_is_news_once_per_reviewer_until_they_review_again() {
        let mut state = WatchState::default();
        let mut see = |asking: &[UserId]| -> Vec<u64> {
            let reviewers = [ALICE, BOB, ME].map(|user| Reviewer {
                user,
                progress: ReviewProgress::Submitted,
                requests_changes: asking.contains(&user),
            });
            let reading = Reading {
                reviewers: Known::Yes(reviewers.into()),
                ..authored(10, &[], None)
            };
            see_authored(&mut state, vec![reading])
                .iter()
                .flat_map(|alert| &alert.news.changes_requested)
                .map(|user| user.0)
                .collect()
        };
        assert_eq!(see(&[ALICE]), NONE, "baseline");
        assert_eq!(see(&[ALICE, BOB, ME]), [BOB.0], "not the user's own");
        assert_eq!(see(&[ALICE, BOB]), NONE, "it lasts");
        assert_eq!(see(&[BOB]), NONE, "Alice reviewed again");
        assert_eq!(see(&[ALICE, BOB]), [ALICE.0], "and asks again");
    }

    #[test]
    fn removing_a_pin_forgets_it_and_pinning_it_again_starts_silently() {
        let mut state = WatchState::default();
        let pinned = |notes: &[u64]| others(40, ELSEWHERE, notes);
        let see = |state: &mut WatchState, pins: &[&str], reading: Reading| {
            let mut scan = Scan::through(coverage(None, &[], pins));
            if !pins.is_empty() {
                scan.pinned = vec![reading];
            }
            scan.run(state).0
        };
        assert_eq!(see(&mut state, &["g/p!40"], pinned(&[400])), []);
        assert_eq!(state.watched.len(), 1);
        assert_eq!(see(&mut state, &[], pinned(&[400, 401])), []);
        assert!(state.watched.is_empty());
        assert_eq!(see(&mut state, &["g/p!40"], pinned(&[400, 401, 402])), []);
        let alerts = see(&mut state, &["g/p!40"], pinned(&[400, 401, 402, 403]));
        assert_eq!(comment_ids(&alerts), [403]);
    }

    #[test]
    fn a_merge_request_brought_three_times_is_read_once_and_told_once() {
        let mut state = WatchState::default();
        let mine = |notes: &[u64]| Reading {
            mr: in_project(10, FOLLOWED),
            ..authored(10, notes, None)
        };
        let see = |state: &mut WatchState, notes: &[u64]| {
            let mut scan = Scan::through(coverage(Some(&[FOLLOWED]), &[FOLLOWED], &["g/p!10"]));
            scan.mine = Known::Yes(vec![mine(notes)]);
            scan.project = Known::Yes(vec![mine(notes)]);
            scan.pinned = vec![mine(notes)];
            scan.reviews = Some(Vec::new());
            scan.run(state)
        };
        let (alerts, plan) = see(&mut state, &[100]);
        assert_eq!((alerts, planned_ids(&plan)), (vec![], vec![(10, true)]));
        let (alerts, _) = see(&mut state, &[100, 101]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(comment_ids(&alerts), [101]);
        assert!(!alerts[0].followed, "the user's own");
        let sources: Vec<Source> = state.watched[&MrId(10)].sources.iter().copied().collect();
        assert_eq!(
            sources,
            [
                Source::Mine,
                Source::Project(ProjectId(FOLLOWED)),
                Source::Pin
            ]
        );
    }

    #[test]
    fn a_followed_merge_request_that_leaves_is_read_once_more_to_tell_a_merge() {
        let mut state = WatchState::default();
        let see = |state: &mut WatchState, listed: Vec<Reading>, departed: Vec<Reading>| {
            let mut scan = Scan::through(coverage(Some(&[FOLLOWED]), &[FOLLOWED], &[]));
            scan.project = Known::Yes(listed);
            scan.departed = departed;
            scan.run(state)
        };
        let open = |id| others(id, FOLLOWED, &[]);
        let gone = |id, state| {
            with_detail(others(id, FOLLOWED, &[id * 10]), |detail| {
                detail.state = Some(state);
            })
        };
        see(&mut state, vec![open(30), open(31), open(32)], Vec::new());
        see(&mut state, vec![open(30), open(31), open(32)], Vec::new());

        let departed = vec![
            gone(30, MrState::Merged),
            gone(31, MrState::Closed),
            gone(32, MrState::Opened),
        ];
        let (alerts, plan) = see(&mut state, Vec::new(), departed);
        assert_eq!(planned_ids(&plan), [(30, true), (31, true), (32, true)]);
        assert_eq!(merges(&alerts), [30]);
        assert_eq!(comment_ids(&alerts), [300, 310, 320]);
        assert!(state.watched.is_empty(), "each left the project");

        let (alerts, plan) = see(&mut state, Vec::new(), Vec::new());
        assert_eq!((alerts, plan), (vec![], vec![]));
    }

    #[test]
    fn a_followed_merge_request_never_read_whole_still_tells_its_merge() {
        let mut state = WatchState::default();
        let see = |state: &mut WatchState, listed: Vec<Reading>, departed: Vec<Reading>| {
            let mut scan = Scan::through(coverage(Some(&[FOLLOWED]), &[FOLLOWED], &[]));
            scan.project = Known::Yes(listed);
            scan.departed = departed;
            scan.run(state).0
        };
        let failing = || Reading {
            mr: in_project(30, FOLLOWED),
            author: Some(BOB),
            ..unread(30)
        };
        assert_eq!(
            see(&mut state, vec![failing()], Vec::new()),
            [],
            "a baseline, unread"
        );
        let merged = with_detail(others(30, FOLLOWED, &[]), |detail| {
            detail.state = Some(MrState::Merged);
        });
        assert_eq!(merges(&see(&mut state, Vec::new(), vec![merged])), [30]);
    }

    #[test]
    fn a_departure_that_cannot_be_read_is_tried_for_a_day() {
        let mut state = WatchState::default();
        let see = |state: &mut WatchState, listed: Vec<Reading>, departed: Vec<Reading>, now| {
            let mut scan = Scan::through(coverage(Some(&[FOLLOWED]), &[FOLLOWED], &[]));
            scan.project = Known::Yes(listed);
            scan.departed = departed;
            scan.now = now;
            scan.run(state)
        };
        let failing = || Reading {
            mr: in_project(30, FOLLOWED),
            ..unread(30)
        };
        see(&mut state, vec![others(30, FOLLOWED, &[])], Vec::new(), NOW);
        let (_, plan) = see(&mut state, Vec::new(), vec![failing()], NOW + 1);
        assert_eq!(planned_ids(&plan), [(30, true)]);
        assert_eq!(state.watched.len(), 1);
        see(&mut state, Vec::new(), vec![failing()], NOW + DEPARTURE_MS);
        assert!(state.watched.is_empty());
    }

    #[test]
    fn a_merge_told_by_a_pin_is_not_told_again_by_the_log_of_merges() {
        let mut state = WatchState::default();
        let mine = || authored(10, &[100], None);
        let mut scan = Scan::through(coverage(None, &[], &["g/p!10"]));
        scan.mine = Known::Yes(vec![mine()]);
        scan.pinned = vec![mine()];
        scan.run(&mut state);
        let observation = Observation {
            merged: Known::Yes(vec![merged(5, 0)]),
            ..Observation::default()
        };
        state.observe(observation, &Coverage::default(), ME, NOW);

        let merged_now = with_detail(mine(), |detail| detail.state = Some(MrState::Merged));
        let mut scan = Scan::through(coverage(None, &[], &["g/p!10"]));
        scan.pinned = vec![merged_now];
        let (alerts, _) = scan.run(&mut state);
        assert_eq!(merges(&alerts), [10]);

        let mut scan = Scan::through(coverage(None, &[], &["g/p!10"]));
        scan.pinned = vec![with_detail(mine(), |detail| {
            detail.state = Some(MrState::Merged);
        })];
        let (alerts, plan) = scan.run(&mut state);
        assert_eq!((alerts, plan), (vec![], vec![]), "a merged pin is settled");
        let observation = Observation {
            merged: Known::Yes(vec![merged(5, 0), merged(10, 30)]),
            ..Observation::default()
        };
        let alerts = state.observe(observation, &Coverage::default(), ME, NOW);
        assert_eq!(alerts, []);
    }

    #[test]
    fn nothing_is_read_outside_the_coverage_or_of_a_settled_pin() {
        let mut state = WatchState::default();
        let closed = with_detail(others(41, ELSEWHERE, &[]), |detail| {
            detail.state = Some(MrState::Closed);
        });
        let merged_before = with_detail(others(42, ELSEWHERE, &[]), |detail| {
            detail.state = Some(MrState::Merged);
        });
        let mut scan = Scan::through(coverage(Some(&[FOLLOWED]), &[], &["g/p!41", "g/p!42"]));
        scan.mine = Known::Yes(vec![authored(10, &[], None)]);
        scan.pinned = vec![closed, merged_before];
        scan.reviews = Some(vec![review_in(21, ELSEWHERE, Known::No)]);
        let (alerts, plan) = scan.run(&mut state);
        assert_eq!((alerts, plan), (vec![], vec![]));
    }

    #[test]
    fn a_review_request_on_a_pin_counts_as_one_reached() {
        let mut state = WatchState::default();
        let see = |state: &mut WatchState, progress| {
            let mut scan = Scan::through(coverage(Some(&[3]), &[], &["g/p!21"]));
            let (open, reading) = review_in(21, ELSEWHERE, Known::Yes(progress));
            scan.pinned = vec![Reading {
                activity: true,
                detail: Known::Yes(open_detail(BOB, None)),
                notes: Known::Yes(Vec::new()),
                approvals: Known::Yes(Vec::new()),
                ..reading
            }];
            scan.reviews = Some(vec![(open, review_in(21, ELSEWHERE, Known::No).1)]);
            scan.run(state).0
        };
        let covered = coverage(Some(&[3]), &[], &["g/p!21"]);
        assert_eq!(see(&mut state, ReviewProgress::Awaiting), [], "history");
        assert_eq!(
            state.attention(&covered, &Gaps::default(), NOW)[0].problems,
            [Problem::ReviewAwaited]
        );
        assert_eq!(see(&mut state, ReviewProgress::Submitted), []);
        assert_eq!(state.attention(&covered, &Gaps::default(), NOW).len(), 0);
        let alerts = see(&mut state, ReviewProgress::Awaiting);
        assert_eq!(
            alerts[0].news.review_request,
            Some(ReviewRequestKind::Again)
        );
        assert!(!alerts[0].followed, "the user is asked");
    }

    /// A merge request of the user's as version 0.5.0 converted it from an older state: without
    /// its project, and with nothing known of its approvals, conflict or state.
    fn without_project() -> WatchedMr {
        serde_json::from_value(serde_json::json!({
            "mr": null,
            "sources": ["mine"],
            "notes": {"yes": [100]},
            "pipeline": {"yes": null},
            "approvals": "no",
            "conflict": "no",
            "changes_requested": "no",
            "state": "no",
            "blocking_discussions": "no",
            "present": false,
            "archived": false,
            "last_seen_ms": NOW
        }))
        .unwrap()
    }

    #[test]
    fn pinning_a_merge_request_whose_state_is_not_known_tells_no_merge() {
        let mut state = WatchState {
            authored: Known::Yes(Some(MrId(10))),
            reviews: Known::Yes(BTreeMap::new()),
            watched: [(MrId(10), without_project())].into(),
            ..WatchState::default()
        };
        let mut scan = Scan::through(coverage(None, &[], &["g/p!10"]));
        scan.pinned = vec![with_detail(authored(10, &[100], None), |detail| {
            detail.state = Some(MrState::Merged);
        })];
        let (alerts, plan) = scan.run(&mut state);
        assert_eq!(planned_ids(&plan), [(10, true)], "its state was not known");
        assert_eq!(alerts, []);
    }

    #[test]
    fn a_merge_request_without_its_project_stays_while_the_user_is_followed_everywhere() {
        let with_it = || WatchState {
            authored: Known::Yes(Some(MrId(10))),
            watched: [(MrId(10), without_project())].into(),
            ..WatchState::default()
        };
        let mut named = with_it();
        Scan::through(coverage(Some(&[3]), &[], &[])).run(&mut named);
        assert_eq!(named.watched.len(), 0, "it may be elsewhere");

        let mut state = with_it();
        Scan::through(coverage(None, &[], &[])).run(&mut state);
        assert_eq!(state.watched[&MrId(10)].sources, only_mine(), "not listed");
        let reading = with_detail(authored(10, &[100, 101], None), |detail| {
            detail.conflict = Some(true);
        });
        let alerts = see_authored(&mut state, vec![reading]);
        assert_eq!(comment_ids(&alerts), [101]);
        assert!(!alerts[0].news.conflict, "a first reading of the conflict");
        assert_eq!(state.watched[&MrId(10)].mr, Some(mr(10)), "listed again");
    }

    /// A scan of the review requests `listed`, archived projects left out, after asking about
    /// the projects of `asked`.
    fn see_reviews_without_archived(
        state: &mut WatchState,
        listed: Vec<(OpenMr, Reading)>,
        asked: &[(u64, Known<bool>)],
    ) -> Vec<Alert> {
        let (listed, readings): (Vec<OpenMr>, Vec<Reading>) = listed.into_iter().unzip();
        let archiving = Archiving::new(
            Archived::Excluded,
            &listed,
            asked
                .iter()
                .map(|(project, answer)| (ProjectId(*project), answer.clone())),
        );
        let observation = Observation {
            reviews: Known::Yes(listed),
            archiving,
            readings,
            ..Observation::default()
        };
        state.observe(observation, &Coverage::default(), ME, NOW)
    }

    fn awaited(state: &WatchState) -> Vec<u64> {
        let attention = state.attention(&Coverage::default(), &Gaps::default(), NOW);
        attention.iter().map(|item| item.mr.id.0).collect()
    }

    #[test]
    fn a_review_request_hidden_by_archiving_is_neither_lost_nor_told_again() {
        let awaiting = || review_in(20, ELSEWHERE, Known::Yes(ReviewProgress::Awaiting));
        let mut state = WatchState::default();
        see_reviews_without_archived(&mut state, vec![awaiting()], &[]);
        assert_eq!(awaited(&state), [20]);

        // Gone from the listing, and GitLab cannot tell why: kept as it stands.
        let alerts = see_reviews_without_archived(&mut state, vec![], &[(ELSEWHERE, Known::No)]);
        assert_eq!(alerts, []);
        assert_eq!(awaited(&state), [20], "last known");
        assert_eq!(
            state.archiving_to_ask(
                &Coverage::default(),
                &Observation {
                    reviews: Known::Yes(Vec::new()),
                    ..Observation::default()
                }
            ),
            [ProjectId(ELSEWHERE)].into(),
            "asked again"
        );

        // Archived: hidden, and no longer asked about.
        see_reviews_without_archived(&mut state, vec![], &[(ELSEWHERE, Known::Yes(true))]);
        assert_eq!(awaited(&state), Vec::<u64>::new());
        let empty = Observation {
            reviews: Known::Yes(Vec::new()),
            ..Observation::default()
        };
        assert_eq!(
            state.archiving_to_ask(&Coverage::default(), &empty),
            BTreeSet::new()
        );
        see_reviews_without_archived(&mut state, vec![], &[]);
        assert_eq!(awaited(&state), Vec::<u64>::new());

        // Back: history, shown again.
        let alerts = see_reviews_without_archived(&mut state, vec![awaiting()], &[]);
        assert_eq!(alerts, []);
        assert_eq!(awaited(&state), [20]);

        // Reviewed, then asked again while hidden: history too.
        let submitted = review_in(20, ELSEWHERE, Known::Yes(ReviewProgress::Submitted));
        see_reviews_without_archived(&mut state, vec![submitted], &[]);
        assert_eq!(awaited(&state), Vec::<u64>::new());
        see_reviews_without_archived(&mut state, vec![], &[(ELSEWHERE, Known::Yes(true))]);
        let alerts = see_reviews_without_archived(&mut state, vec![awaiting()], &[]);
        assert_eq!(alerts, [], "asked again while hidden");
        assert_eq!(awaited(&state), [20]);

        // Hidden again, then active but withdrawn meanwhile: asking again is news.
        see_reviews_without_archived(&mut state, vec![], &[(ELSEWHERE, Known::Yes(true))]);
        see_reviews_without_archived(&mut state, vec![], &[(ELSEWHERE, Known::Yes(false))]);
        assert_eq!(awaited(&state), Vec::<u64>::new());
        let alerts = see_reviews_without_archived(&mut state, vec![awaiting()], &[]);
        assert_eq!(alerts.len(), 1);
        assert_eq!(
            alerts[0].news.review_request,
            Some(ReviewRequestKind::First)
        );
    }

    #[test]
    fn including_archived_projects_again_makes_only_what_they_hid_history() {
        let awaiting = |id| review_in(id, ELSEWHERE, Known::Yes(ReviewProgress::Awaiting));
        let mut state = WatchState::default();
        see_reviews_without_archived(&mut state, vec![], &[]);
        let included = Coverage {
            archived: Archived::Included,
            ..Coverage::default()
        };
        let reveal = state.reveal(&included);
        assert!(reveal.reviews && !reveal.authored && !reveal.merged);
        assert_eq!(state.reveal(&Coverage::default()), Reveal::default());

        // Kept by GitLab now: 20, asked long ago in an archived project, beside 21, asked since
        // in an active one.
        let (listed, readings) = [awaiting(20), awaiting(21)].into_iter().unzip();
        let observation = Observation {
            reviews: Known::Yes(listed),
            readings,
            archiving: Archiving::default().with_revealed([MrId(20)].into()),
            ..Observation::default()
        };
        let alerts = state.observe(observation, &included, ME, NOW);
        let told: Vec<u64> = alerts.iter().map(|alert| alert.mr.id.0).collect();
        assert_eq!(told, [21]);
        assert_eq!(awaited(&state), [20, 21]);
        assert_eq!(state.reveal(&included), Reveal::default(), "compared once");

        let alerts = see_reviews(&mut state, vec![awaiting(20), awaiting(21), awaiting(22)]);
        assert_eq!(alerts.len(), 1, "then news again");
    }
}
