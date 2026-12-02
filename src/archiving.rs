//! What one scan knows of the archiving of the projects its merge requests belong to.
//!
//! While archived projects are excluded, the listings across projects leave theirs out on
//! GitLab's side, so whatever they list is known not to be archived. Elsewhere (a followed
//! project, a pin, a merge request gone from a listing, an alert or a last reading still waiting)
//! the scan asks GitLab, once per project. A project it could not ask about is neither shown nor
//! told until a later scan can tell: a failure is never taken for archiving, nor for its absence.
//!
//! The first scan to include archived projects again lists once more without them: what only
//! the listings including them hold was hidden.

use std::collections::BTreeSet;

use crate::domain::{MrId, OpenMr, ProjectId};
use crate::scope::Archived;
use crate::watch::Known;

/// What a scan learnt; by default, that of a scan keeping archived projects.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Archiving {
    excluded: bool,
    /// Known not to be archived: listed across projects without archived ones, or asked.
    active: BTreeSet<ProjectId>,
    archived: BTreeSet<ProjectId>,
    /// Asked without an answer.
    unsure: BTreeSet<ProjectId>,
    /// Held only by the listings including archived projects, as they include them again.
    revealed: BTreeSet<MrId>,
}

impl Archiving {
    /// `listed` holds what the listings across projects returned, `asked` the answers about the
    /// projects asked. Both tell nothing while archived projects are included.
    pub(crate) fn new<'a>(
        archived: Archived,
        listed: impl IntoIterator<Item = &'a OpenMr>,
        asked: impl IntoIterator<Item = (ProjectId, Known<bool>)>,
    ) -> Self {
        let mut found = Self::default();
        if archived == Archived::Included {
            return found;
        }
        found.excluded = true;
        found
            .active
            .extend(listed.into_iter().map(|open| open.mr.project_id));
        for (project, answer) in asked {
            match answer {
                Known::Yes(true) => found.archived.insert(project),
                Known::Yes(false) => found.active.insert(project),
                Known::No => found.unsure.insert(project),
            };
        }
        found
    }

    /// What only the listings including archived projects again hold, beside the same listings
    /// without them.
    pub(crate) fn with_revealed(self, revealed: BTreeSet<MrId>) -> Self {
        Self { revealed, ..self }
    }

    pub(crate) fn is_excluded(&self) -> bool {
        self.excluded
    }

    /// Archived, while those are excluded: what it holds is hidden.
    pub(crate) fn hides(&self, project: ProjectId) -> bool {
        self.archived.contains(&project)
    }

    /// Found archived, while those are excluded.
    pub(crate) fn archived(&self) -> impl Iterator<Item = ProjectId> + '_ {
        self.archived.iter().copied()
    }

    /// Hidden until archived projects were included again: history.
    pub(crate) fn is_revealed(&self, id: MrId) -> bool {
        self.revealed.contains(&id)
    }

    /// Asked about without an answer: what it holds keeps its last known state, untold.
    pub(crate) fn is_unsure(&self, project: ProjectId) -> bool {
        self.unsure.contains(&project)
    }

    /// Neither read nor told by this scan.
    pub(crate) fn holds_back(&self, project: ProjectId) -> bool {
        self.hides(project) || self.is_unsure(project)
    }

    /// Known to be shown: archived projects are included, or this one is known active.
    pub(crate) fn shows(&self, project: ProjectId) -> bool {
        !self.excluded || self.active.contains(&project)
    }
}

#[cfg(test)]
mod tests {
    use crate::domain::{MrId, MrIid, MrRef, UserId};

    use super::*;

    fn listed(project: u64) -> OpenMr {
        OpenMr {
            mr: MrRef {
                id: MrId(project * 10),
                iid: MrIid(1),
                project_id: ProjectId(project),
                link: None,
            },
            author: UserId(1),
        }
    }

    #[test]
    fn only_an_answer_hides_and_a_failure_holds_back_without_hiding() {
        let asked = [
            (ProjectId(4), Known::Yes(true)),
            (ProjectId(5), Known::Yes(false)),
            (ProjectId(6), Known::No),
        ];
        let found = Archiving::new(Archived::Excluded, &[listed(3)], asked.clone());
        assert!(found.is_excluded());
        assert!(found.shows(ProjectId(3)) && !found.holds_back(ProjectId(3)));
        assert!(found.hides(ProjectId(4)) && !found.shows(ProjectId(4)));
        assert!(found.shows(ProjectId(5)) && !found.holds_back(ProjectId(5)));
        assert!(found.is_unsure(ProjectId(6)) && !found.hides(ProjectId(6)));
        assert!(found.holds_back(ProjectId(6)) && !found.shows(ProjectId(6)));
        assert!(
            !found.holds_back(ProjectId(7)) && !found.shows(ProjectId(7)),
            "not asked"
        );

        let kept = Archiving::new(Archived::Included, &[listed(3)], asked);
        assert_eq!(kept, Archiving::default());
        for project in 3..=7 {
            assert!(kept.shows(ProjectId(project)) && !kept.holds_back(ProjectId(project)));
        }
    }
}
