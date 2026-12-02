//! Scans against an in-memory GitLab and Orca, with a real state folder.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use crate::domain::{
    Approval, MrDetail, MrId, MrIid, MrLink, MrRef, MrState, Note, NoteId, OpenMr, Pin, PinnedMr,
    Pipeline, PipelineId, ReviewProgress, Reviewer, User,
};
use crate::orca::OrcaError;
use crate::timestamp::Timestamp;

use super::*;

const BOT_A: &str = "bot-a";
const BOT_B: &str = "bot-b";

type FakeMr = (OpenMr, Vec<Note>, Option<Pipeline>);

#[derive(Default)]
struct FakeGitLab {
    authored: Vec<FakeMr>,
    reviews: Vec<(OpenMr, ReviewProgress)>,
    merged: Vec<MergedMr>,
    approvals: BTreeMap<u64, Vec<Approval>>,
    /// What can still be read of merge requests that are not open.
    past: Vec<FakeMr>,
    /// Open merge requests of other people, listed by their project.
    others: Vec<FakeMr>,
    /// Project ids by path.
    projects: BTreeMap<&'static str, u64>,
    /// Merge requests merged through [`FakeGitLab::merge`].
    merged_ids: BTreeSet<u64>,
    /// Merge requests GitLab says cannot merge because of a conflict.
    conflicts: BTreeSet<u64>,
    /// Merge requests whose unresolved discussions block the merge.
    blocking: BTreeSet<u64>,
    /// Archived projects, which the listings across projects leave out when asked to.
    archived: BTreeSet<u64>,
    /// Requests that fail: `user`, `authored`, `reviews`, `merged`, `project g/p`, `open 7`,
    /// `pin g/p!10`, `notes 10`, `detail 10`, `approvals 10`, `reviewers 20`, `archived 3`.
    down: BTreeSet<String>,
    /// Requests made, in order, but for `user`.
    calls: Mutex<Vec<String>>,
}

impl FakeGitLab {
    fn check(&self, request: String) -> Result<(), GitLabError> {
        if self.down.contains(&request) {
            return Err(GitLabError::Refused {
                endpoint: request,
                reason: "HTTP 500".into(),
            });
        }
        self.calls.lock().unwrap().push(request);
        Ok(())
    }

    fn find(&self, mr: &MrRef) -> &FakeMr {
        self.authored
            .iter()
            .chain(&self.others)
            .chain(&self.past)
            .find(|(open, ..)| open.mr.id == mr.id)
            .unwrap()
    }

    fn state(&self, mr: &MrRef) -> MrState {
        let open = |list: &[FakeMr]| list.iter().any(|(open, ..)| open.mr.id == mr.id);
        if open(&self.authored) || open(&self.others) {
            MrState::Opened
        } else if self.merged.iter().any(|merged| merged.mr.id == mr.id)
            || self.merged_ids.contains(&mr.id.0)
        {
            MrState::Merged
        } else {
            MrState::Closed
        }
    }

    /// No longer open, whatever it became.
    fn close(&mut self, id: u64) {
        let list = if self.authored.iter().any(|(open, ..)| open.mr.id.0 == id) {
            &mut self.authored
        } else {
            &mut self.others
        };
        let index = list.iter().position(|(open, ..)| open.mr.id.0 == id);
        let closed = list.remove(index.unwrap());
        self.past.push(closed);
    }

    /// Only the user's own are in the listing of merges.
    fn merge(&mut self, id: u64, minute: u32) {
        let author = self.find(&open(id, 1).mr).0.author;
        self.close(id);
        self.merged_ids.insert(id);
        if author == me().id {
            self.merged.push(merged(id, minute));
        }
    }

    fn approve(&mut self, id: u64, approver: u64, minute: u32) {
        self.approvals.entry(id).or_default().push(Approval {
            approver: UserId(approver),
            at: Some(at(minute)),
        });
    }

    fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }

    /// Whether a listing across projects asked to leave out archived ones holds `mr`.
    fn lists(&self, mr: &MrRef, archived: Archived) -> bool {
        archived == Archived::Included || !self.archived.contains(&mr.project_id.0)
    }

    /// The request, with what the listing across projects was asked about archived projects.
    fn across(what: &str, archived: Archived) -> String {
        match archived {
            Archived::Excluded => what.to_owned(),
            Archived::Included => format!("{what} +archived"),
        }
    }
}

impl GitLab for FakeGitLab {
    fn current_user(&self) -> Result<User, GitLabError> {
        if self.down.contains("user") {
            return Err(GitLabError::Refused {
                endpoint: "user".into(),
                reason: "HTTP 500".into(),
            });
        }
        Ok(me())
    }

    fn authored_open(
        &self,
        author: UserId,
        archived: Archived,
    ) -> Result<Vec<OpenMr>, GitLabError> {
        assert_eq!(author, me().id);
        self.check(Self::across("authored", archived))?;
        Ok(self
            .authored
            .iter()
            .map(|(open, ..)| open.clone())
            .filter(|open| self.lists(&open.mr, archived))
            .collect())
    }

    fn review_requested_open(
        &self,
        reviewer: UserId,
        archived: Archived,
    ) -> Result<Vec<OpenMr>, GitLabError> {
        assert_eq!(reviewer, me().id);
        self.check(Self::across("reviews", archived))?;
        Ok(self
            .reviews
            .iter()
            .map(|(open, _)| open.clone())
            .filter(|open| self.lists(&open.mr, archived))
            .collect())
    }

    fn merged_updated_last(
        &self,
        author: UserId,
        archived: Archived,
    ) -> Result<Vec<MergedMr>, GitLabError> {
        assert_eq!(author, me().id);
        self.check(Self::across("merged", archived))?;
        let mut listed = self.merged.clone();
        listed.retain(|merged| self.lists(&merged.mr, archived));
        listed.sort_by_key(|merged| std::cmp::Reverse(merged.updated_at));
        listed.truncate(2);
        Ok(listed)
    }

    fn merged_updated_from(
        &self,
        author: UserId,
        from: Timestamp,
        archived: Archived,
    ) -> Result<Vec<MergedMr>, GitLabError> {
        assert_eq!(author, me().id);
        self.check(Self::across("merged", archived))?;
        let mut listed = self.merged.clone();
        listed.retain(|merged| merged.updated_at >= from && self.lists(&merged.mr, archived));
        Ok(listed)
    }

    fn project_archived(&self, project: ProjectId) -> Result<bool, GitLabError> {
        self.check(format!("archived {project}"))?;
        Ok(self.archived.contains(&project.0))
    }

    fn project_id(&self, path: &ProjectPath) -> Result<ProjectId, GitLabError> {
        self.check(format!("project {path}"))?;
        let id = self.projects.get(path.to_string().as_str());
        id.map(|id| ProjectId(*id)).ok_or(GitLabError::Refused {
            endpoint: format!("project {path}"),
            reason: "HTTP 404".into(),
        })
    }

    fn project_open(
        &self,
        project: ProjectId,
        label: Option<&Label>,
    ) -> Result<Vec<OpenMr>, GitLabError> {
        let label = label.map_or(String::new(), |label| format!(" {}", label.encoded()));
        self.check(format!("open {project}{label}"))?;
        let mut listed: Vec<OpenMr> = self
            .authored
            .iter()
            .chain(&self.others)
            .map(|(open, ..)| open.clone())
            .filter(|open| open.mr.project_id == project)
            .collect();
        listed.sort_by_key(|open| open.mr.id);
        Ok(listed)
    }

    fn pinned(&self, pin: &Pin) -> Result<PinnedMr, GitLabError> {
        self.check(format!("pin {pin}"))?;
        let text = pin.to_string();
        let (path, iid) = text.rsplit_once('!').unwrap();
        let project = ProjectId(self.projects[path]);
        let iid = MrIid(iid.parse().unwrap());
        let (open, ..) = self
            .authored
            .iter()
            .chain(&self.others)
            .chain(&self.past)
            .find(|(open, ..)| open.mr.project_id == project && open.mr.iid == iid)
            .unwrap();
        Ok(PinnedMr {
            mr: open.mr.clone(),
            detail: self.read_detail(&open.mr),
        })
    }

    fn approvals(&self, mr: &MrRef) -> Result<Vec<Approval>, GitLabError> {
        self.check(format!("approvals {}", mr.id))?;
        Ok(self.approvals.get(&mr.id.0).cloned().unwrap_or_default())
    }

    fn notes(&self, mr: &MrRef) -> Result<Vec<Note>, GitLabError> {
        self.check(format!("notes {}", mr.id))?;
        Ok(self.find(mr).1.clone())
    }

    fn detail(&self, mr: &MrRef) -> Result<MrDetail, GitLabError> {
        self.check(format!("detail {}", mr.id))?;
        Ok(self.read_detail(mr))
    }

    fn reviewers(&self, mr: &MrRef) -> Result<Vec<Reviewer>, GitLabError> {
        self.check(format!("reviewers {}", mr.id))?;
        Ok(self
            .reviews
            .iter()
            .filter(|(open, _)| open.mr.id == mr.id)
            .map(|(_, progress)| Reviewer {
                user: me().id,
                progress: *progress,
                requests_changes: false,
            })
            .collect())
    }
}

impl FakeGitLab {
    fn read_detail(&self, mr: &MrRef) -> MrDetail {
        let (open, _, pipeline) = self.find(mr);
        MrDetail {
            author: Some(open.author),
            state: Some(self.state(mr)),
            pipeline: pipeline.clone(),
            conflict: Some(self.conflicts.contains(&mr.id.0)),
            blocking_discussions: Some(self.blocking.contains(&mr.id.0)),
        }
    }
}

/// Keeps the handoffs it was given; refuses with the scripted codes first.
#[derive(Default)]
struct FakeOrca {
    bots: Vec<Bot>,
    list_is_down: bool,
    /// Requests it carried out without saying so.
    landed: BTreeSet<Uuid>,
    lookup_is_down: bool,
    refusals: Mutex<Vec<&'static str>>,
    attempts: Mutex<Vec<Handoff>>,
    sent: Mutex<Vec<Handoff>>,
}

impl Orca for FakeOrca {
    fn bots(&self) -> Result<Vec<Bot>, OrcaError> {
        if self.list_is_down {
            return Err(OrcaError::Failed {
                action: "bot list",
                reason: "not running".into(),
            });
        }
        Ok(self.bots.clone())
    }

    fn hand_off(&self, mail: &Handoff) -> Result<(), OrcaError> {
        self.attempts.lock().unwrap().push(mail.clone());
        if let Some(code) = self.refusals.lock().unwrap().pop() {
            return Err(OrcaError::Refused {
                action: "orchestration send",
                code: code.into(),
                message: "refusé".into(),
            });
        }
        self.sent.lock().unwrap().push(mail.clone());
        Ok(())
    }

    fn has_landed(&self, request_id: Uuid) -> Result<bool, OrcaError> {
        if self.lookup_is_down {
            return Err(OrcaError::Failed {
                action: "orchestration request-show",
                reason: "not running".into(),
            });
        }
        Ok(self.landed.contains(&request_id))
    }
}

impl FakeOrca {
    fn with_bots(bots: &[(&str, bool)]) -> Self {
        Self {
            bots: bots
                .iter()
                .map(|(id, paused)| Bot {
                    id: id.parse().unwrap(),
                    name: format!("Nom de {id}"),
                    paused: *paused,
                })
                .collect(),
            ..Self::default()
        }
    }

    fn refusing(self, codes: &[&'static str]) -> Self {
        Self {
            refusals: Mutex::new(codes.iter().rev().copied().collect()),
            ..self
        }
    }

    fn take_sent(&self) -> Vec<Handoff> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }

    fn attempted_ids(&self) -> Vec<Uuid> {
        let attempts = self.attempts.lock().unwrap();
        attempts.iter().map(|mail| mail.request_id).collect()
    }
}

fn me() -> User {
    User {
        id: UserId(1),
        username: "me".into(),
    }
}

fn host() -> Host {
    "gitlab.example".parse().unwrap()
}

fn open(id: u64, author: u64) -> OpenMr {
    open_in(id, author, "groupe/projet")
}

fn open_in(id: u64, author: u64, path: &str) -> OpenMr {
    let address = format!("https://gitlab.example/{path}/-/merge_requests/{id}");
    OpenMr {
        mr: MrRef {
            id: MrId(id),
            iid: MrIid(id),
            project_id: ProjectId(PROJECTS.iter().find(|(name, _)| *name == path).unwrap().1),
            link: MrLink::parse(&address, &host(), MrIid(id)),
        },
        author: UserId(author),
    }
}

const PROJECTS: [(&str, u64); 2] = [("groupe/projet", 3), ("autre/depot", 9)];

fn merged(id: u64, minute: u32) -> MergedMr {
    MergedMr {
        mr: open(id, 1).mr,
        merged_at: Some(at(minute)),
        updated_at: at(minute),
    }
}

fn at(minute: u32) -> Timestamp {
    format!("2001-09-09T{:02}:{:02}:00Z", minute / 60, minute % 60)
        .parse()
        .unwrap()
}

fn note(id: u64) -> Note {
    Note {
        id: NoteId(id),
        author: Some(UserId(2)),
        system: false,
    }
}

fn failed(id: u64) -> Pipeline {
    Pipeline {
        id: PipelineId(id),
        status: "failed".into(),
    }
}

struct Bench {
    dir: tempfile::TempDir,
    gitlab: FakeGitLab,
    scope: Scope,
    cancel: Cancel,
    /// The time of the last scan; each one comes a minute later.
    clock: Cell<u64>,
}

impl Bench {
    /// One authored merge request (10) and three merged ones (1 to 3), already scanned once.
    fn after_baseline() -> Self {
        let bench = Self {
            dir: tempfile::tempdir().unwrap(),
            gitlab: FakeGitLab {
                authored: vec![(open(10, 1), vec![note(100)], None)],
                merged: vec![merged(1, 10), merged(2, 20), merged(3, 30)],
                past: [1, 2, 3].map(|id| (open(id, 1), Vec::new(), None)).into(),
                ..FakeGitLab::default()
            },
            scope: Scope::default(),
            cancel: Cancel::default(),
            clock: Cell::new(0),
        };
        let report = bench.scan(&FakeOrca::default(), None, Mode::Live);
        assert!(report.baseline);
        assert_eq!(report.status, Status::Ok);
        assert_eq!(report.alerts.len(), 0);
        bench
    }

    fn try_scan(
        &self,
        orca: &FakeOrca,
        bot: Option<&str>,
        mode: Mode,
    ) -> Result<ScanReport, ScanError> {
        let bot = bot.map(|id| id.parse::<BotId>().unwrap());
        let now_ms = self.clock.get() + 60_000;
        self.clock.set(now_ms);
        Scan {
            gitlab: &self.gitlab,
            orca,
            host: &host(),
            state_dir: self.dir.path(),
            scope: &self.scope,
            bot: bot.as_ref(),
            mode,
            now_ms,
            cancel: &self.cancel,
        }
        .run()
    }

    fn scan(&self, orca: &FakeOrca, bot: Option<&str>, mode: Mode) -> ScanReport {
        self.try_scan(orca, bot, mode).unwrap()
    }

    fn comment(&mut self, id: u64) {
        self.gitlab.authored[0].1.push(note(id));
    }

    fn saved(&self) -> Vec<u8> {
        std::fs::read(self.dir.path().join("gitlab.example/1/state.json")).unwrap()
    }
}

fn available() -> FakeOrca {
    FakeOrca::with_bots(&[(BOT_A, false), (BOT_B, false)])
}

#[test]
fn news_goes_grouped_to_the_selected_bot_and_only_once() {
    let mut bench = Bench::after_baseline();
    bench.comment(101);
    bench.comment(102);
    bench.gitlab.authored[0].2 = Some(failed(7));
    bench.gitlab.reviews = vec![
        (open(20, 5), ReviewProgress::Awaiting),
        (open(10, 1), ReviewProgress::Awaiting),
    ];
    let orca = available();

    let report = bench.scan(&orca, Some(BOT_B), Mode::Live);
    assert_eq!(report.status, Status::Ok);
    assert_eq!(report.reviews, 1, "a review of one's own is not counted");
    let sent = orca.take_sent();
    let subjects: Vec<_> = sent.iter().map(|mail| mail.subject.as_str()).collect();
    assert_eq!(
        subjects,
        [
            "GitLab projet 3 MR !10 : 2 nouveaux commentaires, pipeline 7 en échec",
            "GitLab projet 3 MR !20 : demande de review",
        ]
    );
    assert!(sent.iter().all(|mail| mail.bot.as_str() == BOT_B));

    let report = bench.scan(&orca, Some(BOT_B), Mode::Live);
    assert_eq!(report.status, Status::Ok);
    assert_eq!(report.alerts.len(), 0);
    assert_eq!(orca.take_sent(), []);
}

#[test]
fn without_a_bot_alerts_wait_then_go_to_the_one_selected() {
    let mut bench = Bench::after_baseline();
    bench.comment(101);
    let orca = available();
    let report = bench.scan(&orca, None, Mode::Live);
    assert_eq!(report.status, Status::Partial);
    assert_eq!(report.recipient, Recipient::NotSelected);
    assert_eq!(report.pending, 1);
    assert_eq!(report.alerts[0].delivery, Delivery::Pending);

    bench.comment(102);
    bench.scan(&orca, None, Mode::Live);
    assert_eq!(orca.take_sent(), []);

    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.pending, 0);
    let sent = orca.take_sent();
    assert_eq!(sent.len(), 1, "both comments travel together");
    assert!(sent[0].subject.ends_with("2 nouveaux commentaires"));
}

#[test]
fn a_paused_or_missing_bot_keeps_the_alerts() {
    let mut bench = Bench::after_baseline();
    bench.comment(101);

    let paused = FakeOrca::with_bots(&[(BOT_A, true)]);
    let report = bench.scan(&paused, Some(BOT_A), Mode::Live);
    assert!(matches!(report.recipient, Recipient::Paused { .. }));
    assert_eq!((report.status, report.pending), (Status::Partial, 1));

    let gone = FakeOrca::with_bots(&[(BOT_B, false)]);
    let report = bench.scan(&gone, Some(BOT_A), Mode::Live);
    assert!(matches!(report.recipient, Recipient::Missing { .. }));
    assert_eq!(report.pending, 1);

    let unreachable = FakeOrca {
        list_is_down: true,
        ..available()
    };
    let report = bench.scan(&unreachable, Some(BOT_A), Mode::Live);
    assert!(matches!(report.recipient, Recipient::Unchecked { .. }));
    assert_eq!(
        report.errors,
        ["liste des bots : orca bot list failed: not running"]
    );
    for orca in [&paused, &gone, &unreachable] {
        assert_eq!(orca.attempted_ids().len(), 0);
    }

    let orca = available();
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).pending, 0);
    assert_eq!(orca.take_sent().len(), 1);
}

#[test]
fn a_refused_send_is_retried_unchanged_with_its_request_id() {
    let mut bench = Bench::after_baseline();
    bench.comment(101);
    let orca = available().refusing(&["runtime_timeout"]);
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.pending), (Status::Partial, 1));
    assert_eq!(report.errors.len(), 1);

    bench.comment(102);
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.pending), (Status::Ok, 0));
    let attempts = orca.attempts.lock().unwrap().clone();
    assert_eq!(attempts[0], attempts[1], "the retry is identical");
    assert_ne!(attempts[2].request_id, attempts[0].request_id);
    let sent = orca.take_sent();
    assert_eq!(sent.len(), 2);
    assert!(
        sent.iter()
            .all(|mail| mail.subject.ends_with("1 nouveau commentaire"))
    );
}

#[test]
fn a_spent_request_id_or_another_bot_gets_a_new_request() {
    let mut bench = Bench::after_baseline();
    bench.comment(101);
    let orca = available().refusing(&["operation_unknown", "runtime_error"]);
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    bench.scan(&orca, Some(BOT_B), Mode::Live);
    let ids: BTreeSet<_> = orca.attempted_ids().into_iter().collect();
    assert_eq!(ids.len(), 3);
    let sent = orca.take_sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].bot.as_str(), BOT_B);
}

/// A refused first attempt to bot A, then the state a later scan finds.
fn after_refused_attempt() -> (Bench, Uuid) {
    let mut bench = Bench::after_baseline();
    bench.comment(101);
    let orca = available().refusing(&["runtime_timeout"]);
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    let request_id = orca.attempted_ids()[0];
    (bench, request_id)
}

#[test]
fn an_attempt_that_landed_is_not_sent_to_another_bot() {
    let (bench, request_id) = after_refused_attempt();
    let orca = FakeOrca {
        landed: [request_id].into(),
        ..available()
    };
    let report = bench.scan(&orca, Some(BOT_B), Mode::Live);
    assert_eq!((report.status, report.pending), (Status::Ok, 0));
    assert_eq!(report.alerts[0].delivery, Delivery::Sent);
    assert_eq!(orca.attempted_ids().len(), 0);
}

#[test]
fn an_attempt_of_unknown_outcome_waits_until_orca_can_tell() {
    let (bench, request_id) = after_refused_attempt();
    let before = bench.saved();
    // At the same time, so the scan has nothing of its own to record.
    bench.clock.set(bench.clock.get() - 60_000);
    let orca = FakeOrca {
        lookup_is_down: true,
        ..available()
    };
    let report = bench.scan(&orca, Some(BOT_B), Mode::Live);
    assert_eq!((report.status, report.pending), (Status::Partial, 1));
    assert_eq!(orca.attempted_ids().len(), 0);
    assert_eq!(bench.saved(), before);
    assert!(
        String::from_utf8(before)
            .unwrap()
            .contains(&request_id.to_string())
    );
}

#[test]
fn approvals_and_merges_go_the_way_of_other_news_once() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.approve(10, 5, 60);
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.pending), (Status::Ok, 0));
    let subjects = |orca: &FakeOrca| -> Vec<String> {
        let sent = orca.take_sent();
        sent.into_iter().map(|mail| mail.subject).collect()
    };
    assert_eq!(
        subjects(&orca),
        ["GitLab projet 3 MR !10 : 1 nouvelle approbation"]
    );
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);

    bench.gitlab.merge(10, 70);
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.alerts[0].reference, "groupe/projet!10");
    assert_eq!(report.alerts[0].headlines, ["fusionnée"]);
    assert_eq!(subjects(&orca), ["GitLab projet 3 MR !10 : fusionnée"]);
    for updated_at in [71, 500] {
        bench.gitlab.merged[3].updated_at = at(updated_at);
        bench.gitlab.merged[0].updated_at = at(updated_at);
        let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
        assert_eq!((report.status, report.alerts.len()), (Status::Ok, 0));
    }
    assert_eq!(orca.take_sent(), []);
}

#[test]
fn an_approval_then_a_merge_between_two_scans_make_one_message() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.approve(10, 5, 60);
    bench.comment(101);
    bench.gitlab.merge(10, 70);
    let orca = available();
    for mode in [Mode::DryRun, Mode::Live] {
        let report = bench.scan(&orca, Some(BOT_A), mode);
        assert_eq!(report.alerts.len(), 1);
    }
    let sent = orca.take_sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].subject,
        "GitLab projet 3 MR !10 : 1 nouveau commentaire, 1 nouvelle approbation, fusionnée"
    );
    assert!(sent[0].body.contains("Comptes qui ont approuvé : 5\n"));
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);
}

#[test]
fn a_closing_without_a_merge_is_silent_and_so_is_its_reopening() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.close(10);
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.alerts.len()), (Status::Ok, 0));
    let closed = bench.gitlab.past.pop().unwrap();
    bench.gitlab.authored.push(closed);
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);
    assert_eq!(orca.attempted_ids().len(), 0);
}

#[test]
fn a_merge_waits_for_its_bot_with_the_news_before_it() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.approve(10, 5, 60);
    bench.scan(&available(), None, Mode::Live);
    bench.gitlab.merge(10, 70);
    assert_eq!(bench.scan(&available(), None, Mode::Live).pending, 1);
    let orca = available();
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    let sent = orca.take_sent();
    assert_eq!(sent.len(), 1);
    assert!(
        sent[0]
            .subject
            .ends_with(" : 1 nouvelle approbation, fusionnée")
    );
}

#[test]
fn what_could_not_be_read_at_a_merge_comes_later_without_the_merge_again() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.approve(10, 5, 60);
    bench.gitlab.merge(10, 70);
    bench.gitlab.down = ["merged".to_owned()].into();
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.alerts.len()), (Status::Partial, 0));
    assert!(report.errors[0].starts_with("tes merge requests fusionnées : "));

    bench.gitlab.down = ["approvals 10".to_owned()].into();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Partial);
    assert!(report.errors[0].starts_with("approbations de groupe/projet!10 : "));
    assert!(orca.take_sent()[0].subject.ends_with(" : fusionnée"));

    // The listing is not needed to try the reading again.
    bench.gitlab.down = ["merged".to_owned()].into();
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert!(
        orca.take_sent()[0]
            .subject
            .ends_with(" : 1 nouvelle approbation")
    );
    bench.gitlab.down.clear();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.alerts.len()), (Status::Ok, 0));
}

#[test]
fn a_failed_first_listing_of_merges_makes_the_next_one_the_first() {
    let mut bench = Bench {
        dir: tempfile::tempdir().unwrap(),
        gitlab: FakeGitLab {
            merged: vec![merged(1, 10)],
            down: ["merged".to_owned()].into(),
            ..FakeGitLab::default()
        },
        scope: Scope::default(),
        cancel: Cancel::default(),
        clock: Cell::new(0),
    };
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Partial);
    bench.gitlab.down.clear();
    for _ in 0..2 {
        let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
        assert_eq!((report.status, report.alerts.len()), (Status::Ok, 0));
    }
}

const FIXTURE: &str = include_str!("../../tests/fixtures/state-v1.json");

/// A state version 0.1.0 left: MR 10 and 20 attempted, then one more comment on MR 10.
fn upgrading() -> Bench {
    upgrading_from(
        FIXTURE,
        FakeGitLab {
            authored: vec![(open(10, 1), vec![note(100), note(101)], Some(failed(7)))],
            reviews: vec![(open(20, 5), ReviewProgress::Awaiting)],
            ..FakeGitLab::default()
        },
    )
}

fn upgrading_from(state: &str, gitlab: FakeGitLab) -> Bench {
    let bench = Bench {
        dir: tempfile::tempdir().unwrap(),
        gitlab,
        scope: Scope::default(),
        cancel: Cancel::default(),
        clock: Cell::new(0),
    };
    let folder = bench.dir.path().join("gitlab.example/1");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("state.json"), state).unwrap();
    bench
}

const FORMAT_2: &str = include_str!("../../tests/fixtures/state-v2.json");

/// A state version 0.3.0 left: one comment on MR 10 sent without an answer, another one and a
/// review of MR 20 waiting, and MR 11 gone from the open ones. GitLab has approvals and merges
/// that version did not read.
fn upgrading_from_format_2() -> Bench {
    let mut gitlab = FakeGitLab {
        authored: vec![(
            open(10, 1),
            vec![note(100), note(101), note(102)],
            Some(Pipeline {
                status: "success".into(),
                ..failed(7)
            }),
        )],
        reviews: vec![(open(20, 5), ReviewProgress::Awaiting)],
        merged: vec![merged(1, 10), merged(2, 20), merged(3, 30), merged(11, 40)],
        past: [1, 2, 3, 11]
            .map(|id| (open(id, 1), Vec::new(), None))
            .into(),
        ..FakeGitLab::default()
    };
    gitlab.approve(10, 5, 45);
    gitlab.approve(11, 5, 35);
    upgrading_from(FORMAT_2, gitlab)
}

#[test]
fn a_state_of_format_2_keeps_its_alerts_and_brings_no_history() {
    let mut bench = upgrading_from_format_2();
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert!(!report.baseline);
    assert_eq!((report.status, report.pending), (Status::Ok, 0));
    let sent = orca.take_sent();
    let subjects: Vec<_> = sent.iter().map(|mail| mail.subject.as_str()).collect();
    assert_eq!(
        subjects,
        [
            "GitLab projet 3 MR !10 : 1 nouveau commentaire",
            "GitLab projet 3 MR !10 : 1 nouveau commentaire",
            "GitLab projet 4 MR !20 : demande de review",
        ]
    );
    assert_eq!(
        sent[0].request_id,
        fixture_request(10),
        "sent again as it was"
    );
    assert!(sent[1].body.contains("Notes : 102\n"));
    assert!(bench.saved().starts_with(b"{\"version\":4,"));

    // Activity on what merged before the upgrade does not make it news.
    for merged in &mut bench.gitlab.merged {
        merged.updated_at = at(500);
    }
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);

    bench.gitlab.approve(10, 6, 510);
    bench.gitlab.merge(10, 520);
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    let sent = orca.take_sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].subject,
        "GitLab projet 3 MR !10 : 1 nouvelle approbation, fusionnée"
    );
    assert!(sent[0].body.contains("Comptes qui ont approuvé : 6\n"));
}

#[test]
fn a_state_of_format_2_waits_for_its_bot_and_survives_a_dry_run() {
    let bench = upgrading_from_format_2();
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::DryRun);
    assert_eq!(report.alerts.len(), 3);
    assert_eq!(bench.saved(), FORMAT_2.as_bytes());

    assert_eq!(bench.scan(&orca, None, Mode::Live).pending, 3);
    let landed = FakeOrca {
        landed: [fixture_request(10)].into(),
        ..available()
    };
    bench.scan(&landed, Some(BOT_B), Mode::Live);
    assert_eq!(
        landed.take_sent().len(),
        2,
        "the one that landed is not repeated"
    );
}

fn fixture_request(iid: u64) -> Uuid {
    format!("aaaaaaaa-0000-4000-8000-0000000000{iid}")
        .parse()
        .unwrap()
}

#[test]
fn alerts_of_the_previous_format_are_sent_in_the_new_one() {
    let bench = upgrading();
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert!(!report.baseline);
    assert_eq!((report.status, report.pending), (Status::Ok, 0));
    let sent = orca.take_sent();
    let subjects: Vec<_> = sent.iter().map(|mail| mail.subject.as_str()).collect();
    assert_eq!(
        subjects,
        [
            "GitLab projet 3 MR !10 : 1 nouveau commentaire, pipeline 7 en échec",
            "GitLab projet 4 MR !20 : demande de review",
            "GitLab projet 3 MR !10 : 1 nouveau commentaire",
        ]
    );
    assert!(
        sent[0]
            .body
            .contains("Lien : https://gitlab.example/g/p/-/merge_requests/10\n")
    );
    for mail in &sent {
        assert_ne!(mail.request_id, fixture_request(10));
        assert_ne!(mail.request_id, fixture_request(20));
        for text in [&mail.subject, &mail.body] {
            assert!(!text.to_lowercase().contains("marqueur"), "{text}");
        }
    }
    let saved = String::from_utf8(bench.saved()).unwrap();
    assert!(!saved.to_lowercase().contains("marqueur"), "{saved}");
}

#[test]
fn attempts_of_the_previous_format_that_landed_are_not_repeated() {
    let bench = upgrading();
    let orca = FakeOrca {
        landed: [fixture_request(10)].into(),
        ..available()
    };
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.pending, 0);
    let subjects: Vec<_> = orca
        .take_sent()
        .into_iter()
        .map(|mail| mail.subject)
        .collect();
    assert_eq!(
        subjects,
        [
            "GitLab projet 4 MR !20 : demande de review",
            "GitLab projet 3 MR !10 : 1 nouveau commentaire",
        ]
    );
}

#[test]
fn a_state_of_the_previous_format_keeps_its_attempts_while_no_bot_can_take_them() {
    let bench = upgrading();
    assert_eq!(bench.scan(&available(), None, Mode::Live).pending, 3);
    let orca = FakeOrca {
        landed: [fixture_request(10), fixture_request(20)].into(),
        ..available()
    };
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(orca.take_sent().len(), 1, "the request ids were kept");
}

#[test]
fn a_dry_run_leaves_a_state_of_the_previous_format_as_it_is() {
    let bench = upgrading();
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::DryRun);
    assert_eq!(report.alerts.len(), 3);
    for alert in &report.alerts {
        let message = alert.message.as_ref().unwrap();
        assert!(!message.body.to_lowercase().contains("marqueur"));
    }
    assert_eq!(bench.saved(), FIXTURE.as_bytes());
    assert_eq!(orca.attempted_ids().len(), 0);
}

#[test]
fn one_refused_alert_does_not_hold_back_the_others() {
    let mut bench = Bench::after_baseline();
    bench.comment(101);
    bench.gitlab.reviews = vec![(open(20, 5), ReviewProgress::Awaiting)];
    let orca = available().refusing(&["runtime_error"]);
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.pending, 1);
    let deliveries: Vec<_> = report.alerts.iter().map(|alert| alert.delivery).collect();
    assert_eq!(deliveries, [Delivery::Pending, Delivery::Sent]);
}

#[test]
fn an_attempt_is_on_disk_before_orca_is_asked() {
    struct CheckingOrca<'a>(&'a Bench);
    impl Orca for CheckingOrca<'_> {
        fn bots(&self) -> Result<Vec<Bot>, OrcaError> {
            Ok(available().bots)
        }
        fn hand_off(&self, mail: &Handoff) -> Result<(), OrcaError> {
            let saved = String::from_utf8(self.0.saved()).unwrap();
            assert!(saved.contains(&mail.request_id.to_string()));
            Ok(())
        }
        fn has_landed(&self, _: Uuid) -> Result<bool, OrcaError> {
            Ok(false)
        }
    }
    let mut bench = Bench::after_baseline();
    bench.comment(101);
    let report = Scan {
        gitlab: &bench.gitlab,
        orca: &CheckingOrca(&bench),
        host: &host(),
        scope: &Scope::default(),
        state_dir: bench.dir.path(),
        bot: Some(&BOT_A.parse().unwrap()),
        mode: Mode::Live,
        now_ms: 1_000,
        cancel: &bench.cancel,
    }
    .run()
    .unwrap();
    assert_eq!(report.pending, 0);
}

#[test]
fn a_dry_run_shows_the_messages_and_consumes_nothing() {
    let mut bench = Bench::after_baseline();
    bench.comment(101);
    let before = bench.saved();
    let orca = available();
    for _ in 0..2 {
        let report = bench.scan(&orca, Some(BOT_A), Mode::DryRun);
        assert!(report.dry_run);
        assert_eq!(report.status, Status::Ok);
        assert_eq!(report.alerts.len(), 1);
        assert_eq!(report.alerts[0].delivery, Delivery::DryRun);
        let message = report.alerts[0].message.as_ref().unwrap();
        assert!(message.body.contains("Notes : 101\n"));
    }
    assert_eq!(orca.attempted_ids().len(), 0);
    assert_eq!(bench.saved(), before);

    bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(orca.take_sent().len(), 1, "the real alert still goes out");
}

#[test]
fn a_dry_run_before_any_scan_leaves_no_trace() {
    let bench = Bench {
        dir: tempfile::tempdir().unwrap(),
        gitlab: FakeGitLab::default(),
        scope: Scope::default(),
        cancel: Cancel::default(),
        clock: Cell::new(0),
    };
    let report = bench.scan(&available(), Some(BOT_A), Mode::DryRun);
    assert!(report.baseline);
    assert_eq!(std::fs::read_dir(bench.dir.path()).unwrap().count(), 0);
}

#[test]
fn failed_reads_are_reported_and_their_news_comes_later() {
    let mut bench = Bench::after_baseline();
    bench.comment(101);
    bench.gitlab.reviews = vec![(open(20, 5), ReviewProgress::Awaiting)];
    bench.gitlab.down = ["notes 10", "reviews"].map(String::from).into();
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Partial);
    assert_eq!(report.errors.len(), 2);
    assert!(report.errors[1].starts_with("commentaires de groupe/projet!10 : "));
    assert_eq!(orca.take_sent(), []);

    bench.gitlab.down.clear();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Ok);
    assert_eq!(orca.take_sent().len(), 2);
}

#[test]
fn an_unknown_account_or_damaged_state_stops_before_anything_is_recorded() {
    let mut bench = Bench::after_baseline();
    let before = bench.saved();
    bench.gitlab.down = ["user".to_owned()].into();
    let error = bench
        .try_scan(&available(), Some(BOT_A), Mode::Live)
        .unwrap_err();
    assert!(matches!(error, ScanError::Identity(_)));
    assert_eq!(bench.saved(), before);

    bench.gitlab.down.clear();
    let path = bench.dir.path().join("gitlab.example/1/state.json");
    std::fs::write(&path, b"{").unwrap();
    let error = bench
        .try_scan(&available(), Some(BOT_A), Mode::Live)
        .unwrap_err();
    assert!(matches!(
        error,
        ScanError::Store(StoreError::Damaged { .. })
    ));
    assert_eq!(std::fs::read(&path).unwrap(), b"{");
}

#[test]
fn a_cancelled_scan_records_and_sends_nothing() {
    let mut bench = Bench::after_baseline();
    bench.comment(101);
    let before = bench.saved();
    bench.cancel.trigger();
    let orca = available();
    let error = bench.try_scan(&orca, Some(BOT_A), Mode::Live).unwrap_err();
    assert!(matches!(error, ScanError::Cancelled));
    assert_eq!(bench.saved(), before);
    assert_eq!(orca.attempted_ids().len(), 0);
}

#[test]
fn scans_do_not_overlap() {
    let bench = Bench::after_baseline();
    let held = store::lock(bench.dir.path()).unwrap();
    let report = bench.scan(&available(), Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Busy);
    drop(held);
    let report = bench.scan(&available(), Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Ok);
}

#[test]
fn another_account_has_its_own_baseline() {
    let bench = Bench::after_baseline();
    let other = Store::new(
        bench.dir.path(),
        &host(),
        &User {
            id: UserId(2),
            username: "other".into(),
        },
    );
    assert_eq!(other.load(&host()).unwrap(), None);
}

#[test]
fn parallel_reads_keep_their_order() {
    let items: Vec<u32> = (0..100).collect();
    let doubled: Vec<u32> = (0..100).map(|item| item * 2).collect();
    assert_eq!(in_parallel(&items, |item| item * 2), doubled);
    assert_eq!(in_parallel(&[], |item: &u32| *item).len(), 0);
}

// Followed projects and pinned merge requests.

fn scoped(scope: &str) -> Bench {
    let mut bench = Bench::after_baseline();
    bench.gitlab.projects = PROJECTS.into();
    bench.scope = scope.parse().unwrap();
    bench.gitlab.take_calls();
    bench
}

fn note_by(id: u64, author: u64) -> Note {
    Note {
        author: Some(UserId(author)),
        ..note(id)
    }
}

#[test]
fn a_project_followed_for_everyone_starts_silently_then_tells_its_news_once() {
    let mut bench =
        scoped(r#"{"projects":[{"path":"groupe/projet","everyone":true,"label":"type::bug"}]}"#);
    bench.gitlab.others = vec![(open(30, 5), vec![note_by(300, 5)], Some(failed(4)))];
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert!(report.baseline, "what the project holds is history");
    assert_eq!((report.status, report.alerts.len()), (Status::Ok, 0));
    assert_eq!((report.authored, report.followed), (1, 1));
    assert_eq!(report.attention.len(), 1);
    assert_eq!(report.attention[0].reference, "groupe/projet!30");
    assert_eq!(report.attention[0].problems, ["pipeline 4 en échec"]);
    let calls = bench.gitlab.take_calls();
    assert_eq!(calls[..2], ["project groupe/projet", "authored"]);
    assert!(calls.contains(&"open 3 type%3A%3Abug".to_owned()));

    bench.gitlab.others[0].1.push(note_by(301, 2));
    bench.gitlab.others[0].1.push(note_by(302, 5));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert!(!report.baseline);
    let sent = orca.take_sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].subject,
        "GitLab projet 3 MR !30 : 2 nouveaux commentaires"
    );
    assert!(sent[0].body.contains("que ton propriétaire suit.\n"));
    assert!(!sent[0].body.contains("bug"), "no label reaches the bot");
    let calls = bench.gitlab.take_calls();
    assert!(
        !calls.contains(&"project groupe/projet".to_owned()),
        "resolved once"
    );
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);

    bench.gitlab.merge(30, 90);
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.alerts[0].headlines, ["fusionnée"]);
    assert_eq!(report.followed, 0);
    assert_eq!(
        orca.take_sent()[0].subject,
        "GitLab projet 3 MR !30 : fusionnée"
    );
    bench.gitlab.take_calls();
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);
    let calls = bench.gitlab.take_calls();
    assert!(calls.iter().all(|call| !call.ends_with(" 30")), "{calls:?}");
}

#[test]
fn a_project_no_longer_followed_is_no_longer_read() {
    let mut bench = scoped(r#"{"projects":[{"path":"groupe/projet","everyone":true}]}"#);
    bench.gitlab.others = vec![(open(30, 5), vec![note(300)], None)];
    let orca = available();
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    bench.scope = Scope::default();
    bench.gitlab.others[0].1.push(note(301));
    bench.gitlab.take_calls();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.alerts.len(), report.followed), (0, 0));
    let calls = bench.gitlab.take_calls();
    assert!(
        calls
            .iter()
            .all(|call| !call.contains("30") && !call.starts_with("open"))
    );

    bench.scope = r#"{"projects":[{"path":"groupe/projet","everyone":true}]}"#
        .parse()
        .unwrap();
    bench.gitlab.others[0].1.push(note(302));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.alerts.len(), 0, "following it again starts anew");
    bench.gitlab.others[0].1.push(note(303));
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 1);
}

#[test]
fn a_pinned_merge_request_is_watched_anywhere_for_its_conflicts_too() {
    let mut bench = scoped(r#"{"projects":[{"path":"groupe/projet"}],"pins":["autre/depot!40"]}"#);
    bench.gitlab.others = vec![(open_in(40, 5, "autre/depot"), vec![note(400)], None)];
    bench.gitlab.conflicts = [40].into();
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.alerts.len()), (Status::Ok, 0));
    assert_eq!((report.authored, report.followed), (1, 1));
    assert_eq!(report.attention[0].reference, "autre/depot!40");
    assert_eq!(report.attention[0].problems, ["conflit de fusion"]);
    let calls = bench.gitlab.take_calls();
    assert!(calls.contains(&"pin autre/depot!40".to_owned()));
    assert!(
        !calls.contains(&"detail 40".to_owned()),
        "the pin's reading is enough"
    );

    bench.gitlab.conflicts.clear();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.alerts.len(), report.attention.len()), (0, 0));
    bench.gitlab.conflicts = [40].into();
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    let sent = orca.take_sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        sent[0].subject,
        "GitLab projet 9 MR !40 : conflit de fusion"
    );
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);

    bench.gitlab.close(40);
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.alerts.len(), report.attention.len()), (0, 0));
    bench.gitlab.take_calls();
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    let calls = bench.gitlab.take_calls();
    assert_eq!(
        calls
            .iter()
            .filter(|call| call.ends_with("40"))
            .collect::<Vec<_>>(),
        ["pin autre/depot!40"],
        "a closed pin is no longer read beyond its state"
    );
}

#[test]
fn a_project_gitlab_cannot_find_is_reported_and_asked_again() {
    let mut bench = scoped(r#"{"projects":[{"path":"groupe/inconnu"}]}"#);
    bench.comment(101);
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Partial);
    assert!(report.errors[0].starts_with("dépôt groupe/inconnu : "));
    assert_eq!((report.authored, report.alerts.len()), (0, 0));

    bench.gitlab.projects.insert("groupe/inconnu", 3);
    bench.comment(102);
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.authored), (Status::Ok, 1));
    assert_eq!(report.alerts.len(), 0, "what came meanwhile is history");
    bench.comment(103);
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 1);
}

// Review requests in the projects named, blocking discussions, and what needs the user.

fn headlines(report: &ScanReport) -> Vec<Vec<String>> {
    report
        .alerts
        .iter()
        .map(|alert| alert.headlines.clone())
        .collect()
}

fn reads_of(calls: &[String], id: u64) -> Vec<String> {
    let suffix = format!(" {id}");
    calls
        .iter()
        .filter(|call| call.ends_with(&suffix))
        .cloned()
        .collect()
}

#[test]
fn a_review_request_in_a_project_named_is_followed_whole_until_it_is_withdrawn() {
    let mut bench = scoped(r#"{"projects":[{"path":"groupe/projet"}]}"#);
    bench.gitlab.others = vec![(open(20, 5), vec![note_by(200, 5)], None)];
    bench.gitlab.reviews = vec![(open(20, 5), ReviewProgress::Awaiting)];
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(headlines(&report), [["demande de review"]]);
    assert_eq!(
        reads_of(&bench.gitlab.take_calls(), 20),
        ["detail 20", "notes 20", "approvals 20", "reviewers 20"],
        "read whole, and its past is history"
    );
    orca.take_sent();

    bench.gitlab.others[0].1.push(note_by(201, 5));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(headlines(&report), [["1 nouveau commentaire"]]);
    let sent = orca.take_sent();
    assert_eq!(
        sent[0].subject,
        "GitLab projet 3 MR !20 : 1 nouveau commentaire"
    );
    assert!(sent[0].body.contains("a ouverte ou doit relire.\n"));

    bench.gitlab.others[0].2 = Some(failed(6));
    bench.gitlab.conflicts = [20].into();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(
        headlines(&report),
        [["pipeline 6 en échec", "conflit de fusion"]]
    );
    assert_eq!(
        report.attention[0].problems,
        [
            "review attendue",
            "pipeline 6 en échec",
            "conflit de fusion"
        ]
    );
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);
    bench.gitlab.approve(20, me().id.0, 50);
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(
        report.alerts.len(),
        0,
        "the user's own approval is not news"
    );
    bench.gitlab.approve(20, 6, 51);
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(headlines(&report), [["1 nouvelle approbation"]]);

    // No longer asked: neither read nor shown, whatever happens to it.
    bench.gitlab.reviews.clear();
    bench.gitlab.others[0].1.push(note_by(202, 5));
    bench.gitlab.take_calls();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.alerts.len(), report.attention.len()), (0, 0));
    bench.gitlab.others[0].1.push(note_by(203, 5));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.alerts.len(), report.attention.len()), (0, 0));
    assert_eq!(reads_of(&bench.gitlab.take_calls(), 20), [] as [String; 0]);

    // Asked again: what came meanwhile is history.
    bench.gitlab.reviews = vec![(open(20, 5), ReviewProgress::Awaiting)];
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(headlines(&report), [["demande de review"]]);
    bench.gitlab.others[0].1.push(note_by(204, 5));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(headlines(&report), [["1 nouveau commentaire"]]);
}

#[test]
fn a_review_request_withdrawn_stays_followed_through_its_pin() {
    let mut bench =
        scoped(r#"{"projects":[{"path":"groupe/projet"}],"pins":["groupe/projet!20"]}"#);
    bench.gitlab.others = vec![(open(20, 5), vec![note_by(200, 5)], None)];
    bench.gitlab.reviews = vec![(open(20, 5), ReviewProgress::Awaiting)];
    let orca = available();
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    bench.gitlab.reviews.clear();
    bench.gitlab.others[0].1.push(note_by(201, 5));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(headlines(&report), [["1 nouveau commentaire"]]);
    let sent = orca.take_sent();
    assert!(
        sent.last()
            .unwrap()
            .body
            .contains("que ton propriétaire suit.\n"),
        "followed, no longer asked"
    );
}

#[test]
fn without_a_project_named_a_review_request_is_read_for_the_review_only() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.others = vec![(open(20, 5), vec![note_by(200, 5)], Some(failed(6)))];
    bench.gitlab.reviews = vec![(open(20, 5), ReviewProgress::Awaiting)];
    bench.gitlab.take_calls();
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(headlines(&report), [["demande de review"]]);
    assert_eq!(report.attention[0].problems, ["review attendue"]);
    bench.gitlab.others[0].1.push(note_by(201, 5));
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);
    let calls = bench.gitlab.take_calls();
    assert_eq!(reads_of(&calls, 20), ["reviewers 20", "reviewers 20"]);
}

#[test]
fn blocking_discussions_are_news_when_they_appear_and_again_when_they_come_back() {
    let mut bench = Bench::after_baseline();
    let orca = available();
    bench.gitlab.blocking = [10].into();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(
        headlines(&report),
        [["discussions à résoudre avant la fusion"]]
    );
    assert_eq!(
        report.attention[0].problems,
        ["discussions à résoudre avant la fusion"]
    );
    let sent = orca.take_sent();
    assert!(
        sent[0]
            .body
            .contains("--method GET projects/3/merge_requests/10/discussions\n"),
        "{}",
        sent[0].body
    );
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(
        (report.alerts.len(), report.attention.len()),
        (0, 1),
        "told once"
    );

    bench.gitlab.blocking.clear();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.alerts.len(), report.attention.len()), (0, 0));
    bench.gitlab.blocking = [10].into();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(
        headlines(&report),
        [["discussions à résoudre avant la fusion"]]
    );
}

#[test]
fn a_state_without_blocking_discussions_reads_them_silently_first() {
    let bench = Bench::after_baseline();
    // Format 4 before blocking discussions were read.
    let mut saved: serde_json::Value = serde_json::from_slice(&bench.saved()).unwrap();
    let watched = saved["state"]["watched"].as_object_mut().unwrap();
    for entry in watched.values_mut() {
        let entry = entry.as_object_mut().unwrap();
        assert!(entry.remove("blocking_discussions").is_some());
        assert!(entry.remove("present").is_some());
    }
    let mut gitlab = std::mem::take(&mut Bench::after_baseline().gitlab);
    gitlab.blocking = [10].into();
    let bench = upgrading_from(&saved.to_string(), gitlab);
    let orca = available();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.alerts.len()), (Status::Ok, 0));
    assert_eq!(
        report.attention[0].problems,
        ["discussions à résoudre avant la fusion"]
    );
}

#[test]
fn what_needs_the_user_stays_shown_as_last_known_when_it_cannot_be_read() {
    let mut bench = scoped(r#"{"pins":["autre/depot!40"]}"#);
    bench.gitlab.authored[0].2 = Some(failed(7));
    bench.gitlab.others = vec![(open_in(40, 5, "autre/depot"), Vec::new(), None)];
    bench.gitlab.conflicts = [40].into();
    let orca = available();
    let shown = |report: &ScanReport| -> Vec<(String, bool)> {
        report
            .attention
            .iter()
            .map(|item| (item.reference.clone(), item.stale))
            .collect()
    };
    let fresh = vec![
        ("groupe/projet!10".to_owned(), false),
        ("autre/depot!40".to_owned(), false),
    ];
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(shown(&report), fresh, "theirs first");

    for down in ["authored", "pin autre/depot!40", "detail 10", "notes 10"] {
        bench.gitlab.down = [down.to_owned()].into();
        let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
        assert_eq!(report.status, Status::Partial, "{down}");
        let stale_one = usize::from(down.ends_with("40"));
        let mut expected = fresh.clone();
        expected[stale_one].1 = true;
        assert_eq!(shown(&report), expected, "{down}");
        assert_eq!(report.attention[stale_one].problems.len(), 1, "{down}");
    }
    bench.gitlab.down.clear();
    assert_eq!(shown(&bench.scan(&orca, Some(BOT_A), Mode::Live)), fresh);

    // Gone from a listing that tells, resolved, or no longer followed: not shown.
    bench.gitlab.close(10);
    bench.gitlab.conflicts.clear();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(shown(&report), []);
    bench.gitlab.conflicts = [40].into();
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    bench.scope = Scope::default();
    bench.gitlab.down = ["authored".to_owned()].into();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(shown(&report), [], "the pin was removed, the MR closed");
}

#[test]
fn a_review_awaited_stays_shown_as_last_known_when_the_listing_fails() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.others = vec![(open(20, 5), Vec::new(), None)];
    bench.gitlab.reviews = vec![(open(20, 5), ReviewProgress::Awaiting)];
    let orca = available();
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    bench.gitlab.down = ["reviews".to_owned()].into();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.attention.len(), 1);
    assert!(report.attention[0].stale);
    bench.gitlab.down.clear();
    bench.gitlab.reviews.clear();
    assert_eq!(
        bench.scan(&orca, Some(BOT_A), Mode::Live).attention.len(),
        0
    );
}

#[test]
fn beyond_the_limit_the_report_counts_what_it_does_not_list_and_lists_theirs_first() {
    let mut bench = scoped(r#"{"projects":[{"path":"groupe/projet","everyone":true}]}"#);
    bench.gitlab.others = vec![(open(5, 5), Vec::new(), Some(failed(5)))];
    bench.gitlab.authored = (1000..1000 + ATTENTION_LIMIT as u64)
        .map(|id| (open(id, 1), Vec::new(), Some(failed(id))))
        .collect();
    let report = bench.scan(&FakeOrca::default(), None, Mode::DryRun);
    assert_eq!(report.attention_total, ATTENTION_LIMIT + 1);
    assert_eq!(report.attention.len(), ATTENTION_LIMIT);
    assert!(
        report
            .attention
            .iter()
            .all(|item| item.reference != "groupe/projet!5"),
        "the merge request of someone else comes last"
    );
}

// Archived projects.

fn asked_archiving(calls: &[String]) -> Vec<&str> {
    calls
        .iter()
        .filter(|call| call.starts_with("archived "))
        .map(String::as_str)
        .collect()
}

fn read_any_of(calls: &[String], ids: &[u64]) -> Vec<String> {
    ids.iter().flat_map(|id| reads_of(calls, *id)).collect()
}

fn references(report: &ScanReport) -> Vec<&str> {
    report
        .attention
        .iter()
        .map(|item| item.reference.as_str())
        .collect()
}

#[test]
fn a_merge_request_archived_while_another_listing_of_it_fails_is_not_shown() {
    let mut bench = scoped(r#"{"pins":["autre/depot!30"]}"#);
    bench
        .gitlab
        .authored
        .push((open_in(30, 1, "autre/depot"), vec![], Some(failed(8))));
    let orca = available();
    bench.scan(&orca, None, Mode::Live);
    let report = bench.scan(&orca, None, Mode::Live);
    assert_eq!(references(&report), ["autre/depot!30"]);

    // Its own listing fails, which alone would keep it as last known.
    bench.gitlab.archived = [9].into();
    bench.gitlab.down = ["authored".into()].into();
    let report = bench.scan(&orca, None, Mode::Live);
    assert_eq!(report.status, Status::Partial);
    assert_eq!(references(&report), Vec::<&str>::new());
    assert_eq!(report.attention_total, 0);
}

#[test]
fn an_archived_project_is_hidden_everywhere_then_comes_back_silently() {
    let mut bench = scoped(r#"{"pins":["autre/depot!40"]}"#);
    bench.gitlab.others = vec![(open_in(40, 5, "autre/depot"), vec![note(400)], None)];
    bench
        .gitlab
        .authored
        .push((open_in(30, 1, "autre/depot"), vec![note(300)], None));
    bench.gitlab.reviews = vec![(open_in(20, 5, "autre/depot"), ReviewProgress::Awaiting)];
    let orca = available();
    let report = bench.scan(&orca, None, Mode::Live);
    assert_eq!(
        headlines(&report),
        [vec!["demande de review"], vec!["1 nouveau commentaire"]]
    );
    bench.gitlab.others[0].1.push(note(401));
    bench.gitlab.others[0].2 = Some(failed(8));
    let report = bench.scan(&orca, None, Mode::Live);
    assert_eq!(report.pending, 3, "the news of 40 waits with the others");
    assert_eq!(
        references(&report),
        ["autre/depot!20", "autre/depot!40"],
        "theirs first"
    );

    // Archived, with news meanwhile: nothing is read, shown, counted or sent, waiting or not.
    bench.gitlab.archived = [9].into();
    bench.gitlab.others[0].1.push(note(402));
    bench.gitlab.authored[1].1.push(note(301));
    bench.gitlab.take_calls();
    for mode in [Mode::DryRun, Mode::Live, Mode::Live] {
        let report = bench.scan(&orca, Some(BOT_A), mode);
        assert_eq!(report.status, Status::Ok, "{mode:?}");
        assert_eq!(report.alerts.len(), 0, "{mode:?}");
        assert_eq!(report.pending, 0, "{mode:?}");
        assert_eq!(
            (report.authored, report.reviews, report.followed),
            (1, 0, 0),
            "{mode:?}"
        );
        assert_eq!(
            (report.attention.len(), report.attention_total),
            (0, 0),
            "{mode:?}"
        );
        let calls = bench.gitlab.take_calls();
        assert_eq!(asked_archiving(&calls), ["archived 9"], "once: {calls:?}");
        assert_eq!(read_any_of(&calls, &[20, 30, 40]), Vec::<String>::new());
    }
    assert_eq!(orca.take_sent(), []);

    // Active again: what came while hidden is history, what is wrong now is shown.
    bench.gitlab.archived.clear();
    bench.gitlab.others[0].1.push(note(403));
    bench.gitlab.authored[1].1.push(note(302));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.alerts.len()), (Status::Ok, 0));
    assert_eq!(
        (report.authored, report.reviews, report.followed),
        (2, 1, 1)
    );
    assert_eq!(references(&report), ["autre/depot!20", "autre/depot!40"]);
    assert_eq!(report.attention[1].problems, ["pipeline 8 en échec"]);
    let calls = bench.gitlab.take_calls();
    assert_eq!(
        asked_archiving(&calls),
        Vec::<&str>::new(),
        "the listings tell"
    );
    assert_eq!(orca.take_sent(), []);

    bench.gitlab.others[0].1.push(note(404));
    bench.gitlab.authored[1].1.push(note(303));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(
        headlines(&report),
        [vec!["1 nouveau commentaire"], vec!["1 nouveau commentaire"]]
    );
    assert_eq!(orca.take_sent().len(), 2);
}

#[test]
fn including_archived_projects_again_shows_them_silently_and_asks_nothing() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.archived = [9].into();
    bench.gitlab.projects = PROJECTS.into();
    bench.gitlab.authored.push((
        open_in(30, 1, "autre/depot"),
        vec![note(300)],
        Some(failed(3)),
    ));
    bench.gitlab.reviews = vec![(open_in(20, 5, "autre/depot"), ReviewProgress::Awaiting)];
    let orca = available();
    bench.gitlab.take_calls();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(
        (report.alerts.len(), report.authored, report.reviews),
        (0, 1, 0)
    );
    let calls = bench.gitlab.take_calls();
    assert_eq!(calls[..2], ["authored", "reviews"]);
    assert!(calls.contains(&"merged".to_owned()));
    assert_eq!(asked_archiving(&calls), Vec::<&str>::new());

    // Never seen until now, however new their ids: history.
    bench.scope = r#"{"excludeArchived":false}"#.parse().unwrap();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.alerts.len()), (Status::Ok, 0));
    assert_eq!((report.authored, report.reviews), (2, 1));
    assert_eq!(references(&report), ["autre/depot!20", "autre/depot!30"]);
    let calls = bench.gitlab.take_calls();
    assert_eq!(
        calls[..3],
        ["authored +archived", "authored", "reviews +archived"],
        "said explicitly, whatever the default, and compared once"
    );
    assert!(calls.contains(&"merged +archived".to_owned()));
    assert_eq!(asked_archiving(&calls), Vec::<&str>::new());
    bench.gitlab.authored[1].1.push(note(301));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(headlines(&report), [["1 nouveau commentaire"]]);

    // Left out again, then included again: what came meanwhile is history.
    bench.scope = Scope::default();
    bench.gitlab.authored[1].1.push(note(302));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.alerts.len(), report.attention.len()), (0, 0));
    assert_eq!(
        asked_archiving(&bench.gitlab.take_calls()),
        ["archived 9"],
        "once for both"
    );
    bench.scope = r#"{"excludeArchived":false}"#.parse().unwrap();
    bench.gitlab.authored[1].1.push(note(303));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.alerts.len(), 0);
    assert_eq!(references(&report), ["autre/depot!20", "autre/depot!30"]);
    bench.gitlab.authored[1].1.push(note(304));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(headlines(&report), [["1 nouveau commentaire"]]);
    assert_eq!(orca.take_sent().len(), 2);
}

#[test]
fn a_project_whose_archiving_cannot_be_told_keeps_its_last_state_and_tells_nothing() {
    let mut bench = scoped(r#"{"pins":["autre/depot!40"]}"#);
    bench.gitlab.others = vec![(open_in(40, 5, "autre/depot"), vec![note(400)], None)];
    bench
        .gitlab
        .authored
        .push((open_in(5, 1, "autre/depot"), Vec::new(), Some(failed(5))));
    let orca = available();
    let report = bench.scan(&orca, None, Mode::Live);
    assert_eq!(
        report.alerts.len(),
        0,
        "5 is older than the last one listed"
    );
    assert_eq!(references(&report), ["autre/depot!5"]);
    bench.gitlab.others[0].1.push(note(401));
    assert_eq!(bench.scan(&orca, None, Mode::Live).pending, 1);

    // Archived, but GitLab cannot say so: nothing is taken for gone, nothing is told.
    bench.gitlab.archived = [9].into();
    bench.gitlab.down = ["archived 9".to_owned()].into();
    bench.gitlab.others[0].1.push(note(402));
    bench.gitlab.take_calls();
    let report = bench.scan(&orca, Some(BOT_A), Mode::DryRun);
    assert_eq!(report.alerts[0].delivery, Delivery::Pending);
    assert!(report.alerts[0].message.is_none());
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Partial);
    assert_eq!(
        (report.pending, report.alerts[0].delivery),
        (1, Delivery::Pending)
    );
    assert!(report.errors[0].starts_with("archivage du projet 9 : "));
    assert_eq!(references(&report), ["autre/depot!5"]);
    assert!(report.attention[0].stale);
    assert_eq!(report.followed, 0);
    let calls = bench.gitlab.take_calls();
    assert_eq!(read_any_of(&calls, &[5, 40]), Vec::<String>::new());
    assert_eq!(orca.take_sent(), []);

    // Told active: the news kept waiting goes, with what came meanwhile.
    bench.gitlab.archived.clear();
    bench.gitlab.down.clear();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Ok);
    assert_eq!(headlines(&report), [["2 nouveaux commentaires"]]);
    assert_eq!(orca.take_sent().len(), 1);

    // Told archived at last: the news kept waiting is dropped.
    bench.gitlab.others[0].1.push(note(403));
    assert_eq!(bench.scan(&orca, None, Mode::Live).pending, 1);
    bench.gitlab.archived = [9].into();
    bench.gitlab.down = ["archived 9".to_owned()].into();
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).pending, 1);
    bench.gitlab.down.clear();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.pending), (Status::Ok, 0));
    assert_eq!(report.attention.len(), 0);
    assert_eq!(orca.take_sent(), []);
}

#[test]
fn an_archived_project_followed_for_everyone_is_not_listed_until_it_comes_back() {
    let mut bench = scoped(r#"{"projects":[{"path":"autre/depot","everyone":true}]}"#);
    bench.gitlab.others = vec![(open_in(40, 5, "autre/depot"), vec![note(400)], None)];
    let orca = available();
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).followed, 1);

    bench.gitlab.archived = [9].into();
    bench.gitlab.others[0].1.push(note(401));
    bench.gitlab.take_calls();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(
        (report.status, report.alerts.len(), report.followed),
        (Status::Ok, 0, 0)
    );
    let calls = bench.gitlab.take_calls();
    assert_eq!(asked_archiving(&calls), ["archived 9"]);
    assert!(
        calls.iter().all(|call| !call.starts_with("open ")),
        "{calls:?}"
    );

    bench.gitlab.archived.clear();
    bench.gitlab.others[0].1.push(note(402));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.alerts.len(), report.followed), (0, 1));
    bench.gitlab.others[0].1.push(note(403));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(headlines(&report), [["1 nouveau commentaire"]]);
}

#[test]
fn the_last_reading_of_a_merge_in_a_project_since_archived_is_given_up() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.projects = PROJECTS.into();
    bench
        .gitlab
        .authored
        .push((open_in(5, 1, "autre/depot"), vec![note(50)], None));
    let orca = available();
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    bench.gitlab.authored[1].1.push(note(51));
    bench.gitlab.close(5);
    bench.gitlab.merged_ids.insert(5);
    bench.gitlab.merged.push(MergedMr {
        mr: open_in(5, 1, "autre/depot").mr,
        merged_at: Some(at(90)),
        updated_at: at(90),
    });
    bench.gitlab.down = ["notes 5".to_owned()].into();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(headlines(&report), [["fusionnée"]]);

    bench.gitlab.archived = [9].into();
    bench.gitlab.down.clear();
    bench.gitlab.take_calls();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.alerts.len()), (Status::Ok, 0));
    let calls = bench.gitlab.take_calls();
    assert_eq!(asked_archiving(&calls), ["archived 9"]);
    assert_eq!(reads_of(&calls, 5), Vec::<String>::new());
    bench.gitlab.archived.clear();
    for _ in 0..2 {
        bench.scan(&orca, Some(BOT_A), Mode::Live);
        assert_eq!(
            reads_of(&bench.gitlab.take_calls(), 5),
            Vec::<String>::new()
        );
    }
    assert_eq!(orca.take_sent().len(), 1, "the merge alone");
}

/// A merge of the user's in `autre/depot`, project 9, at `minute`.
fn merged_elsewhere(id: u64, minute: u32) -> MergedMr {
    MergedMr {
        mr: open_in(id, 1, "autre/depot").mr,
        merged_at: Some(at(minute)),
        updated_at: at(minute),
    }
}

fn alerted(report: &ScanReport) -> Vec<&str> {
    report
        .alerts
        .iter()
        .map(|alert| alert.reference.as_str())
        .collect()
}

#[test]
fn including_archived_projects_again_still_tells_what_is_new_in_active_ones() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.projects = PROJECTS.into();
    bench.gitlab.archived = [9].into();
    bench.gitlab.authored.push((
        open_in(30, 1, "autre/depot"),
        vec![note(300)],
        Some(failed(3)),
    ));
    bench.gitlab.reviews = vec![(open_in(20, 5, "autre/depot"), ReviewProgress::Awaiting)];
    let orca = available();
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);

    // Meanwhile, in the active project: a review request, and a new merge request of the user's
    // already commented. Archived projects are included again in the same scan.
    bench
        .gitlab
        .reviews
        .push((open(21, 5), ReviewProgress::Awaiting));
    bench
        .gitlab
        .authored
        .push((open(31, 1), vec![note(310)], None));
    bench.scope = r#"{"excludeArchived":false}"#.parse().unwrap();
    // The review requests cannot be told apart yet: they wait, the rest goes on.
    bench.gitlab.down = ["reviews".to_owned()].into();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Partial);
    assert_eq!(alerted(&report), ["groupe/projet!31"]);
    assert_eq!(headlines(&report), [["1 nouveau commentaire"]]);

    bench.gitlab.down.clear();
    bench.gitlab.take_calls();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Ok);
    assert_eq!(alerted(&report), ["groupe/projet!21"]);
    assert_eq!(headlines(&report), [["demande de review"]]);
    assert_eq!(
        references(&report),
        ["autre/depot!20", "groupe/projet!21", "autre/depot!30"],
        "what was hidden is shown, untold"
    );
    let calls = bench.gitlab.take_calls();
    assert!(calls.contains(&"reviews".to_owned()), "compared: {calls:?}");
    assert!(!calls.contains(&"authored".to_owned()), "compared already");

    // Compared once: the next scans list as usual and tell what comes.
    bench.gitlab.authored[1].1.push(note(301));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(alerted(&report), ["autre/depot!30"]);
    let calls = bench.gitlab.take_calls();
    for listing in ["authored", "reviews", "merged"] {
        assert!(!calls.contains(&listing.to_owned()), "{calls:?}");
    }
    assert_eq!(orca.take_sent().len(), 3);
}

#[test]
fn a_merge_hidden_by_archiving_is_history_once_archived_projects_are_included_again() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.projects = PROJECTS.into();
    bench.gitlab.archived = [9].into();
    let orca = available();
    bench.scan(&orca, Some(BOT_A), Mode::Live);
    // Merged since the last merge known, in a project archived before any scan saw it.
    bench
        .gitlab
        .past
        .push((open_in(5, 1, "autre/depot"), vec![note(50)], None));
    bench.gitlab.merged_ids.insert(5);
    bench.gitlab.merged.push(merged_elsewhere(5, 90));
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);

    // A real merge in the active project, as archived projects are included again; the listing
    // that tells them apart fails first, and the transition waits.
    bench.gitlab.merge(10, 95);
    bench.scope = r#"{"excludeArchived":false}"#.parse().unwrap();
    bench.gitlab.down = ["merged".to_owned()].into();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!((report.status, report.alerts.len()), (Status::Partial, 0));

    bench.gitlab.down.clear();
    bench.gitlab.take_calls();
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.status, Status::Ok);
    assert_eq!(alerted(&report), ["groupe/projet!10"]);
    assert_eq!(headlines(&report), [["fusionnée"]]);
    assert_eq!(
        reads_of(&bench.gitlab.take_calls(), 5),
        Vec::<String>::new(),
        "no last reading of what was hidden"
    );

    // Listed again within the overlap: still history, and still not read.
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.alerts.len(), 0);
    assert_eq!(
        reads_of(&bench.gitlab.take_calls(), 5),
        Vec::<String>::new()
    );
    assert_eq!(orca.take_sent().len(), 1, "the merge in the active project");
}

#[test]
fn a_merge_hidden_by_archiving_is_history_once_its_project_is_unarchived() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.projects = PROJECTS.into();
    bench
        .gitlab
        .authored
        .push((open_in(5, 1, "autre/depot"), vec![note(50)], None));
    let orca = available();
    bench.scan(&orca, Some(BOT_A), Mode::Live);

    // Archived, and merged meanwhile: hidden.
    bench.gitlab.archived = [9].into();
    bench.gitlab.close(5);
    bench.gitlab.merged_ids.insert(5);
    bench.gitlab.merged.push(merged_elsewhere(5, 90));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.alerts.len(), 0);
    assert_eq!(asked_archiving(&bench.gitlab.take_calls()), ["archived 9"]);

    // Unarchived, with a real merge in the active project in the same listing.
    bench.gitlab.archived.clear();
    bench.gitlab.merge(10, 95);
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(alerted(&report), ["groupe/projet!10"]);
    assert_eq!(headlines(&report), [["fusionnée"]]);
    assert_eq!(
        reads_of(&bench.gitlab.take_calls(), 5),
        Vec::<String>::new()
    );
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(report.alerts.len(), 0);
    assert_eq!(
        reads_of(&bench.gitlab.take_calls(), 5),
        Vec::<String>::new()
    );

    // Shown again by that merge alone, its merges are news from then on, even one opened and
    // merged between two scans.
    bench
        .gitlab
        .past
        .push((open_in(6, 1, "autre/depot"), Vec::new(), None));
    bench.gitlab.merged_ids.insert(6);
    bench.gitlab.merged.push(merged_elsewhere(6, 100));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(alerted(&report), ["autre/depot!6"]);
    assert_eq!(orca.take_sent().len(), 2);
}

#[test]
fn a_project_shown_again_by_an_open_merge_request_tells_its_merges() {
    let mut bench = Bench::after_baseline();
    bench.gitlab.projects = PROJECTS.into();
    bench
        .gitlab
        .authored
        .push((open_in(5, 1, "autre/depot"), Vec::new(), None));
    let orca = available();
    bench.scan(&orca, Some(BOT_A), Mode::Live);

    // Archived, and closed meanwhile: found archived, with no merge hidden.
    bench.gitlab.archived = [9].into();
    bench.gitlab.close(5);
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);
    assert_eq!(asked_archiving(&bench.gitlab.take_calls()), ["archived 9"]);

    // Unarchived: a merge request of the user's listed there shows it again.
    bench.gitlab.archived.clear();
    bench
        .gitlab
        .authored
        .push((open_in(6, 1, "autre/depot"), Vec::new(), None));
    assert_eq!(bench.scan(&orca, Some(BOT_A), Mode::Live).alerts.len(), 0);
    bench.gitlab.close(6);
    bench.gitlab.merged_ids.insert(6);
    bench.gitlab.merged.push(merged_elsewhere(6, 100));
    let report = bench.scan(&orca, Some(BOT_A), Mode::Live);
    assert_eq!(alerted(&report), ["autre/depot!6"]);
    assert_eq!(headlines(&report), [["fusionnée"]]);
}
