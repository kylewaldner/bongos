/// How often a request to show a buffer must repeat before it takes effect.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShowRule {
    /// The request must be made twice in a row.
    Twice,
    /// The request takes effect by moving the existing view.
    Moves,
}
