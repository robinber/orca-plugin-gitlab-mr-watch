//! One scan: read GitLab, record what is new, deliver it.
//!
//! News is recorded together with the alerts it causes, in one atomic write, before anything is
//! sent. An alert leaves the outbox only once Orca accepted it, so a crash or a refusal delays it
//! and the request id of the attempt keeps a retry from delivering it twice. An attempt that can
//! no longer be repeated as it was, because its bot or the wording changed, is looked up first.
//! An alert whose project may have been archived waits until a scan can tell.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use uuid::Uuid;

use crate::archiving::Archiving;
use crate::domain::{BotId, Host, Label, MergedMr, MrId, OpenMr, ProjectId, ProjectPath, UserId};
use crate::gitlab::{GitLab, GitLabError};
use crate::message;
use crate::orca::{Bot, Handoff, Orca, OrcaError};
use crate::process::Cancel;
use crate::report::{
    AlertReport, AttentionReport, Delivery, MessageReport, Recipient, ScanReport, Status, describe,
};
use crate::scope::{Archived, Coverage, Scope};
use crate::store::{self, ScanLock, Store, StoreError};
use crate::watch::{
    ATTENTION_LIMIT, Alert, Known, Observation, PendingAlert, Planned, Reading, WatchState,
};

/// Merge requests read at the same time.
const PARALLEL_READS: usize = 4;

#[derive(Debug, thiserror::Error)]
pub(crate) enum ScanError {
    #[error("cannot tell which GitLab account is signed in")]
    Identity(#[source] GitLabError),
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("the scan was cancelled; nothing was recorded")]
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Mode {
    Live,
    /// Reads everything, writes and sends nothing.
    DryRun,
}

pub(crate) struct Scan<'a, G, O> {
    pub(crate) gitlab: &'a G,
    pub(crate) orca: &'a O,
    pub(crate) host: &'a Host,
    pub(crate) scope: &'a Scope,
    pub(crate) state_dir: &'a Path,
    pub(crate) bot: Option<&'a BotId>,
    pub(crate) mode: Mode,
    pub(crate) now_ms: u64,
    pub(crate) cancel: &'a Cancel,
}

impl<G: GitLab, O: Orca> Scan<'_, G, O> {
    pub(crate) fn run(&self) -> Result<ScanReport, ScanError> {
        let lock = match self.mode {
            Mode::DryRun => None,
            Mode::Live => match store::lock(self.state_dir)? {
                Some(lock) => Some(lock),
                None => return Ok(self.busy()),
            },
        };
        let me = self.gitlab.current_user().map_err(ScanError::Identity)?;
        let store = Store::new(self.state_dir, self.host, &me);
        let mut state = store.load(self.host)?.unwrap_or_default();

        let mut errors = Vec::new();
        let coverage = self.resolve(&mut state, &mut errors);
        let observation = self.read(me.id, &state, &coverage, &mut errors);
        // A cancelled scan read only part of GitLab, and its caller no longer wants the rest.
        if self.cancel.is_triggered() {
            return Err(ScanError::Cancelled);
        }
        let counts = state.counts(&coverage, &observation, me.id);
        let gaps = state.gaps(&observation);
        let unsure = state.unsure_alerts(&observation.archiving);
        let baseline = state.is_first_reading(&observation);
        for alert in state.observe(observation, &coverage, me.id, self.now_ms) {
            state.enqueue(alert);
        }
        let attention = state.attention(&coverage, &gaps, self.now_ms);
        let attention_total = attention.len();
        let attention = attention
            .into_iter()
            .take(ATTENTION_LIMIT)
            .map(|attention| AttentionReport {
                reference: attention.mr.label(),
                url: attention.mr.address(self.host),
                problems: attention
                    .problems
                    .into_iter()
                    .map(message::problem)
                    .collect(),
                stale: attention.stale,
            })
            .collect();

        let recipient = self.recipient(&state, &mut errors);
        let alerts = match &lock {
            None => state
                .outbox
                .iter()
                .map(|one| self.preview(one, &unsure))
                .collect(),
            Some(lock) => {
                let store = Saver { store, lock };
                store.save(&state)?;
                self.deliver(&store, &mut state, &recipient, &unsure, &mut errors)?
            }
        };
        let pending = state.outbox.len();
        let complete = errors.is_empty() && (pending == 0 || self.mode == Mode::DryRun);
        Ok(ScanReport {
            status: if complete {
                Status::Ok
            } else {
                Status::Partial
            },
            dry_run: self.mode == Mode::DryRun,
            host: self.host.as_str().to_owned(),
            finished_at: self.now_ms,
            user: Some(me.username),
            baseline,
            authored: counts.authored,
            reviews: counts.reviews,
            followed: counts.followed,
            alerts,
            attention,
            attention_total,
            pending,
            recipient,
            errors,
        })
    }

    fn busy(&self) -> ScanReport {
        self.empty_report(Status::Busy, vec!["un autre scan est en cours".to_owned()])
    }

    /// The report of a scan that recorded nothing.
    pub(crate) fn empty_report(&self, status: Status, errors: Vec<String>) -> ScanReport {
        ScanReport {
            status,
            dry_run: self.mode == Mode::DryRun,
            host: self.host.as_str().to_owned(),
            finished_at: self.now_ms,
            user: None,
            baseline: false,
            authored: 0,
            reviews: 0,
            followed: 0,
            alerts: Vec::new(),
            attention: Vec::new(),
            attention_total: 0,
            pending: 0,
            recipient: self
                .bot
                .map_or(Recipient::NotSelected, |id| Recipient::Unchecked {
                    id: id.clone(),
                }),
            errors,
        }
    }

    /// Asks GitLab the id of each project path named for the first time. One it cannot tell is
    /// left out of this scan, and asked again by the next.
    fn resolve(&self, state: &mut WatchState, errors: &mut Vec<String>) -> Coverage {
        let named = &self.scope.projects;
        let paths = &mut state.targets.paths;
        paths.retain(|path, _| named.iter().any(|project| project.path == *path));
        let unknown: Vec<&ProjectPath> = named
            .iter()
            .map(|project| &project.path)
            .filter(|path| !paths.contains_key(*path))
            .collect();
        let ids = in_parallel(&unknown, |path| self.gitlab.project_id(path));
        for (path, id) in unknown.into_iter().zip(ids) {
            if let Known::Yes(id) = keep(id, &format!("dépôt {path}"), errors) {
                paths.insert(path.clone(), id);
            }
        }
        Coverage::new(self.scope, paths)
    }

    /// Reads all it can; each reading that fails is missing from the result and listed in `errors`.
    fn read(
        &self,
        me: UserId,
        state: &WatchState,
        coverage: &Coverage,
        errors: &mut Vec<String>,
    ) -> Observation {
        let archived = coverage.archived;
        let reveal = state.reveal(coverage);
        let mut revealed = BTreeSet::new();
        let what = "tes merge requests ouvertes";
        let authored = keep(self.gitlab.authored_open(me, archived), what, errors);
        let without = reveal
            .authored
            .then_some(|| self.gitlab.authored_open(me, Archived::Excluded));
        let authored = compare(authored, without, what, &mut revealed, errors);
        let what = "tes demandes de review";
        let reviews = keep(
            self.gitlab.review_requested_open(me, archived),
            what,
            errors,
        );
        let without = reveal
            .reviews
            .then_some(|| self.gitlab.review_requested_open(me, Archived::Excluded));
        let reviews = compare(reviews, without, what, &mut revealed, errors);
        let mut observation = Observation {
            authored,
            reviews,
            ..Observation::default()
        };
        let read = in_parallel(&coverage.pins, |pin| self.gitlab.pinned(pin));
        observation.pins = coverage
            .pins
            .iter()
            .zip(read)
            .map(|(pin, read)| {
                (
                    pin.clone(),
                    keep(read, &format!("MR épinglée {pin}"), errors),
                )
            })
            .collect();
        let archiving = self.ask_archiving(state, coverage, &observation, errors);
        observation.projects = self.read_projects(state, coverage, &archiving, errors);
        // After the open ones, so a merge request that merges meanwhile is in one listing at least.
        let what = "tes merge requests fusionnées";
        let merged = keep(self.read_merged(me, state, archived), what, errors);
        let without = reveal
            .merged
            .then_some(|| self.read_merged(me, state, Archived::Excluded));
        observation.merged = compare(merged, without, what, &mut revealed, errors);
        observation.archiving = archiving.with_revealed(revealed);
        let plan = state.plan(coverage, &observation, me);
        observation.readings = self.read_planned(&plan, errors);
        observation
    }

    /// Asks GitLab, once per project, what the listings across projects could not tell.
    fn ask_archiving(
        &self,
        state: &WatchState,
        coverage: &Coverage,
        observation: &Observation,
        errors: &mut Vec<String>,
    ) -> Archiving {
        let asked: Vec<ProjectId> = state
            .archiving_to_ask(coverage, observation)
            .into_iter()
            .collect();
        let answers = in_parallel(&asked, |project| self.gitlab.project_archived(*project));
        let answers: Vec<(ProjectId, Known<bool>)> = asked
            .into_iter()
            .zip(answers)
            .map(|(project, answer)| {
                let what = format!("archivage du projet {project}");
                (project, keep(answer, &what, errors))
            })
            .collect();
        let listed = [&observation.authored, &observation.reviews]
            .into_iter()
            .filter_map(|listing| match listing {
                Known::Yes(listed) => Some(listed),
                Known::No => None,
            })
            .flatten();
        Archiving::new(coverage.archived, listed, answers)
    }

    /// Lists the projects followed for everyone, but those `archiving` holds back. One whose
    /// archiving could not be asked is not listed, as if its listing failed.
    fn read_projects(
        &self,
        state: &WatchState,
        coverage: &Coverage,
        archiving: &Archiving,
        errors: &mut Vec<String>,
    ) -> BTreeMap<ProjectId, Known<Vec<OpenMr>>> {
        let everyone: Vec<(&ProjectPath, ProjectId, Option<&Label>)> = state
            .targets
            .paths
            .iter()
            .filter_map(|(path, id)| Some((path, *id, coverage.everyone.get(id)?.as_ref())))
            .filter(|(_, id, _)| !archiving.holds_back(*id))
            .collect();
        let listed = in_parallel(&everyone, |(_, id, label)| {
            self.gitlab.project_open(*id, *label)
        });
        everyone
            .iter()
            .zip(listed)
            .map(|((path, id, _), listed)| {
                (
                    *id,
                    keep(listed, &format!("merge requests de {path}"), errors),
                )
            })
            .collect()
    }

    fn read_merged(
        &self,
        me: UserId,
        state: &WatchState,
        archived: Archived,
    ) -> Result<Vec<MergedMr>, GitLabError> {
        match &state.merges {
            Known::Yes(log) => self
                .gitlab
                .merged_updated_from(me, log.listed_from(), archived),
            Known::No => self.gitlab.merged_updated_last(me, archived),
        }
    }

    /// Reads what `plan` asks, in parallel; the reviewers alone for a review request.
    fn read_planned(&self, plan: &[Planned], errors: &mut Vec<String>) -> Vec<Reading> {
        let read = in_parallel(plan, |planned| {
            let mr = &planned.mr;
            let activity = planned.activity.then(|| {
                let detail = match &planned.detail {
                    Some(detail) => Ok(detail.clone()),
                    None => self.gitlab.detail(mr),
                };
                (detail, self.gitlab.notes(mr), self.gitlab.approvals(mr))
            });
            (activity, self.gitlab.reviewers(mr))
        });
        plan.iter()
            .zip(read)
            .map(|(planned, (activity, reviewers))| {
                let label = planned.mr.label();
                let mut reading = Reading {
                    mr: planned.mr.clone(),
                    author: planned.author,
                    activity: planned.activity,
                    detail: Known::No,
                    notes: Known::No,
                    approvals: Known::No,
                    reviewers: Known::No,
                };
                if let Some((detail, notes, approvals)) = activity {
                    reading.detail = keep(detail, &format!("état de {label}"), errors);
                    reading.notes = keep(notes, &format!("commentaires de {label}"), errors);
                    reading.approvals =
                        keep(approvals, &format!("approbations de {label}"), errors);
                    reading.reviewers = keep(reviewers, &format!("reviewers de {label}"), errors);
                } else {
                    reading.reviewers = keep(reviewers, &format!("review de {label}"), errors);
                }
                reading
            })
            .collect()
    }

    fn recipient(&self, state: &WatchState, errors: &mut Vec<String>) -> Recipient {
        let Some(id) = self.bot else {
            return Recipient::NotSelected;
        };
        if state.outbox.is_empty() {
            return Recipient::Unchecked { id: id.clone() };
        }
        match self.orca.bots() {
            Ok(bots) => find_recipient(id, bots),
            Err(error) => {
                errors.push(format!("liste des bots : {}", describe(&error)));
                Recipient::Unchecked { id: id.clone() }
            }
        }
    }

    /// Sends the outbox in order. An alert that cannot be sent stays, and the others still go;
    /// those `unsure` names wait for a scan that can tell whether their project is archived.
    fn deliver(
        &self,
        store: &Saver<'_>,
        state: &mut WatchState,
        recipient: &Recipient,
        unsure: &BTreeSet<MrId>,
        errors: &mut Vec<String>,
    ) -> Result<Vec<AlertReport>, StoreError> {
        let mut reports = Vec::new();
        let mut kept = 0;
        while let Some(pending) = state.outbox.get_mut(kept) {
            let alert = pending.alert.clone();
            let step = match recipient {
                Recipient::Available { id, .. }
                    if !self.cancel.is_triggered() && !unsure.contains(&alert.mr.id) =>
                {
                    self.next_step(pending, id)
                }
                _ => Ok(Step::Wait),
            };
            let sent = match step {
                Ok(Step::Wait) => Ok(false),
                Ok(Step::Forget) => Ok(true),
                Ok(Step::Send(mail)) => {
                    pending.attempt = Some(mail.clone());
                    // Saved first: after a crash, the retry must reuse this request id.
                    store.save(state)?;
                    self.orca.hand_off(&mail).map(|()| true)
                }
                Err(error) => Err(error),
            };
            let delivery = match sent {
                Ok(true) => {
                    state.outbox.remove(kept);
                    store.save(state)?;
                    Delivery::Sent
                }
                Ok(false) => Delivery::Pending,
                Err(error) => {
                    let what = alert.mr.label();
                    errors.push(format!("envoi de {what} : {}", describe(&error)));
                    if error.spends_request_id()
                        && let Some(pending) = state.outbox.get_mut(kept)
                    {
                        pending.attempt = None;
                        store.save(state)?;
                    }
                    Delivery::Pending
                }
            };
            if delivery == Delivery::Pending {
                kept += 1;
            }
            reports.push(self.alert_report(&alert, delivery, None));
        }
        Ok(reports)
    }

    /// What to do with a waiting alert now that `bot` can receive it.
    fn next_step(&self, pending: &PendingAlert, bot: &BotId) -> Result<Step, OrcaError> {
        let mail = self.compose(&pending.alert, bot);
        Ok(match &pending.attempt {
            Some(attempt) if attempt.says_the_same(&mail) => Step::Send(attempt.clone()),
            Some(attempt) if self.orca.has_landed(attempt.request_id)? => Step::Forget,
            _ => Step::Send(mail),
        })
    }

    fn compose(&self, alert: &Alert, bot: &BotId) -> Handoff {
        Handoff {
            request_id: Uuid::new_v4(),
            bot: bot.clone(),
            subject: message::subject(alert),
            body: message::body(alert, self.host),
        }
    }

    /// What a live scan would send; an alert it would keep waiting is shown as such.
    fn preview(&self, pending: &PendingAlert, unsure: &BTreeSet<MrId>) -> AlertReport {
        if unsure.contains(&pending.alert.mr.id) {
            return self.alert_report(&pending.alert, Delivery::Pending, None);
        }
        let message = MessageReport {
            subject: message::subject(&pending.alert),
            body: message::body(&pending.alert, self.host),
        };
        self.alert_report(&pending.alert, Delivery::DryRun, Some(message))
    }

    fn alert_report(
        &self,
        alert: &Alert,
        delivery: Delivery,
        message: Option<MessageReport>,
    ) -> AlertReport {
        AlertReport {
            reference: alert.mr.label(),
            url: alert.mr.address(self.host),
            headlines: message::headlines(alert),
            delivery,
            message,
        }
    }
}

enum Step {
    Wait,
    Send(Handoff),
    /// Orca already carried it out.
    Forget,
}

struct Saver<'a> {
    store: Store,
    lock: &'a ScanLock,
}

impl Saver<'_> {
    fn save(&self, state: &WatchState) -> Result<(), StoreError> {
        self.store.save(self.lock, state)
    }
}

fn find_recipient(id: &BotId, bots: Vec<Bot>) -> Recipient {
    match bots.into_iter().find(|bot| bot.id == *id) {
        None => Recipient::Missing { id: id.clone() },
        Some(Bot {
            id,
            name,
            paused: true,
        }) => Recipient::Paused { id, name },
        Some(Bot { id, name, .. }) => Recipient::Available { id, name },
    }
}

/// Lists a failed reading in `errors` instead of stopping the scan.
fn keep<T>(result: Result<T, GitLabError>, what: &str, errors: &mut Vec<String>) -> Known<T> {
    match result {
        Ok(value) => Known::Yes(value),
        Err(error) => {
            errors.push(format!("{what} : {}", describe(&error)));
            Known::No
        }
    }
}

/// A merge request in a listing.
trait Listed {
    fn mr_id(&self) -> MrId;
}

impl Listed for OpenMr {
    fn mr_id(&self) -> MrId {
        self.mr.id
    }
}

impl Listed for MergedMr {
    fn mr_id(&self) -> MrId {
        self.mr.id
    }
}

/// Lists again `without` archived projects, when given: what `listed`, which includes them again,
/// holds beyond that was hidden, and goes to `revealed`. Without that second listing, `listed`
/// tells nothing either, so the next scan compares again rather than take what was hidden for
/// news. `what` names the listing.
fn compare<T: Listed>(
    listed: Known<Vec<T>>,
    without: Option<impl FnOnce() -> Result<Vec<T>, GitLabError>>,
    what: &str,
    revealed: &mut BTreeSet<MrId>,
    errors: &mut Vec<String>,
) -> Known<Vec<T>> {
    let Some(without) = without else {
        return listed;
    };
    let Known::Yes(listed) = listed else {
        return Known::No;
    };
    let what = format!("{what}, sans les dépôts archivés");
    let Known::Yes(without) = keep(without(), &what, errors) else {
        return Known::No;
    };
    let kept: BTreeSet<MrId> = without.iter().map(Listed::mr_id).collect();
    revealed.extend(
        listed
            .iter()
            .map(Listed::mr_id)
            .filter(|id| !kept.contains(id)),
    );
    Known::Yes(listed)
}

/// Maps `items` on a few threads, keeping their order.
fn in_parallel<T: Sync, R: Send>(items: &[T], work: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let mut results: Vec<(usize, R)> = thread::scope(|scope| {
        let workers: Vec<_> = (0..PARALLEL_READS.min(items.len()))
            .map(|_| {
                scope.spawn(|| {
                    let mut done = Vec::new();
                    loop {
                        let index = next.fetch_add(1, Ordering::Relaxed);
                        let Some(item) = items.get(index) else {
                            return done;
                        };
                        done.push((index, work(item)));
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .flat_map(|worker| {
                worker
                    .join()
                    .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
            })
            .collect()
    });
    results.sort_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests;
