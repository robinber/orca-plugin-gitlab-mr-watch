//! Read-only GitLab access through `glab api`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::domain::{
    Approval, Host, Label, MergedMr, MrDetail, MrId, MrIid, MrLink, MrRef, MrState, Note, NoteId,
    OpenMr, Pin, PinnedMr, Pipeline, ProjectId, ProjectPath, Reviewer, User, UserId,
};
use crate::process::{self, RunError, Runner};
use crate::scope::Archived;
use crate::timestamp::Timestamp;

const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// What the watcher reads from GitLab.
///
/// The listings across projects leave out those of archived projects exactly when `archived`
/// says so, whatever the default of the instance. The others hold them all: whether a project
/// is archived is then asked with [`GitLab::project_archived`].
pub(crate) trait GitLab: Sync {
    fn current_user(&self) -> Result<User, GitLabError>;
    fn authored_open(&self, author: UserId, archived: Archived)
    -> Result<Vec<OpenMr>, GitLabError>;
    fn review_requested_open(
        &self,
        reviewer: UserId,
        archived: Archived,
    ) -> Result<Vec<OpenMr>, GitLabError>;
    /// The hundred updated last, at most, starting with the latest update.
    fn merged_updated_last(
        &self,
        author: UserId,
        archived: Archived,
    ) -> Result<Vec<MergedMr>, GitLabError>;
    /// All those updated at `from` or later.
    fn merged_updated_from(
        &self,
        author: UserId,
        from: Timestamp,
        archived: Archived,
    ) -> Result<Vec<MergedMr>, GitLabError>;
    fn project_id(&self, path: &ProjectPath) -> Result<ProjectId, GitLabError>;
    /// Whether `project` is archived; an answer that does not say is an error, not a no.
    fn project_archived(&self, project: ProjectId) -> Result<bool, GitLabError>;
    /// The open merge requests of everyone in `project`, with `label` when one is given.
    fn project_open(
        &self,
        project: ProjectId,
        label: Option<&Label>,
    ) -> Result<Vec<OpenMr>, GitLabError>;
    fn pinned(&self, pin: &Pin) -> Result<PinnedMr, GitLabError>;
    fn notes(&self, mr: &MrRef) -> Result<Vec<Note>, GitLabError>;
    fn approvals(&self, mr: &MrRef) -> Result<Vec<Approval>, GitLabError>;
    fn detail(&self, mr: &MrRef) -> Result<MrDetail, GitLabError>;
    fn reviewers(&self, mr: &MrRef) -> Result<Vec<Reviewer>, GitLabError>;
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum GitLabError {
    #[error("GitLab request `{endpoint}` did not run")]
    Run {
        endpoint: String,
        #[source]
        source: RunError,
    },
    #[error("GitLab request `{endpoint}` failed: {reason}")]
    Refused { endpoint: String, reason: String },
    #[error("GitLab answered `{endpoint}` with unexpected data")]
    Decode {
        endpoint: String,
        #[source]
        source: serde_json::Error,
    },
    #[error("GitLab answered `{endpoint}` with another merge request")]
    Mismatch { endpoint: String },
    #[error("GitLab did not tell whether the project of `{endpoint}` is archived")]
    Untold { endpoint: String },
}

/// [`GitLab`] over the `glab` executable and the account it is signed in with.
#[derive(Debug)]
pub(crate) struct GlabClient {
    program: PathBuf,
    host: Host,
    runner: Runner,
}

impl GlabClient {
    pub(crate) fn new(program: PathBuf, host: Host, runner: Runner) -> Self {
        Self {
            program,
            host,
            runner,
        }
    }

    fn one<T: DeserializeOwned>(&self, endpoint: String) -> Result<T, GitLabError> {
        let body = self.get(&endpoint, &[])?;
        serde_json::from_slice(&body).map_err(|source| GitLabError::Decode { endpoint, source })
    }

    fn all<T: DeserializeOwned>(&self, endpoint: String) -> Result<Vec<T>, GitLabError> {
        let body = self.get(&endpoint, &["--paginate", "--output", "ndjson"])?;
        parse_pages(&body).map_err(|source| GitLabError::Decode { endpoint, source })
    }

    fn open(&self, endpoint: String) -> Result<Vec<OpenMr>, GitLabError> {
        let listed = self.all::<MrDto>(endpoint)?;
        Ok(listed
            .into_iter()
            .map(|dto| OpenMr {
                author: dto.author.id,
                mr: dto.into_mr_ref(&self.host),
            })
            .collect())
    }

    fn merged(&self, listed: Vec<MergedMrDto>) -> Vec<MergedMr> {
        listed
            .into_iter()
            .filter_map(|dto| dto.into_merged_mr(&self.host))
            .collect()
    }

    /// Reads `endpoint`, trying once more when it fails: a read is safe to repeat, and one reset
    /// connection among dozens should not leave a scan incomplete.
    fn get(&self, endpoint: &str, options: &[&str]) -> Result<Vec<u8>, GitLabError> {
        match self.get_once(endpoint, options) {
            Err(GitLabError::Refused { .. }) => self.get_once(endpoint, options),
            result => result,
        }
    }

    fn get_once(&self, endpoint: &str, options: &[&str]) -> Result<Vec<u8>, GitLabError> {
        let args = ["api", "--hostname", self.host.as_str(), "--method", "GET"]
            .into_iter()
            .chain(options.iter().copied())
            .chain([endpoint])
            .map(OsString::from);
        let mut command = process::command(&self.program, args);
        command
            .env("GLAB_CHECK_UPDATE", "false")
            .env("GLAB_SEND_TELEMETRY", "false")
            .env("NO_PROMPT", "1");
        let output = self
            .runner
            .run(command, None, CALL_TIMEOUT)
            .map_err(|source| GitLabError::Run {
                endpoint: endpoint.to_owned(),
                source,
            })?;
        if output.status.success() {
            Ok(output.stdout)
        } else {
            Err(GitLabError::Refused {
                endpoint: endpoint.to_owned(),
                reason: process::failure_reason(&output),
            })
        }
    }
}

impl GitLab for GlabClient {
    fn current_user(&self) -> Result<User, GitLabError> {
        self.one("user".to_owned())
    }

    fn authored_open(
        &self,
        author: UserId,
        archived: Archived,
    ) -> Result<Vec<OpenMr>, GitLabError> {
        self.open(open_merge_requests("author_id", author, archived))
    }

    fn review_requested_open(
        &self,
        reviewer: UserId,
        archived: Archived,
    ) -> Result<Vec<OpenMr>, GitLabError> {
        self.open(open_merge_requests("reviewer_id", reviewer, archived))
    }

    fn merged_updated_last(
        &self,
        author: UserId,
        archived: Archived,
    ) -> Result<Vec<MergedMr>, GitLabError> {
        self.one(merged_merge_requests(
            author,
            archived,
            "per_page=100&order_by=updated_at&sort=desc",
        ))
        .map(|listed| self.merged(listed))
    }

    fn merged_updated_from(
        &self,
        author: UserId,
        from: Timestamp,
        archived: Archived,
    ) -> Result<Vec<MergedMr>, GitLabError> {
        let from = from.to_string().replace(':', "%3A");
        // Creation never changes, so a merge during the reading can only repeat an element.
        self.all(merged_merge_requests(
            author,
            archived,
            &format!("updated_after={from}&per_page=100&order_by=created_at&sort=asc"),
        ))
        .map(|listed| self.merged(listed))
    }

    fn project_id(&self, path: &ProjectPath) -> Result<ProjectId, GitLabError> {
        self.one::<IdDto<ProjectId>>(format!("projects/{}", path.encoded()))
            .map(|project| project.id)
    }

    fn project_archived(&self, project: ProjectId) -> Result<bool, GitLabError> {
        let endpoint = format!("projects/{project}");
        self.one::<ArchivedDto>(endpoint.clone())?
            .archived
            .ok_or(GitLabError::Untold { endpoint })
    }

    fn project_open(
        &self,
        project: ProjectId,
        label: Option<&Label>,
    ) -> Result<Vec<OpenMr>, GitLabError> {
        let label = label.map_or(String::new(), |label| {
            format!("&labels={}", label.encoded())
        });
        self.open(format!(
            "projects/{project}/merge_requests?state=opened{label}&per_page=100&order_by=created_at&sort=asc"
        ))
    }

    fn pinned(&self, pin: &Pin) -> Result<PinnedMr, GitLabError> {
        let endpoint = format!(
            "projects/{}/merge_requests/{}",
            pin.project.encoded(),
            pin.iid
        );
        let dto = self.one::<PinnedDto>(endpoint.clone())?;
        if dto.mr.iid != pin.iid {
            return Err(GitLabError::Mismatch { endpoint });
        }
        Ok(PinnedMr {
            detail: dto.detail.into_detail(),
            mr: dto.mr.into_mr_ref(&self.host),
        })
    }

    fn notes(&self, mr: &MrRef) -> Result<Vec<Note>, GitLabError> {
        let notes = self.all::<NoteDto>(format!(
            "{}/notes?per_page=100&order_by=created_at&sort=asc",
            merge_request(mr)
        ))?;
        Ok(notes.into_iter().map(NoteDto::into_note).collect())
    }

    fn approvals(&self, mr: &MrRef) -> Result<Vec<Approval>, GitLabError> {
        self.one::<ApprovalsDto>(format!("{}/approvals", merge_request(mr)))
            .map(ApprovalsDto::into_approvals)
    }

    fn detail(&self, mr: &MrRef) -> Result<MrDetail, GitLabError> {
        self.one::<MrDetailDto>(merge_request(mr))
            .map(MrDetailDto::into_detail)
    }

    fn reviewers(&self, mr: &MrRef) -> Result<Vec<Reviewer>, GitLabError> {
        let reviewers =
            self.all::<ReviewerDto>(format!("{}/reviewers?per_page=100", merge_request(mr)))?;
        Ok(reviewers
            .iter()
            .map(|entry| Reviewer::from_gitlab(entry.user.id, &entry.state))
            .collect())
    }
}

// Endpoints hold only literals, numeric ids and what the person typed, checked and encoded: GitLab
// text never reaches an argument.

fn open_merge_requests(filter: &str, user: UserId, archived: Archived) -> String {
    let non_archived = non_archived(archived);
    // A stable ascending order keeps pages from shifting when a merge request is created.
    format!(
        "merge_requests?scope=all&state=opened&{filter}={user}&{non_archived}&per_page=100&order_by=created_at&sort=asc"
    )
}

fn merged_merge_requests(author: UserId, archived: Archived, rest: &str) -> String {
    let non_archived = non_archived(archived);
    format!("merge_requests?scope=all&state=merged&author_id={author}&{non_archived}&{rest}")
}

/// Always said, since the default differs between instances and endpoints.
fn non_archived(archived: Archived) -> &'static str {
    match archived {
        Archived::Excluded => "non_archived=true",
        Archived::Included => "non_archived=false",
    }
}

fn merge_request(mr: &MrRef) -> String {
    format!("projects/{}/merge_requests/{}", mr.project_id, mr.iid)
}

/// Reads every page `glab --paginate` printed: one element per line, or one array per page.
fn parse_pages<T: DeserializeOwned>(body: &[u8]) -> Result<Vec<T>, serde_json::Error> {
    let mut items = Vec::new();
    for document in serde_json::Deserializer::from_slice(body).into_iter::<Value>() {
        match document? {
            Value::Array(page) => {
                for item in page {
                    items.push(serde_json::from_value(item)?);
                }
            }
            item => items.push(serde_json::from_value(item)?),
        }
    }
    Ok(items)
}

// These name only what the watcher uses: titles, descriptions and comments are never decoded.

#[derive(Deserialize)]
struct UserDto {
    id: UserId,
}

#[derive(Deserialize)]
struct IdDto<T> {
    id: T,
}

#[derive(Deserialize)]
struct ArchivedDto {
    #[serde(default)]
    archived: Option<bool>,
}

#[derive(Deserialize)]
struct MrDto {
    id: MrId,
    iid: MrIid,
    project_id: ProjectId,
    web_url: String,
    author: UserDto,
}

impl MrDto {
    fn into_mr_ref(self, host: &Host) -> MrRef {
        MrRef {
            id: self.id,
            iid: self.iid,
            project_id: self.project_id,
            link: MrLink::parse(&self.web_url, host, self.iid),
        }
    }
}

#[derive(Deserialize)]
struct MergedMrDto {
    #[serde(flatten)]
    mr: MrDto,
    state: String,
    merged_at: Option<Timestamp>,
    updated_at: Timestamp,
}

impl MergedMrDto {
    /// `None` unless GitLab says it is merged: a closed one is not.
    fn into_merged_mr(self, host: &Host) -> Option<MergedMr> {
        (self.state == "merged").then(|| MergedMr {
            mr: self.mr.into_mr_ref(host),
            merged_at: self.merged_at,
            updated_at: self.updated_at,
        })
    }
}

/// `approved` is not read: it may be true without any approval when no rule applies.
#[derive(Deserialize)]
struct ApprovalsDto {
    approved_by: Vec<ApprovalDto>,
}

#[derive(Deserialize)]
struct ApprovalDto {
    user: Option<UserDto>,
    approved_at: Option<Timestamp>,
}

impl ApprovalsDto {
    fn into_approvals(self) -> Vec<Approval> {
        self.approved_by
            .into_iter()
            .filter_map(|dto| {
                Some(Approval {
                    approver: dto.user?.id,
                    at: dto.approved_at,
                })
            })
            .collect()
    }
}

/// A state or check GitLab leaves out concludes nothing, rather than making the reading fail.
#[derive(Deserialize)]
struct MrDetailDto {
    author: Option<UserDto>,
    #[serde(default)]
    state: Option<String>,
    head_pipeline: Option<Pipeline>,
    #[serde(default)]
    merge_status: Option<String>,
    #[serde(default)]
    has_conflicts: Option<bool>,
    #[serde(default)]
    detailed_merge_status: Option<String>,
    #[serde(default)]
    blocking_discussions_resolved: Option<bool>,
}

impl MrDetailDto {
    fn into_detail(self) -> MrDetail {
        MrDetail {
            author: self.author.map(|author| author.id),
            state: self.state.as_deref().and_then(MrState::from_gitlab),
            pipeline: self.head_pipeline,
            conflict: MrDetail::conflict_from_gitlab(
                self.merge_status.as_deref(),
                self.has_conflicts,
                self.detailed_merge_status.as_deref(),
            ),
            blocking_discussions: MrDetail::blocking_from_gitlab(
                self.blocking_discussions_resolved,
                self.detailed_merge_status.as_deref(),
            ),
        }
    }
}

#[derive(Deserialize)]
struct PinnedDto {
    #[serde(flatten)]
    mr: PinnedMrDto,
    #[serde(flatten)]
    detail: MrDetailDto,
}

/// [`MrDto`] without its author, which [`MrDetailDto`] reads.
#[derive(Deserialize)]
struct PinnedMrDto {
    id: MrId,
    iid: MrIid,
    project_id: ProjectId,
    web_url: String,
}

impl PinnedMrDto {
    fn into_mr_ref(self, host: &Host) -> MrRef {
        MrRef {
            id: self.id,
            iid: self.iid,
            project_id: self.project_id,
            link: MrLink::parse(&self.web_url, host, self.iid),
        }
    }
}

#[derive(Deserialize)]
struct NoteDto {
    id: NoteId,
    author: Option<UserDto>,
    system: bool,
}

impl NoteDto {
    fn into_note(self) -> Note {
        Note {
            id: self.id,
            author: self.author.map(|author| author.id),
            system: self.system,
        }
    }
}

#[derive(Deserialize)]
struct ReviewerDto {
    user: UserDto,
    state: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    const MR: &str = r#"{"id":9,"iid":2,"project_id":4,"title":"T","web_url":"https://g/x","author":{"id":1,"username":"me"},"references":{"full":"a/b!2"},"extra":[1]}"#;

    #[test]
    fn pages_parse_as_lines_or_as_concatenated_arrays() {
        for body in [
            format!("{MR}\n{MR}\n"),
            format!("[{MR}][{MR}]"),
            format!("[{MR},{MR}]"),
        ] {
            let items: Vec<MrDto> = parse_pages(body.as_bytes()).unwrap();
            assert_eq!(items.len(), 2, "{body}");
        }
        assert!(parse_pages::<MrDto>(b"").unwrap().is_empty());
        assert!(parse_pages::<MrDto>(b"[]").unwrap().is_empty());
    }

    #[test]
    fn a_cut_page_is_an_error_not_a_short_list() {
        let body = format!("{MR}\n{}", &MR[..40]);
        assert!(parse_pages::<MrDto>(body.as_bytes()).is_err());
    }

    #[test]
    fn only_a_merge_request_gitlab_says_is_merged_counts_as_one() {
        let host: Host = "gitlab.example".parse().unwrap();
        let read = |changes: &str| {
            let body = format!("{},{changes}}}", MR.strip_suffix('}').unwrap());
            let dto: MergedMrDto = serde_json::from_str(&body)?;
            Ok::<_, serde_json::Error>(dto.into_merged_mr(&host))
        };
        let merged = read(
            r#""state":"merged","merged_at":"2001-09-09T03:46:40.000+02:00","updated_at":"2001-09-09T01:46:40Z","closed_at":null"#,
        )
        .unwrap()
        .unwrap();
        assert_eq!(merged.mr.id, MrId(9));
        assert_eq!(merged.merged_at, Some(merged.updated_at));
        for state in ["closed", "opened", "locked"] {
            let changes = format!(
                r#""state":"{state}","merged_at":null,"closed_at":"2001-09-09T01:46:40Z","updated_at":"2001-09-09T01:46:40Z""#
            );
            assert_eq!(read(&changes).unwrap(), None, "{state}");
        }
        assert!(read(r#""merged_at":null,"updated_at":"2001-09-09T01:46:40Z""#).is_err());
        assert!(
            read(r#""state":"merged","merged_at":"hier","updated_at":"2001-09-09T01:46:40Z""#)
                .is_err()
        );
    }

    #[test]
    fn approvals_are_those_of_a_person_not_a_satisfied_rule() {
        let read = |body: &str| {
            serde_json::from_str::<ApprovalsDto>(body).map(ApprovalsDto::into_approvals)
        };
        assert_eq!(read(r#"{"approved":true,"approved_by":[]}"#).unwrap(), []);
        let approvals = read(
            r#"{"approved":false,"approved_by":[
                {"user":{"id":5,"username":"u"},"approved_at":"2001-09-09T01:46:40.000Z"},
                {"user":{"id":6}},{"user":null}]}"#,
        )
        .unwrap();
        let seen: Vec<_> = approvals
            .iter()
            .map(|one| (one.approver.0, one.at.map(|at| at.to_string())))
            .collect();
        assert_eq!(
            seen,
            [(5, Some("2001-09-09T01:46:40.000Z".to_owned())), (6, None)]
        );
        assert!(read(r#"{"approved":true}"#).is_err());
    }

    fn detail(body: &str) -> MrDetail {
        serde_json::from_str::<MrDetailDto>(body)
            .unwrap()
            .into_detail()
    }

    #[test]
    fn merge_request_without_pipeline_or_state_decodes() {
        let read = detail(r#"{"head_pipeline":null}"#);
        assert_eq!(
            read,
            MrDetail {
                author: None,
                state: None,
                pipeline: None,
                conflict: None,
                blocking_discussions: None,
            }
        );
        let read = detail(
            r#"{"author":{"id":4},"state":"opened","title":"T","head_pipeline":{"id":7,"status":"failed","web_url":"https://g/p/7","sha":"a"}}"#,
        );
        assert!(read.pipeline.unwrap().has_failed());
        assert_eq!(
            (read.author, read.state),
            (Some(UserId(4)), Some(MrState::Opened))
        );
    }

    #[test]
    fn only_a_state_gitlab_settled_concludes() {
        for (state, expected) in [
            ("opened", Some(MrState::Opened)),
            ("merged", Some(MrState::Merged)),
            ("closed", Some(MrState::Closed)),
            ("locked", None),
            ("brand_new", None),
        ] {
            let body = format!(r#"{{"state":"{state}","head_pipeline":null}}"#);
            assert_eq!(detail(&body).state, expected, "{state}");
        }
    }

    #[test]
    fn a_conflict_counts_once_gitlab_checked_it() {
        let conflict =
            |fields: &str| detail(&format!(r#"{{"head_pipeline":null{fields}}}"#)).conflict;
        let checked = r#","merge_status":"cannot_be_merged","has_conflicts":true"#;
        assert_eq!(conflict(checked), Some(true));
        assert_eq!(
            conflict(r#","detailed_merge_status":"conflict""#),
            Some(true)
        );
        for cleared in [
            r#","merge_status":"can_be_merged","has_conflicts":false"#,
            r#","merge_status":"can_be_merged","detailed_merge_status":"ci_must_pass""#,
            r#","detailed_merge_status":"mergeable""#,
        ] {
            assert_eq!(conflict(cleared), Some(false), "{cleared}");
        }
        for unknown in [
            "",
            r#","merge_status":"unchecked","has_conflicts":false"#,
            r#","merge_status":"checking","has_conflicts":false"#,
            r#","merge_status":"cannot_be_merged_recheck","has_conflicts":true"#,
            r#","merge_status":"cannot_be_merged","has_conflicts":false"#,
            r#","has_conflicts":true"#,
            r#","detailed_merge_status":"checking""#,
            r#","detailed_merge_status":"ci_must_pass""#,
            r#","merge_status":"can_be_merged","detailed_merge_status":"conflict""#,
        ] {
            assert_eq!(conflict(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn blocking_discussions_count_only_when_gitlab_tells() {
        let blocking = |fields: &str| {
            detail(&format!(r#"{{"head_pipeline":null{fields}}}"#)).blocking_discussions
        };
        for confirmed in [
            r#","blocking_discussions_resolved":false"#,
            r#","detailed_merge_status":"discussions_not_resolved""#,
            r#","blocking_discussions_resolved":false,"detailed_merge_status":"not_approved""#,
            r#","blocking_discussions_resolved":false,"detailed_merge_status":"discussions_not_resolved""#,
        ] {
            assert_eq!(blocking(confirmed), Some(true), "{confirmed}");
        }
        for cleared in [
            r#","blocking_discussions_resolved":true"#,
            r#","blocking_discussions_resolved":true,"detailed_merge_status":"not_approved""#,
            r#","detailed_merge_status":"mergeable""#,
        ] {
            assert_eq!(blocking(cleared), Some(false), "{cleared}");
        }
        for unknown in [
            "",
            r#","blocking_discussions_resolved":null"#,
            r#","detailed_merge_status":"not_approved""#,
            r#","detailed_merge_status":"conflict""#,
            r#","detailed_merge_status":"checking""#,
            r#","blocking_discussions_resolved":true,"detailed_merge_status":"discussions_not_resolved""#,
            r#","blocking_discussions_resolved":false,"detailed_merge_status":"mergeable""#,
        ] {
            assert_eq!(blocking(unknown), None, "{unknown}");
        }
    }

    #[test]
    fn reviewers_tell_progress_and_requested_changes() {
        let reviewers: Vec<ReviewerDto> = parse_pages(
            br#"[{"user":{"id":5},"state":"requested_changes"},{"user":{"id":6},"state":"unreviewed"},{"user":{"id":7},"state":"reviewed"}]"#,
        )
        .unwrap();
        let read: Vec<Reviewer> = reviewers
            .iter()
            .map(|entry| Reviewer::from_gitlab(entry.user.id, &entry.state))
            .collect();
        let changes: Vec<bool> = read.iter().map(|one| one.requests_changes).collect();
        assert_eq!(changes, [true, false, false]);
        assert_eq!(read[1].progress, crate::domain::ReviewProgress::Awaiting);
        assert_eq!(read[0].progress, crate::domain::ReviewProgress::Submitted);
    }

    #[test]
    fn listings_across_projects_always_say_whether_archived_ones_count() {
        let user = UserId(1);
        let from = "2001-09-09T01:46:40Z".parse::<Timestamp>().unwrap();
        for (archived, said) in [
            (Archived::Excluded, "&non_archived=true&"),
            (Archived::Included, "&non_archived=false&"),
        ] {
            for endpoint in [
                open_merge_requests("author_id", user, archived),
                open_merge_requests("reviewer_id", user, archived),
                merged_merge_requests(user, archived, "per_page=100"),
                merged_merge_requests(user, archived, &from.to_string()),
            ] {
                assert_eq!(endpoint.matches("non_archived").count(), 1, "{endpoint}");
                assert!(endpoint.contains(said), "{endpoint}");
            }
        }
    }

    #[test]
    fn only_an_answer_that_says_archived_or_not_tells() {
        let read = |body: &str| serde_json::from_str::<ArchivedDto>(body).map(|dto| dto.archived);
        assert_eq!(read(r#"{"id":3,"archived":true}"#).unwrap(), Some(true));
        assert_eq!(read(r#"{"id":3,"archived":false}"#).unwrap(), Some(false));
        assert_eq!(read(r#"{"id":3}"#).unwrap(), None);
        assert_eq!(read(r#"{"id":3,"archived":null}"#).unwrap(), None);
        assert!(read(r#"{"id":3,"archived":"false"}"#).is_err());
    }

    #[test]
    fn a_pinned_merge_request_reads_its_ids_and_detail_at_once() {
        let body = format!(
            r#"{},"state":"merged","head_pipeline":null,"merge_status":"can_be_merged"}}"#,
            MR.strip_suffix('}').unwrap()
        );
        let dto: PinnedDto = serde_json::from_str(&body).unwrap();
        assert_eq!((dto.mr.id, dto.mr.iid), (MrId(9), MrIid(2)));
        let detail = dto.detail.into_detail();
        assert_eq!(detail.author, Some(UserId(1)));
        assert_eq!(detail.state, Some(MrState::Merged));
        assert_eq!(detail.conflict, Some(false));
        assert_eq!(detail.blocking_discussions, None);
    }
}
