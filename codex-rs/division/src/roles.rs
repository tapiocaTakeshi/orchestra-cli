use std::fmt;

/// The seven fixed Division roles (FR-002).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum DivisionRole {
    FileSearcher,
    Searcher,
    Researcher,
    Writer,
    Designer,
    Coder,
    Reviewer,
}

impl DivisionRole {
    pub const ALL: [DivisionRole; 7] = [
        DivisionRole::FileSearcher,
        DivisionRole::Searcher,
        DivisionRole::Researcher,
        DivisionRole::Writer,
        DivisionRole::Designer,
        DivisionRole::Coder,
        DivisionRole::Reviewer,
    ];

    /// The identifier used in `workflow.json`.
    pub fn as_str(self) -> &'static str {
        match self {
            DivisionRole::FileSearcher => "file-searcher",
            DivisionRole::Searcher => "searcher",
            DivisionRole::Researcher => "researcher",
            DivisionRole::Writer => "writer",
            DivisionRole::Designer => "designer",
            DivisionRole::Coder => "coder",
            DivisionRole::Reviewer => "reviewer",
        }
    }

    /// Parses a role identifier. Returns `None` for unknown roles.
    pub fn parse(value: &str) -> Option<DivisionRole> {
        DivisionRole::ALL
            .into_iter()
            .find(|role| role.as_str() == value)
    }
}

impl fmt::Display for DivisionRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::DivisionRole;
    use pretty_assertions::assert_eq;

    #[test]
    fn every_role_round_trips_through_its_identifier() {
        for role in DivisionRole::ALL {
            assert_eq!(DivisionRole::parse(role.as_str()), Some(role));
        }
        assert_eq!(DivisionRole::parse("leader"), None);
    }
}
