//! Tells the merges that happened since the watch began from those of the past.
//!
//! Merged merge requests stay listed forever, and any later activity brings them back. A merge is
//! news by its date, which never changes, and once.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::domain::{MergedMr, MrId, MrRef, ProjectId};
use crate::timestamp::Timestamp;

/// How far back each listing goes before the latest merge known. GitLab marks a merge request as
/// merged shortly before it dates the merge, and a replica may show it late.
const OVERLAP: Duration = Duration::from_hours(1);
/// How long the last reading of a merged merge request is tried again.
const LAST_READING_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MergeLog {
    /// No merge up to this moment is news.
    since: Timestamp,
    latest: Timestamp,
    /// When each merge that the next listing may hold again happened.
    known: BTreeMap<MrId, Timestamp>,
    /// Merged, with comments, approvals or a pipeline still to be read a last time.
    unread: Vec<Unread>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Unread {
    mr: MrRef,
    noticed_ms: u64,
}

impl MergeLog {
    /// Takes the merged merge requests updated last, and so every merge of the past, as history.
    pub(crate) fn starting_after(updated_last: &[MergedMr]) -> Self {
        let since = updated_last
            .iter()
            .map(|merged| merged.updated_at.max(merged.merged_at.unwrap_or_default()))
            .max()
            .unwrap_or_default();
        Self {
            since,
            latest: since,
            known: updated_last
                .iter()
                .map(|merged| (merged.mr.id, since))
                .collect(),
            unread: Vec::new(),
        }
    }

    /// The listing of merge requests updated from this moment holds every merge not known yet.
    pub(crate) fn listed_from(&self) -> Timestamp {
        self.latest.earlier(OVERLAP)
    }

    /// The merge requests to read a last time, given those just listed.
    pub(crate) fn to_read(&self, listed: &[MergedMr]) -> Vec<MrRef> {
        let unread = self.unread.iter().map(|unread| unread.mr.clone());
        let fresh = listed
            .iter()
            .filter(|merged| self.date_if_new(merged).is_some())
            .map(|merged| merged.mr.clone());
        let by_id: BTreeMap<MrId, MrRef> = unread.chain(fresh).map(|mr| (mr.id, mr)).collect();
        by_id.into_values().collect()
    }

    /// Records the merges just listed and returns the new ones.
    pub(crate) fn record(&mut self, listed: Vec<MergedMr>, now_ms: u64) -> Vec<MrRef> {
        let mut fresh: BTreeMap<MrId, (MrRef, Timestamp)> = BTreeMap::new();
        for merged in listed {
            if let Some(merged_at) = self.date_if_new(&merged) {
                fresh.insert(merged.mr.id, (merged.mr, merged_at));
            }
        }
        for (id, (mr, merged_at)) in &fresh {
            self.latest = self.latest.max(*merged_at);
            self.known.insert(*id, *merged_at);
            self.unread.push(Unread {
                mr: mr.clone(),
                noticed_ms: now_ms,
            });
        }
        let oldest = self.oldest_news();
        self.known.retain(|_, merged_at| *merged_at >= oldest);
        fresh.into_values().map(|(mr, _)| mr).collect()
    }

    /// Ends the last reading of a merge request that could be read whole.
    pub(crate) fn finish(&mut self, id: MrId) {
        self.unread.retain(|unread| unread.mr.id != id);
    }

    /// Gives up the last readings that failed for too long, as of a project that is gone.
    pub(crate) fn give_up_late_readings(&mut self, now_ms: u64) {
        self.unread
            .retain(|unread| now_ms.saturating_sub(unread.noticed_ms) < LAST_READING_MS);
    }

    /// Gives up the last readings of the merge requests of projects `hidden` names, as archived
    /// ones left out: what they would tell is not news to anyone.
    pub(crate) fn abandon(&mut self, hidden: impl Fn(ProjectId) -> bool) {
        self.unread.retain(|unread| !hidden(unread.mr.project_id));
    }

    /// A merge not dated yet is left to a later listing.
    fn date_if_new(&self, merged: &MergedMr) -> Option<Timestamp> {
        merged.merged_at.filter(|merged_at| {
            *merged_at > self.oldest_news() && !self.known.contains_key(&merged.mr.id)
        })
    }

    /// Merges up to this moment are history, or old enough to have been listed already.
    fn oldest_news(&self) -> Timestamp {
        self.since.max(self.latest.earlier(OVERLAP))
    }
}

#[cfg(test)]
mod tests {
    use crate::domain::{MrIid, ProjectId};

    use super::*;

    fn at(minute: u64) -> Timestamp {
        format!("2001-09-09T{:02}:{:02}:00Z", minute / 60, minute % 60)
            .parse()
            .unwrap()
    }

    /// Merged at one minute of the day and updated at another.
    fn merged(id: u64, merged_at: u64, updated_at: u64) -> MergedMr {
        MergedMr {
            mr: MrRef {
                id: MrId(id),
                iid: MrIid(id),
                project_id: ProjectId(3),
                link: None,
            },
            merged_at: Some(at(merged_at)),
            updated_at: at(updated_at),
        }
    }

    fn ids(mrs: &[MrRef]) -> Vec<u64> {
        mrs.iter().map(|mr| mr.id.0).collect()
    }

    fn record(log: &mut MergeLog, listed: Vec<MergedMr>) -> Vec<u64> {
        let expected = log.to_read(&listed);
        let fresh = log.record(listed, 0);
        assert_eq!(ids(&expected), ids(&fresh), "each new merge is read");
        for mr in &fresh {
            log.finish(mr.id);
        }
        ids(&fresh)
    }

    #[test]
    fn the_past_is_not_news_whatever_updates_it() {
        let mut log = MergeLog::starting_after(&[merged(5, 300, 400), merged(6, 390, 395)]);
        assert_eq!(log.listed_from(), at(340));
        // The last one was too old for the first listing to hold it.
        let updated = vec![merged(5, 300, 500), merged(6, 390, 500), merged(2, 10, 500)];
        assert_eq!(record(&mut log, updated), Vec::<u64>::new());
    }

    #[test]
    fn a_merge_is_news_once() {
        let mut log = MergeLog::starting_after(&[merged(5, 400, 400)]);
        let listed = || {
            vec![
                merged(5, 400, 400),
                merged(8, 410, 411),
                merged(8, 410, 411),
            ]
        };
        assert_eq!(record(&mut log, listed()), [8], "listed on two pages");
        assert_eq!(record(&mut log, listed()), Vec::<u64>::new());
        assert_eq!(record(&mut log, vec![merged(9, 900, 900)]), [9]);
        assert_eq!(log.known.len(), 1, "only what the overlap may list again");
        let updated = vec![merged(8, 410, 950), merged(9, 900, 950)];
        assert_eq!(record(&mut log, updated), Vec::<u64>::new());
    }

    #[test]
    fn a_merge_shown_late_is_still_news() {
        let mut log = MergeLog::starting_after(&[]);
        assert_eq!(record(&mut log, vec![merged(9, 900, 900)]), [9]);
        assert_eq!(log.listed_from(), at(840));
        let late = vec![merged(8, 870, 870), merged(9, 900, 900)];
        assert_eq!(record(&mut log, late), [8]);
    }

    #[test]
    fn a_merge_not_dated_yet_is_news_once_it_is() {
        let undated = MergedMr {
            merged_at: None,
            ..merged(8, 410, 410)
        };
        let mut log = MergeLog::starting_after(&[]);
        assert_eq!(record(&mut log, vec![undated]), Vec::<u64>::new());
        assert_eq!(record(&mut log, vec![merged(8, 410, 410)]), [8]);
    }

    #[test]
    fn a_merge_dated_after_the_first_listing_is_not_news() {
        let undated = MergedMr {
            merged_at: None,
            ..merged(8, 410, 410)
        };
        let dated = || vec![merged(8, 411, 410)];
        let mut log = MergeLog::starting_after(&[undated, merged(7, 400, 409)]);
        assert_eq!(record(&mut log, dated()), Vec::<u64>::new());
        assert_eq!(record(&mut log, dated()), Vec::<u64>::new());

        let mut log = MergeLog::starting_after(&dated());
        assert_eq!(record(&mut log, dated()), Vec::<u64>::new());
    }

    #[test]
    fn the_last_readings_of_hidden_projects_are_given_up_and_the_others_kept() {
        let mut log = MergeLog::starting_after(&[]);
        let mut elsewhere = merged(9, 420, 420);
        elsewhere.mr.project_id = ProjectId(4);
        log.record(vec![merged(8, 410, 410), elsewhere], 1_000);
        log.abandon(|project| project == ProjectId(4));
        assert_eq!(ids(&log.to_read(&[])), [8]);
        log.abandon(|_| false);
        assert_eq!(ids(&log.to_read(&[])), [8]);
    }

    #[test]
    fn a_last_reading_is_tried_again_for_a_day() {
        let mut log = MergeLog::starting_after(&[]);
        log.record(vec![merged(8, 410, 410), merged(9, 420, 420)], 1_000);
        log.finish(MrId(9));
        assert_eq!(ids(&log.to_read(&[])), [8]);
        log.give_up_late_readings(1_000 + LAST_READING_MS - 1);
        assert_eq!(ids(&log.to_read(&[merged(8, 410, 430)])), [8]);
        log.give_up_late_readings(1_000 + LAST_READING_MS);
        assert_eq!(log.to_read(&[]), []);
    }
}
