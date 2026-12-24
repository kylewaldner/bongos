//! The secrets only the engine may hold: the project token, the wake token and the Actions
//! credential a hosted project declares, and its alert token when alerts are on. A profile may not bind one of them to a `[[variable]]`
//! (or to a timer's environment file), because a variable reaches every node and an agent could
//! then read it.
//!
//! The registry is built from the names the hosted settings declare. With no hosted declaration
//! it is empty and nothing is engine-only, so a project that is not hosted behaves as before. A
//! code repository's token is not engine-only: a variable bound to it reaches the node that
//! pushes to that repository.

use std::collections::BTreeSet;

use bongos_hosted_model::{HostedSettings, Tokens};

/// The names of the engine-only secrets.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EngineOnlySecrets {
    names: BTreeSet<String>,
}

impl EngineOnlySecrets {
    /// The registry of `names`; an empty name is ignored.
    pub fn new(names: impl IntoIterator<Item = String>) -> Self {
        Self {
            names: names.into_iter().filter(|name| !name.is_empty()).collect(),
        }
    }

    /// The registry of a hosted declaration's `tokens`: the project token, the wake token and the
    /// Actions credential (the job's own token has no secret name, so it adds none).
    pub fn from_tokens(tokens: &Tokens) -> Self {
        let actions = (!tokens.actions_uses_job_token())
            .then(|| tokens.actions.clone())
            .flatten();
        Self::new(
            [tokens.project.clone(), tokens.wake.clone(), actions]
                .into_iter()
                .flatten(),
        )
    }

    /// The registry of `settings` (its tokens and, with alerts on, the alert token), or the empty
    /// one when the project declares none.
    pub fn from_hosted(settings: Option<&HostedSettings>) -> Self {
        let Some(settings) = settings else {
            return Self::default();
        };
        let mut registry = Self::from_tokens(&settings.tokens);
        let alerts = &settings.alerts;
        if alerts.is_on()
            && let Some(token) = alerts.token.as_deref().filter(|name| !name.is_empty())
        {
            registry.names.insert(token.to_string());
        }
        registry
    }

    /// Whether `name` is an engine-only secret.
    pub fn contains(&self, name: &str) -> bool {
        self.names.contains(name)
    }

    pub fn is_empty(&self) -> bool {
        self.names.is_empty()
    }

    /// The names, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.names.iter().map(String::as_str)
    }
}
