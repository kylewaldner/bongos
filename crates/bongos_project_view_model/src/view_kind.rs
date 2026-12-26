//! The views a project can show.

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ViewKind {
    Graph,
    Notes,
    Repositories,
}

impl ViewKind {
    pub const ALL: [ViewKind; 3] = [ViewKind::Graph, ViewKind::Notes, ViewKind::Repositories];

    /// The view after this one: Graph, Notes, Repositories, then Graph again.
    pub fn next(self) -> Self {
        match self {
            Self::Graph => Self::Notes,
            Self::Notes => Self::Repositories,
            Self::Repositories => Self::Graph,
        }
    }

    /// The view before this one; the inverse of [`ViewKind::next`].
    pub fn previous(self) -> Self {
        match self {
            Self::Graph => Self::Repositories,
            Self::Notes => Self::Graph,
            Self::Repositories => Self::Notes,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Graph => "Graph",
            Self::Notes => "Notes",
            Self::Repositories => "Repositories",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_and_previous_wrap_and_are_inverse() {
        assert_eq!(ViewKind::Graph.next(), ViewKind::Notes);
        assert_eq!(ViewKind::Notes.next(), ViewKind::Repositories);
        assert_eq!(ViewKind::Repositories.next(), ViewKind::Graph);
        assert_eq!(ViewKind::Graph.previous(), ViewKind::Repositories);
        assert_eq!(ViewKind::Repositories.previous(), ViewKind::Notes);
        assert_eq!(ViewKind::Notes.previous(), ViewKind::Graph);
        for kind in ViewKind::ALL {
            assert_eq!(kind.next().previous(), kind);
            assert_eq!(kind.previous().next(), kind);
        }
    }
}
