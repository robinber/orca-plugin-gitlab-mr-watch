//! Scans against an in-memory GitLab and Orca, with a real state folder.

use std::collections::BTreeSet;
use std::sync::Mutex;

use crate::domain::{
    MrId, MrIid, MrLink, MrRef, Note, NoteId, Pipeline, PipelineId, ProjectId, ReviewProgress, User,
};
use crate::orca::OrcaError;

use super::*;

const BOT_A: &str = "bot-a";
const BOT_B: &str = "bot-b";

#[derive(Default)]
struct FakeGitLab {
    authored: Vec<(OpenMr, Vec<Note>, Option<Pipeline>)>,
    reviews: Vec<(OpenMr, ReviewProgress)>,
    /// Requests that fail: `user`, `authored`, `reviews`, `notes 10`, `pipeline 10`, `progress 20`.
    down: BTreeSet<String>,
}

impl FakeGitLab {
    fn check(&self, request: String) -> Result<(), GitLabError> {
        if self.down.contains(&request) {
            Err(GitLabError::Refused {
                endpoint: request,
                reason: "HTTP 500".into(),
            })
        } else {
            Ok(())
        }
    }

    fn authored_mr(&self, mr: &MrRef) -> &(OpenMr, Vec<Note>, Option<Pipeline>) {
        self.authored
            .iter()
            .find(|(open, ..)| open.mr.id == mr.id)
            .unwrap()
    }
}

impl GitLab for FakeGitLab {
    fn current_user(&self) -> Result<User, GitLabError> {
        self.check("user".into()).map(|()| me())
    }

    fn authored_open(&self, author: UserId) -> Result<Vec<OpenMr>, GitLabError> {
        assert_eq!(author, me().id);
        self.check("authored".into())?;
        Ok(self
            .authored
            .iter()
            .map(|(open, ..)| open.clone())
            .collect())
    }

    fn review_requested_open(&self, reviewer: UserId) -> Result<Vec<OpenMr>, GitLabError> {
        assert_eq!(reviewer, me().id);
        self.check("reviews".into())?;
        Ok(self.reviews.iter().map(|(open, _)| open.clone()).collect())
    }

    fn notes(&self, mr: &MrRef) -> Result<Vec<Note>, GitLabError> {
        self.check(format!("notes {}", mr.id))?;
        Ok(self.authored_mr(mr).1.clone())
    }

    fn head_pipeline(&self, mr: &MrRef) -> Result<Option<Pipeline>, GitLabError> {
        self.check(format!("pipeline {}", mr.id))?;
        Ok(self.authored_mr(mr).2.clone())
    }

    fn review_progress(
        &self,
        mr: &MrRef,
        _: UserId,
    ) -> Result<Option<ReviewProgress>, GitLabError> {
        self.check(format!("progress {}", mr.id))?;
        Ok(self
            .reviews
            .iter()
            .find(|(open, _)| open.mr.id == mr.id)
            .map(|(_, progress)| *progress))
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
    let address = format!("https://gitlab.example/groupe/projet/-/merge_requests/{id}");
    OpenMr {
        mr: MrRef {
            id: MrId(id),
            iid: MrIid(id),
            project_id: ProjectId(3),
            link: MrLink::parse(&address, &host(), MrIid(id)),
        },
        author: UserId(author),
    }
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
    cancel: Cancel,
}

impl Bench {
    /// One authored merge request (10), already scanned once.
    fn after_baseline() -> Self {
        let bench = Self {
            dir: tempfile::tempdir().unwrap(),
            gitlab: FakeGitLab {
                authored: vec![(open(10, 1), vec![note(100)], None)],
                ..FakeGitLab::default()
            },
            cancel: Cancel::default(),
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
        Scan {
            gitlab: &self.gitlab,
            orca,
            host: &host(),
            state_dir: self.dir.path(),
            bot: bot.as_ref(),
            mode,
            now_ms: 1_000,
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

const FIXTURE: &str = include_str!("../../tests/fixtures/state-v1.json");

/// A state version 0.1.0 left: MR 10 and 20 attempted, then one more comment on MR 10.
fn upgrading() -> Bench {
    let bench = Bench {
        dir: tempfile::tempdir().unwrap(),
        gitlab: FakeGitLab {
            authored: vec![(open(10, 1), vec![note(100), note(101)], Some(failed(7)))],
            reviews: vec![(open(20, 5), ReviewProgress::Awaiting)],
            ..FakeGitLab::default()
        },
        cancel: Cancel::default(),
    };
    let folder = bench.dir.path().join("gitlab.example/1");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("state.json"), FIXTURE).unwrap();
    bench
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
        cancel: Cancel::default(),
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
