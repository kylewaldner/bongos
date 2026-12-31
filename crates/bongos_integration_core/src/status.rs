use crate::LinkState;

/// How many reads were let through and refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counters {
    pub allowed: u64,
    pub refused: u64,
    pub rate_limits: u64,
}

/// What an integration shows about itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntegrationStatus {
    pub name: &'static str,
    pub state: LinkState,
    pub detail: Option<String>,
    pub chips: Vec<String>,
    pub counters: Counters,
}
