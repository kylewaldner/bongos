//! The Actions credential of every Actions API call, read through one rule: the actions token
//! the workflow passes (`ACTIONS_API_TOKEN`), else the job's own token (`GITHUB_TOKEN`); an
//! unset or empty variable is skipped. The variable names come from
//! [`TokenSource`]; nothing here reads the process's environment, which every caller passes as a
//! lookup.

use bongos_forge::{CallOptions, Token};
use bongos_hosted_model::tokens::{TokenRole, TokenSource};

/// The Actions credential `env` gives: the first set, non-empty value of the Actions variables.
pub fn actions_token(env: &dyn Fn(&str) -> Option<String>) -> Option<Token> {
    TokenSource::ambient().resolve(&TokenRole::Actions, env)
}

/// The call options with the Actions credential alone, or the provider's own sign-in when `env`
/// gives none.
pub fn actions_options(env: &dyn Fn(&str) -> Option<String>) -> CallOptions {
    actions_token(env)
        .map(CallOptions::with_token)
        .unwrap_or_default()
}
