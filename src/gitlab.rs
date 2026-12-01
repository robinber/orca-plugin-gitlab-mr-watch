//! Read-only GitLab access through `glab api`.

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::domain::{
    Host, MrId, MrIid, MrLink, MrRef, Note, NoteId, OpenMr, Pipeline, ProjectId, ReviewProgress,
    User, UserId,
};
use crate::process::{self, RunError, Runner};

const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// What the watcher reads from GitLab.
pub(crate) trait GitLab: Sync {
    fn current_user(&self) -> Result<User, GitLabError>;
    fn authored_open(&self, author: UserId) -> Result<Vec<OpenMr>, GitLabError>;
    fn review_requested_open(&self, reviewer: UserId) -> Result<Vec<OpenMr>, GitLabError>;
    fn notes(&self, mr: &MrRef) -> Result<Vec<Note>, GitLabError>;
    fn head_pipeline(&self, mr: &MrRef) -> Result<Option<Pipeline>, GitLabError>;
    /// `None` when the user is no longer among the reviewers.
    fn review_progress(
        &self,
        mr: &MrRef,
        reviewer: UserId,
    ) -> Result<Option<ReviewProgress>, GitLabError>;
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
            .map(|dto| dto.into_open_mr(&self.host))
            .collect())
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

    fn authored_open(&self, author: UserId) -> Result<Vec<OpenMr>, GitLabError> {
        self.open(open_merge_requests("author_id", author))
    }

    fn review_requested_open(&self, reviewer: UserId) -> Result<Vec<OpenMr>, GitLabError> {
        self.open(open_merge_requests("reviewer_id", reviewer))
    }

    fn notes(&self, mr: &MrRef) -> Result<Vec<Note>, GitLabError> {
        let notes = self.all::<NoteDto>(format!(
            "{}/notes?per_page=100&order_by=created_at&sort=asc",
            merge_request(mr)
        ))?;
        Ok(notes.into_iter().map(NoteDto::into_note).collect())
    }

    fn head_pipeline(&self, mr: &MrRef) -> Result<Option<Pipeline>, GitLabError> {
        self.one::<MrDetailDto>(merge_request(mr))
            .map(|detail| detail.head_pipeline)
    }

    fn review_progress(
        &self,
        mr: &MrRef,
        reviewer: UserId,
    ) -> Result<Option<ReviewProgress>, GitLabError> {
        let reviewers =
            self.all::<ReviewerDto>(format!("{}/reviewers?per_page=100", merge_request(mr)))?;
        Ok(reviewers
            .iter()
            .find(|entry| entry.user.id == reviewer)
            .map(|entry| ReviewProgress::from_gitlab(&entry.state)))
    }
}

// Endpoints hold only literals and numeric ids, so GitLab text never reaches an argument.

fn open_merge_requests(filter: &str, user: UserId) -> String {
    // A stable ascending order keeps pages from shifting when a merge request is created.
    format!(
        "merge_requests?scope=all&state=opened&{filter}={user}&per_page=100&order_by=created_at&sort=asc"
    )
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
struct MrDto {
    id: MrId,
    iid: MrIid,
    project_id: ProjectId,
    web_url: String,
    author: UserDto,
}

impl MrDto {
    fn into_open_mr(self, host: &Host) -> OpenMr {
        OpenMr {
            mr: MrRef {
                id: self.id,
                iid: self.iid,
                project_id: self.project_id,
                link: MrLink::parse(&self.web_url, host, self.iid),
            },
            author: self.author.id,
        }
    }
}

#[derive(Deserialize)]
struct MrDetailDto {
    head_pipeline: Option<Pipeline>,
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
    fn merge_request_without_pipeline_decodes() {
        let detail: MrDetailDto = serde_json::from_str(r#"{"head_pipeline":null}"#).unwrap();
        assert!(detail.head_pipeline.is_none());
        let detail: MrDetailDto = serde_json::from_str(
            r#"{"head_pipeline":{"id":7,"status":"failed","web_url":"https://g/p/7","sha":"a"}}"#,
        )
        .unwrap();
        assert!(detail.head_pipeline.unwrap().has_failed());
    }
}
