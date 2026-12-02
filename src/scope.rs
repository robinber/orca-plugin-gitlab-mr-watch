//! What a person chose to follow on one host: projects, and merge requests pinned one by one.
//!
//! Without any project, the watch covers the user's own merge requests and review requests
//! wherever they are, as before projects could be named. Once projects are named, those are
//! followed only in them. Pinned merge requests add to either, wherever they are. Unless the
//! person asks otherwise, merge requests of archived projects are left out of all of it.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;

use serde::{Deserialize, Serialize};

use crate::domain::{Label, Pin, ProjectId, ProjectPath};

pub(crate) const MAX_PROJECTS: usize = 50;
pub(crate) const MAX_PINS: usize = 100;

/// The choice as the plugin passes it, checked whole before any reading.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    #[serde(default)]
    pub(crate) projects: Vec<FollowedProject>,
    #[serde(default)]
    pub(crate) pins: Vec<Pin>,
    /// Leaves out the merge requests of archived projects. A scope that does not say, as every
    /// one before this choice existed, does.
    #[serde(default = "excluded", rename = "excludeArchived")]
    pub(crate) exclude_archived: bool,
}

fn excluded() -> bool {
    true
}

impl Default for Scope {
    /// The user's own merge requests and review requests wherever they are, archived projects
    /// left out.
    fn default() -> Self {
        Self {
            projects: Vec::new(),
            pins: Vec::new(),
            exclude_archived: excluded(),
        }
    }
}

/// Whether merge requests of archived projects count.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum Archived {
    /// Neither shown nor told, wherever they come from.
    #[default]
    Excluded,
    Included,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FollowedProject {
    pub(crate) path: ProjectPath,
    /// The merge requests of everyone, not only the user's own and those they review.
    #[serde(default)]
    pub(crate) everyone: bool,
    /// Narrows those of everyone to the ones with this label.
    #[serde(default)]
    pub(crate) label: Option<Label>,
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum InvalidScope {
    #[error("the scope is not the expected JSON")]
    Shape(#[source] serde_json::Error),
    #[error("a scope names at most {MAX_PROJECTS} projects and {MAX_PINS} merge requests")]
    TooLarge,
    #[error("`{0}` is named twice")]
    Twice(String),
    #[error("the label of `{0}` narrows the merge requests of everyone, which it does not follow")]
    LabelAlone(String),
}

impl FromStr for Scope {
    type Err = InvalidScope;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        // An object only: serde would also take the fields in a list.
        let object: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(text).map_err(InvalidScope::Shape)?;
        let scope =
            Self::deserialize(serde_json::Value::Object(object)).map_err(InvalidScope::Shape)?;
        if scope.projects.len() > MAX_PROJECTS || scope.pins.len() > MAX_PINS {
            return Err(InvalidScope::TooLarge);
        }
        for (index, project) in scope.projects.iter().enumerate() {
            let mut earlier = scope.projects.iter().take(index);
            if earlier.any(|other| other.path.is_same(&project.path)) {
                return Err(InvalidScope::Twice(project.path.to_string()));
            }
            if project.label.is_some() && !project.everyone {
                return Err(InvalidScope::LabelAlone(project.path.to_string()));
            }
        }
        for (index, pin) in scope.pins.iter().enumerate() {
            let mut earlier = scope.pins.iter().take(index);
            if earlier.any(|other| other.is_same(pin)) {
                return Err(InvalidScope::Twice(pin.to_string()));
            }
        }
        Ok(scope)
    }
}

/// Where the user's own merge requests and review requests count.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reach {
    Everywhere,
    Projects(BTreeSet<ProjectId>),
}

impl Default for Reach {
    /// What every version before projects could be named followed.
    fn default() -> Self {
        Self::Everywhere
    }
}

impl Reach {
    pub(crate) fn covers(&self, project: ProjectId) -> bool {
        match self {
            Self::Everywhere => true,
            Self::Projects(projects) => projects.contains(&project),
        }
    }

    /// Whether the person named `project`. Following everywhere names none: there, a review
    /// request alone is not read whole, as before projects could be named.
    pub(crate) fn names(&self, project: ProjectId) -> bool {
        matches!(self, Self::Projects(projects) if projects.contains(&project))
    }
}

/// The scope with its project paths resolved to the ids GitLab gave.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Coverage {
    pub(crate) personal: Reach,
    /// Projects whose merge requests of everyone are followed, with their label filter.
    pub(crate) everyone: BTreeMap<ProjectId, Option<Label>>,
    pub(crate) pins: Vec<Pin>,
    pub(crate) archived: Archived,
}

impl Coverage {
    /// A project whose id is not known yet is left out, rather than letting the user's merge
    /// requests count everywhere.
    pub(crate) fn new(scope: &Scope, ids: &BTreeMap<ProjectPath, ProjectId>) -> Self {
        let resolved = || {
            scope
                .projects
                .iter()
                .filter_map(|project| Some((*ids.get(&project.path)?, project)))
        };
        Self {
            personal: if scope.projects.is_empty() {
                Reach::Everywhere
            } else {
                Reach::Projects(resolved().map(|(id, _)| id).collect())
            },
            everyone: resolved()
                .filter(|(_, project)| project.everyone)
                .map(|(id, project)| (id, project.label.clone()))
                .collect(),
            pins: scope.pins.clone(),
            archived: if scope.exclude_archived {
                Archived::Excluded
            } else {
                Archived::Included
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(text: &str) -> Result<Scope, InvalidScope> {
        text.parse()
    }

    #[test]
    fn an_empty_scope_follows_the_user_everywhere() {
        for text in ["{}", r#"{"projects":[],"pins":[]}"#] {
            let coverage = Coverage::new(&scope(text).unwrap(), &BTreeMap::new());
            assert_eq!(coverage.personal, Reach::Everywhere);
            assert!(coverage.personal.covers(ProjectId(9)));
        }
    }

    #[test]
    fn archived_projects_are_left_out_unless_the_scope_includes_them() {
        for (text, expected) in [
            ("{}", Archived::Excluded),
            (r#"{"projects":[],"pins":["g/p!1"]}"#, Archived::Excluded),
            (r#"{"excludeArchived":true}"#, Archived::Excluded),
            (r#"{"excludeArchived":false}"#, Archived::Included),
            (
                r#"{"projects":[{"path":"g/p"}],"excludeArchived":false}"#,
                Archived::Included,
            ),
        ] {
            let coverage = Coverage::new(&scope(text).unwrap(), &BTreeMap::new());
            assert_eq!(coverage.archived, expected, "{text}");
        }
        assert_eq!(
            Coverage::new(&Scope::default(), &BTreeMap::new()).archived,
            Archived::Excluded,
            "without a scope, as the plugin passes none by default"
        );
        assert_eq!(Coverage::default().archived, Archived::Excluded);
    }

    #[test]
    fn named_projects_narrow_the_user_to_those_resolved() {
        let scope = scope(
            r#"{"projects":[{"path":"g/a"},{"path":"g/b","everyone":true,"label":"type::bug"},
                {"path":"g/c","everyone":true}],"pins":["x/y!3"]}"#,
        )
        .unwrap();
        let ids = [("g/a", 1), ("g/b", 2)]
            .map(|(path, id)| (path.parse().unwrap(), ProjectId(id)))
            .into();
        let coverage = Coverage::new(&scope, &ids);
        assert_eq!(
            coverage.personal,
            Reach::Projects([ProjectId(1), ProjectId(2)].into())
        );
        assert!(
            !coverage.personal.covers(ProjectId(3)),
            "g/c is not resolved"
        );
        assert_eq!(
            coverage.everyone,
            [(ProjectId(2), Some("type::bug".parse().unwrap()))].into()
        );
        assert_eq!(coverage.pins, ["x/y!3".parse::<Pin>().unwrap()]);

        let unresolved = Coverage::new(&scope, &BTreeMap::new());
        assert_eq!(unresolved.personal, Reach::Projects(BTreeSet::new()));
    }

    #[test]
    fn a_scope_is_refused_whole_when_any_part_is_wrong() {
        let pins = (1..=MAX_PINS + 1)
            .map(|iid| format!("\"g/p!{iid}\""))
            .collect::<Vec<_>>()
            .join(",");
        for text in [
            "",
            "[]",
            "[[],[]]",
            r#"{"projects":[{"path":"p"}]}"#,
            r#"{"projects":[{"path":"g/p","all":true}]}"#,
            r#"{"projects":[{"path":"g/p"},{"path":"G/P","everyone":true}]}"#,
            r#"{"projects":[{"path":"g/p","label":"x"}]}"#,
            r#"{"projects":[{"path":"g/p","everyone":true,"label":"a,b"}]}"#,
            r#"{"projects":[{"path":"g/p","everyone":true,"label":" x"}]}"#,
            r#"{"projects":[{"path":"g/p","everyone":true,"label":"x\ny"}]}"#,
            r#"{"pins":["g/p!0"]}"#,
            r#"{"pins":["g/p!-1"]}"#,
            r#"{"pins":["g/p!+1"]}"#,
            r#"{"pins":["g/p"]}"#,
            r#"{"pins":["https://gitlab.example/g/p/-/merge_requests/1"]}"#,
            r#"{"pins":["g/p!1","G/p!1"]}"#,
            r#"{"other":1}"#,
            r#"{"excludeArchived":"false"}"#,
            r#"{"excludeArchived":null}"#,
            r#"{"exclude_archived":false}"#,
            &format!(r#"{{"pins":[{pins}]}}"#),
        ] {
            assert!(scope(text).is_err(), "{text:?} was accepted");
        }
    }

    #[test]
    fn labels_reach_gitlab_percent_encoded() {
        let label: Label = "type::bug & co/é".parse().unwrap();
        assert_eq!(label.encoded(), "type%3A%3Abug%20%26%20co%2F%C3%A9");
        let path: ProjectPath = "g/sub/p.x".parse().unwrap();
        assert_eq!(path.encoded(), "g%2Fsub%2Fp.x");
    }
}
