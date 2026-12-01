//! One scan: read GitLab, record what is new, deliver it.
//!
//! News is recorded together with the alerts it causes, in one atomic write, before anything is
//! sent. An alert leaves the outbox only once Orca accepted it, so a crash or a refusal delays it
//! and the request id of the attempt keeps a retry from delivering it twice. An attempt that can
//! no longer be repeated as it was, because its bot or the wording changed, is looked up first.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use uuid::Uuid;

use crate::domain::{BotId, Host, MergedMr, MrRef, OpenMr, UserId};
use crate::gitlab::{GitLab, GitLabError};
use crate::message;
use crate::orca::{Bot, Handoff, Orca, OrcaError};
use crate::process::Cancel;
use crate::report::{
    AlertReport, Delivery, MessageReport, Recipient, ScanReport, Status, describe,
};
use crate::store::{self, ScanLock, Store, StoreError};
use crate::watch::{
    Alert, AuthoredMr, Known, Observation, PendingAlert, ReviewRequest, WatchState,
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
        let observation = self.read(me.id, &state, &mut errors);
        // A cancelled scan read only part of GitLab, and its caller no longer wants the rest.
        if self.cancel.is_triggered() {
            return Err(ScanError::Cancelled);
        }
        let authored = count(&observation.authored);
        let reviews = count(&observation.reviews);
        let baseline = !(state.authored.is_known() && state.reviews.is_known());
        for alert in state.observe(observation, me.id, self.now_ms) {
            state.enqueue(alert);
        }

        let recipient = self.recipient(&state, &mut errors);
        let alerts = match &lock {
            None => state.outbox.iter().map(|one| self.preview(one)).collect(),
            Some(lock) => {
                let store = Saver { store, lock };
                store.save(&state)?;
                self.deliver(&store, &mut state, &recipient, &mut errors)?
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
            authored,
            reviews,
            alerts,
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
            alerts: Vec::new(),
            pending: 0,
            recipient: self
                .bot
                .map_or(Recipient::NotSelected, |id| Recipient::Unchecked {
                    id: id.clone(),
                }),
            errors,
        }
    }

    /// Reads all it can; each reading that fails is missing from the result and listed in `errors`.
    fn read(&self, me: UserId, state: &WatchState, errors: &mut Vec<String>) -> Observation {
        let authored = keep(
            self.gitlab.authored_open(me),
            "tes merge requests ouvertes",
            errors,
        );
        let reviews = keep(
            self.gitlab.review_requested_open(me),
            "tes demandes de review",
            errors,
        );
        // After the open ones, so a merge request that merges meanwhile is in one listing at least.
        let merged = keep(
            self.read_merged(me, state),
            "tes merge requests fusionnées",
            errors,
        );
        let merged_to_read = match &merged {
            Known::Yes(listed) => state.merged_to_read(listed),
            Known::No => state.merged_to_read(&[]),
        };
        Observation {
            authored: authored.map(|listed| {
                let listed: Vec<MrRef> = listed.into_iter().map(|open| open.mr).collect();
                self.read_authored(&listed, errors)
            }),
            last_readings: self.read_authored(&merged_to_read, errors),
            merged,
            reviews: reviews.map(|mut listed| {
                // A review the user asked of themselves is on a merge request already watched.
                listed.retain(|open| open.author != me);
                self.read_reviews(&listed, me, errors)
            }),
        }
    }

    fn read_merged(&self, me: UserId, state: &WatchState) -> Result<Vec<MergedMr>, GitLabError> {
        match &state.merges {
            Known::Yes(log) => self.gitlab.merged_updated_from(me, log.listed_from()),
            Known::No => self.gitlab.merged_updated_last(me),
        }
    }

    fn read_authored(&self, mrs: &[MrRef], errors: &mut Vec<String>) -> Vec<AuthoredMr> {
        let read = in_parallel(mrs, |mr| {
            (
                self.gitlab.notes(mr),
                self.gitlab.head_pipeline(mr),
                self.gitlab.approvals(mr),
            )
        });
        mrs.iter()
            .zip(read)
            .map(|(mr, (notes, pipeline, approvals))| {
                let label = mr.label();
                AuthoredMr {
                    notes: keep(notes, &format!("commentaires de {label}"), errors),
                    pipeline: keep(pipeline, &format!("pipeline de {label}"), errors),
                    approvals: keep(approvals, &format!("approbations de {label}"), errors),
                    mr: mr.clone(),
                }
            })
            .collect()
    }

    fn read_reviews(
        &self,
        listed: &[OpenMr],
        me: UserId,
        errors: &mut Vec<String>,
    ) -> Vec<ReviewRequest> {
        let read = in_parallel(listed, |open| self.gitlab.review_progress(&open.mr, me));
        listed
            .iter()
            .zip(read)
            .map(|(open, progress)| {
                let what = format!("review de {}", open.mr.label());
                ReviewRequest {
                    open: open.clone(),
                    progress: match keep(progress, &what, errors) {
                        Known::Yes(Some(progress)) => Known::Yes(progress),
                        Known::Yes(None) | Known::No => Known::No,
                    },
                }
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

    /// Sends the outbox in order. An alert that cannot be sent stays, and the others still go.
    fn deliver(
        &self,
        store: &Saver<'_>,
        state: &mut WatchState,
        recipient: &Recipient,
        errors: &mut Vec<String>,
    ) -> Result<Vec<AlertReport>, StoreError> {
        let mut reports = Vec::new();
        let mut kept = 0;
        while let Some(pending) = state.outbox.get_mut(kept) {
            let alert = pending.alert.clone();
            let step = match recipient {
                Recipient::Available { id, .. } if !self.cancel.is_triggered() => {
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

    fn preview(&self, pending: &PendingAlert) -> AlertReport {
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

fn count<T>(listed: &Known<Vec<T>>) -> usize {
    match listed {
        Known::Yes(listed) => listed.len(),
        Known::No => 0,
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
