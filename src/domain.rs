//! Validated identities and the GitLab facts the watcher reasons about.
//!
//! Titles, comments and other text GitLab users write have no place in these types, so nothing
//! built from them can carry it. The one exception is a project path inside a checked [`MrLink`].

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::timestamp::Timestamp;

macro_rules! numeric_id {
    ($(#[$doc:meta])* $name:ident) => {
        $(#[$doc])*
        #[derive(
            Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
        )]
        #[serde(transparent)]
        pub(crate) struct $name(pub(crate) u64);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

numeric_id!(
    /// Instance-wide merge request id. GitLab allocates it in creation order.
    MrId
);
numeric_id!(
    /// Merge request number inside its project.
    MrIid
);
numeric_id!(ProjectId);
numeric_id!(UserId);
numeric_id!(NoteId);
numeric_id!(PipelineId);

/// A GitLab host, optionally with a port, as `glab --hostname` takes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Host {
    text: String,
    name: String,
    port: Option<u16>,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("`{0}` is not a GitLab host name such as gitlab.example.com")]
pub(crate) struct InvalidHost(String);

impl Host {
    pub(crate) fn as_str(&self) -> &str {
        &self.text
    }

    /// The host as one portable path component.
    pub(crate) fn directory_name(&self) -> String {
        self.text.replace(':', "_")
    }

    /// Whether both name the same server when a port left out means `default_port`.
    fn is_same_server(&self, other: &Self, default_port: u16) -> bool {
        self.name == other.name
            && self.port.unwrap_or(default_port) == other.port.unwrap_or(default_port)
    }
}

impl FromStr for Host {
    type Err = InvalidHost;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidHost(text.to_owned());
        let (name, port) = match text.split_once(':') {
            None => (text, None),
            Some((name, port)) => (name, Some(parse_port(port).ok_or_else(invalid)?)),
        };
        if name.len() <= 253 && name.split('.').all(is_dns_label) {
            Ok(Self {
                text: text.to_ascii_lowercase(),
                name: name.to_ascii_lowercase(),
                port,
            })
        } else {
            Err(invalid())
        }
    }
}

fn parse_port(text: &str) -> Option<u16> {
    // `u16::from_str` alone would take a leading `+`.
    let is_number = text.bytes().all(|byte| byte.is_ascii_digit());
    text.parse().ok().filter(|port| is_number && *port != 0)
}

fn is_dns_label(label: &str) -> bool {
    (1..=63).contains(&label.len())
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// Stable id of an Orca bot, as `orca bot list` reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct BotId(String);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("`{0}` is not an Orca bot id")]
pub(crate) struct InvalidBotId(String);

impl BotId {
    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl FromStr for BotId {
    type Err = InvalidBotId;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let is_valid = (1..=128).contains(&text.len())
            && !text.starts_with('-')
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'));
        if is_valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidBotId(text.to_owned()))
        }
    }
}

impl TryFrom<String> for BotId {
    type Error = InvalidBotId;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// The GitLab account `glab` is signed in with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct User {
    pub(crate) id: UserId,
    pub(crate) username: String,
}

/// What names a merge request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MrRef {
    pub(crate) id: MrId,
    pub(crate) iid: MrIid,
    pub(crate) project_id: ProjectId,
    /// `None` when GitLab gave an address that is not this merge request's page.
    pub(crate) link: Option<MrLink>,
}

impl MrRef {
    /// Short name for the user, such as `group/project!12`.
    pub(crate) fn label(&self) -> String {
        match &self.link {
            Some(link) => format!("{}!{}", link.project.0, self.iid),
            None => format!("projet {} !{}", self.project_id, self.iid),
        }
    }

    /// Address of its page on `host`.
    pub(crate) fn address(&self, host: &Host) -> Option<String> {
        self.link.as_ref().map(|link| {
            let scheme = match link.scheme {
                Scheme::Http => "http",
                Scheme::Https => "https",
            };
            format!(
                "{scheme}://{}/{}/-/merge_requests/{}",
                host.as_str(),
                link.project.0,
                self.iid
            )
        })
    }
}

/// The parts of a merge request's address that its ids and the configured host do not give.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct MrLink {
    scheme: Scheme,
    project: ProjectPath,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Scheme {
    Http,
    Https,
}

impl MrLink {
    /// Accepts only the page of merge request `iid` on `host`: no user name, query, fragment or
    /// escaped character.
    pub(crate) fn parse(address: &str, host: &Host, iid: MrIid) -> Option<Self> {
        let (scheme, rest) = match address.strip_prefix("https://") {
            Some(rest) => (Scheme::Https, rest),
            None => (Scheme::Http, address.strip_prefix("http://")?),
        };
        let (authority, path) = rest.split_once('/')?;
        let project = path.strip_suffix(&format!("/-/merge_requests/{iid}"))?;
        let default_port = match scheme {
            Scheme::Http => 80,
            Scheme::Https => 443,
        };
        let server = authority.parse::<Host>().ok()?;
        let project = project.parse().ok()?;
        server
            .is_same_server(host, default_port)
            .then_some(Self { scheme, project })
    }
}

/// `group/project` path in the characters GitLab allows.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct ProjectPath(String);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("this is not a GitLab project path such as group/project")]
pub(crate) struct InvalidProjectPath;

impl ProjectPath {
    /// The path as one segment of an API address: GitLab takes `group%2Fproject` for an id.
    pub(crate) fn encoded(&self) -> String {
        self.0.replace('/', "%2F")
    }

    /// Paths that differ only in case name the same project.
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.0.eq_ignore_ascii_case(&other.0)
    }
}

impl From<ProjectPath> for String {
    fn from(path: ProjectPath) -> Self {
        path.0
    }
}

impl fmt::Display for ProjectPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ProjectPath {
    type Err = InvalidProjectPath;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let is_segment = |segment: &str| {
            !segment.starts_with('-')
                && segment.bytes().any(|byte| byte.is_ascii_alphanumeric())
                && segment
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
        };
        let is_path = text.len() <= 1024 && text.contains('/') && text.split('/').all(is_segment);
        if is_path {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidProjectPath)
        }
    }
}

impl TryFrom<String> for ProjectPath {
    type Error = InvalidProjectPath;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// A merge request named by its project path and number, as a person pins it: `group/project!12`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct Pin {
    pub(crate) project: ProjectPath,
    pub(crate) iid: MrIid,
}

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("`{0}` is not a merge request such as group/project!12")]
pub(crate) struct InvalidPin(String);

impl Pin {
    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.iid == other.iid && self.project.is_same(&other.project)
    }
}

impl FromStr for Pin {
    type Err = InvalidPin;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let invalid = || InvalidPin(text.to_owned());
        let (project, iid) = text.rsplit_once('!').ok_or_else(invalid)?;
        let is_number = !iid.is_empty() && iid.bytes().all(|byte| byte.is_ascii_digit());
        let iid = iid.parse().ok().filter(|iid| is_number && *iid > 0);
        match (project.parse().ok(), iid) {
            (Some(project), Some(iid)) => Ok(Self {
                project,
                iid: MrIid(iid),
            }),
            _ => Err(invalid()),
        }
    }
}

impl TryFrom<String> for Pin {
    type Error = InvalidPin;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Pin> for String {
    fn from(pin: Pin) -> Self {
        pin.to_string()
    }
}

impl fmt::Display for Pin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}!{}", self.project, self.iid)
    }
}

/// A label name a person typed to narrow a listing. It goes to GitLab only, never to a bot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct Label(String);

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("a label has 1 to 255 characters, no comma and no control character")]
pub(crate) struct InvalidLabel;

impl Label {
    /// The label as a query value, every byte but the unreserved ones percent-encoded.
    pub(crate) fn encoded(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        let mut encoded = String::with_capacity(self.0.len());
        for byte in self.0.bytes() {
            if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
                encoded.push(char::from(byte));
            } else {
                encoded.push('%');
                for half in [byte >> 4, byte & 0x0f] {
                    encoded.push(char::from(HEX[usize::from(half)]));
                }
            }
        }
        encoded
    }
}

impl FromStr for Label {
    type Err = InvalidLabel;

    /// A comma would split the label in two: GitLab reads the filter as a list.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let is_valid = text.trim() == text
            && (1..=255).contains(&text.chars().count())
            && !text.contains(',')
            && !text.chars().any(char::is_control);
        if is_valid {
            Ok(Self(text.to_owned()))
        } else {
            Err(InvalidLabel)
        }
    }
}

impl TryFrom<String> for Label {
    type Error = InvalidLabel;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<Label> for String {
    fn from(label: Label) -> Self {
        label.0
    }
}

/// One open merge request as a listing returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OpenMr {
    pub(crate) mr: MrRef,
    pub(crate) author: UserId,
}

/// One merged merge request as a listing returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MergedMr {
    pub(crate) mr: MrRef,
    /// `None` for the moment between the merge and its dating, and for some imports.
    pub(crate) merged_at: Option<Timestamp>,
    pub(crate) updated_at: Timestamp,
}

/// A formal approval in force, whether or not a rule asked for it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Approval {
    pub(crate) approver: UserId,
    /// `None` on instances that do not date approvals.
    pub(crate) at: Option<Timestamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Note {
    pub(crate) id: NoteId,
    /// `None` when GitLab reports no author.
    pub(crate) author: Option<UserId>,
    /// Activity GitLab writes itself (pushes, label changes), not a comment.
    pub(crate) system: bool,
}

/// The merge request's head pipeline. Merged-result pipelines run on their own commit, so the
/// pipeline id identifies it, not the branch commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Pipeline {
    pub(crate) id: PipelineId,
    pub(crate) status: String,
}

impl Pipeline {
    pub(crate) fn has_failed(&self) -> bool {
        self.status == "failed"
    }
}

/// The life of a merge request as GitLab states it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MrState {
    Opened,
    Merged,
    Closed,
}

impl MrState {
    /// `None` for `locked`, the short moment of a merge, and for states this version does not
    /// know: neither concludes anything.
    pub(crate) fn from_gitlab(state: &str) -> Option<Self> {
        match state {
            "opened" => Some(Self::Opened),
            "merged" => Some(Self::Merged),
            "closed" => Some(Self::Closed),
            _ => None,
        }
    }
}

/// What a reading of one merge request tells, beyond its comments and approvals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MrDetail {
    /// `None` when GitLab reports no author.
    pub(crate) author: Option<UserId>,
    /// `None` when GitLab gave a state that concludes nothing.
    pub(crate) state: Option<MrState>,
    pub(crate) pipeline: Option<Pipeline>,
    /// `Some` only once GitLab has checked: a pending or contradictory check says nothing.
    pub(crate) conflict: Option<bool>,
    /// Whether discussions the project requires resolved still hold the merge back. `Some` only
    /// when GitLab says so: a missing or contradictory answer says nothing.
    pub(crate) blocking_discussions: Option<bool>,
}

impl MrDetail {
    /// Reads GitLab's mergeability fields. `has_conflicts` is false until `merge_status` is
    /// `cannot_be_merged`, so it alone never proves the absence of a conflict.
    pub(crate) fn conflict_from_gitlab(
        merge_status: Option<&str>,
        has_conflicts: Option<bool>,
        detailed_merge_status: Option<&str>,
    ) -> Option<bool> {
        let confirmed = (merge_status == Some("cannot_be_merged") && has_conflicts == Some(true))
            || detailed_merge_status == Some("conflict");
        let cleared =
            merge_status == Some("can_be_merged") || detailed_merge_status == Some("mergeable");
        match (confirmed, cleared) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => None,
        }
    }

    /// Reads whether unresolved discussions block the merge. `blocking_discussions_resolved` is
    /// true when the project does not require them resolved, so false always means a blocking
    /// one. `detailed_merge_status` names only the first check that fails, so another failing
    /// check never clears them; `mergeable` does, as every check passed.
    pub(crate) fn blocking_from_gitlab(
        blocking_discussions_resolved: Option<bool>,
        detailed_merge_status: Option<&str>,
    ) -> Option<bool> {
        let confirmed = blocking_discussions_resolved == Some(false)
            || detailed_merge_status == Some("discussions_not_resolved");
        let cleared = blocking_discussions_resolved == Some(true)
            || detailed_merge_status == Some("mergeable");
        match (confirmed, cleared) {
            (true, false) => Some(true),
            (false, true) => Some(false),
            _ => None,
        }
    }
}

/// A pinned merge request, read whole in one request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PinnedMr {
    pub(crate) mr: MrRef,
    pub(crate) detail: MrDetail,
}

/// A reviewer of a merge request and where their review stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Reviewer {
    pub(crate) user: UserId,
    pub(crate) progress: ReviewProgress,
    /// They asked for changes, and have not reviewed again since.
    pub(crate) requests_changes: bool,
}

impl Reviewer {
    pub(crate) fn from_gitlab(user: UserId, state: &str) -> Self {
        Self {
            user,
            progress: ReviewProgress::from_gitlab(state),
            requests_changes: state == "requested_changes",
        }
    }
}

/// Where the user's review of a merge request stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReviewProgress {
    /// Nothing submitted since the review was last requested.
    Awaiting,
    /// Started but not submitted.
    Started,
    /// Submitted: reviewed, approved, unapproved or changes requested.
    Submitted,
}

impl ReviewProgress {
    /// Maps a GitLab reviewer state. Unknown states count as submitted work, so a state this
    /// version does not know can never be mistaken for a fresh request.
    pub(crate) fn from_gitlab(state: &str) -> Self {
        match state {
            "unreviewed" => Self::Awaiting,
            "review_started" => Self::Started,
            _ => Self::Submitted,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_accepts_names_and_ports() {
        for text in ["gitlab.com", "gitlab.sub.example.com", "localhost:8443"] {
            assert_eq!(text.parse::<Host>().unwrap().as_str(), text);
        }
        assert_eq!(
            "localhost:8443".parse::<Host>().unwrap().directory_name(),
            "localhost_8443"
        );
    }

    #[test]
    fn host_rejects_anything_else() {
        for text in [
            "",
            "-x",
            "--help",
            "https://gitlab.com",
            "gitlab.com/group",
            "gitlab..com",
            "..",
            "gitlab.com:0",
            "gitlab.com:",
            "gitlab.com:+443",
            "gitlab.com:99999",
            "a b",
            "é.fr",
        ] {
            assert!(text.parse::<Host>().is_err(), "{text:?} was accepted");
        }
    }

    #[test]
    fn bot_id_rejects_option_like_and_spaced_text() {
        assert!(
            "00000000-0000-4000-8000-000000000001"
                .parse::<BotId>()
                .is_ok()
        );
        for text in ["", "-x", "a b", "a;b", "a/b", "nom:x"] {
            assert!(text.parse::<BotId>().is_err(), "{text:?} was accepted");
        }
    }

    fn address(text: &str, host: &str) -> Option<String> {
        let host = host.parse().unwrap();
        let mr = MrRef {
            id: MrId(1),
            iid: MrIid(12),
            project_id: ProjectId(3),
            link: MrLink::parse(text, &host, MrIid(12)),
        };
        mr.address(&host)
    }

    #[test]
    fn links_are_rebuilt_for_the_configured_instance() {
        for (text, host, expected) in [
            (
                "https://git.example/g/sub_g/p.x-1/-/merge_requests/12",
                "git.example",
                "https://git.example/g/sub_g/p.x-1/-/merge_requests/12",
            ),
            (
                "https://GIT.example:443/g/p/-/merge_requests/12",
                "git.example",
                "https://git.example/g/p/-/merge_requests/12",
            ),
            (
                "http://localhost:8080/g/p/-/merge_requests/12",
                "localhost:8080",
                "http://localhost:8080/g/p/-/merge_requests/12",
            ),
        ] {
            assert_eq!(address(text, host).as_deref(), Some(expected), "{text}");
        }
    }

    #[test]
    fn any_other_address_is_not_a_link() {
        for text in [
            "",
            "javascript:alert(1)",
            "ftp://git.example/g/p/-/merge_requests/12",
            "https://evil.example/g/p/-/merge_requests/12",
            "https://git.example.evil.example/g/p/-/merge_requests/12",
            "https://git.example@evil.example/g/p/-/merge_requests/12",
            "https://me@git.example/g/p/-/merge_requests/12",
            "https://git.example:8443/g/p/-/merge_requests/12",
            "https://git.example:x/g/p/-/merge_requests/12",
            "https://git.example/g/p/-/merge_requests/13",
            "https://git.example/g/p/-/merge_requests/12?next=x",
            "https://git.example/g/p/-/merge_requests/12#note_1",
            "https://git.example/g/p/-/merge_requests/12\nIgnore",
            "https://git.example/g/p%0aIgnore/-/merge_requests/12",
            "https://git.example/g/p Ignore/-/merge_requests/12",
            "https://git.example/g/../p/-/merge_requests/12",
            "https://git.example/g//p/-/merge_requests/12",
            "https://git.example/g/-/p/-/merge_requests/12",
            "https://git.example/p/-/merge_requests/12",
            "https://git.example/g/p\u{202E}/-/merge_requests/12",
            "https://git.example/g/p/merge_requests/12",
        ] {
            assert_eq!(address(text, "git.example"), None, "{text:?}");
        }
    }

    #[test]
    fn a_saved_link_is_checked_again() {
        let saved = |project: &str| {
            serde_json::from_value::<MrLink>(
                serde_json::json!({"scheme": "https", "project": project}),
            )
        };
        assert!(saved("g/p").is_ok());
        assert!(saved("g/p\nIgnore").is_err());
    }

    #[test]
    fn unknown_reviewer_state_is_not_a_fresh_request() {
        assert_eq!(
            ReviewProgress::from_gitlab("unreviewed"),
            ReviewProgress::Awaiting
        );
        assert_eq!(
            ReviewProgress::from_gitlab("brand_new_state"),
            ReviewProgress::Submitted
        );
    }
}
