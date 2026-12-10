//! The session registry: which tokens are valid and which session each one names.
//!
//! A session is registered for as long as its [`Registration`] guard lives. Tokens are compared in
//! constant time against every entry, and no type here prints a token in its `Debug` output.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};

use bongos_mcp_model::SessionIdentity;

/// The number of random bytes in a generated token (it is written as twice as many hex digits).
pub const TOKEN_BYTES: usize = 32;

/// A session's secret token. It has no `PartialEq` (compare with [`constant_time_eq`]) and its
/// `Debug` output is redacted.
#[derive(Clone)]
pub struct SessionToken(String);

impl SessionToken {
    /// A new random token of [`TOKEN_BYTES`] bytes, as lowercase hex.
    pub fn generate() -> Self {
        let bytes: [u8; TOKEN_BYTES] = rand::random();
        let mut hex = String::with_capacity(TOKEN_BYTES * 2);
        for byte in bytes {
            hex.push_str(&format!("{byte:02x}"));
        }
        Self(hex)
    }

    /// A token with the given secret.
    pub fn from_secret(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }

    /// The secret, to hand to the session's client. Never log it.
    pub fn expose_secret(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for SessionToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionToken(<redacted>)")
    }
}

/// Whether `a` and `b` are equal, in time that depends only on their lengths, never on where they
/// first differ.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    let mut difference = a.len() ^ b.len();
    for index in 0..a.len().max(b.len()) {
        let left = a.get(index).copied().unwrap_or(0);
        let right = b.get(index).copied().unwrap_or(0);
        difference = std::hint::black_box(difference | usize::from(left ^ right));
    }
    std::hint::black_box(difference) == 0
}

struct Entry {
    id: u64,
    token: SessionToken,
    identity: SessionIdentity,
}

#[derive(Default)]
struct State {
    next_id: u64,
    entries: Vec<Entry>,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The registered sessions, shared between the listener and whoever starts sessions.
#[derive(Clone, Default)]
pub struct SessionRegistry {
    state: Arc<Mutex<State>>,
}

impl SessionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `identity` under a new random token, until the returned guard is dropped.
    pub fn register(&self, identity: SessionIdentity) -> Registration {
        self.register_with_token(SessionToken::generate(), identity)
    }

    /// Registers `identity` under `token`, until the returned guard is dropped. Each registration
    /// has its own id, so dropping an older registration of the same session leaves a newer one
    /// valid.
    pub fn register_with_token(
        &self,
        token: SessionToken,
        identity: SessionIdentity,
    ) -> Registration {
        let mut state = lock(&self.state);
        let id = state.next_id;
        state.next_id += 1;
        state.entries.push(Entry {
            id,
            token: token.clone(),
            identity: identity.clone(),
        });
        Registration {
            id,
            token,
            identity,
            state: Arc::downgrade(&self.state),
        }
    }

    /// The identity registered under `token`. The token is compared with every entry in constant
    /// time, so neither the position of a match nor the length of a common prefix shows in timing.
    pub fn lookup(&self, token: &str) -> Option<SessionIdentity> {
        let state = lock(&self.state);
        let mut found = None;
        for entry in &state.entries {
            let matches =
                constant_time_eq(entry.token.expose_secret().as_bytes(), token.as_bytes());
            if matches && found.is_none() {
                found = Some(entry.identity.clone());
            }
        }
        found
    }

    /// The number of live registrations.
    pub fn len(&self) -> usize {
        lock(&self.state).entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl fmt::Debug for SessionRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionRegistry")
            .field("registrations", &self.len())
            .finish()
    }
}

/// A live registration; dropping it removes exactly this registration from the registry.
pub struct Registration {
    id: u64,
    token: SessionToken,
    identity: SessionIdentity,
    state: Weak<Mutex<State>>,
}

impl Registration {
    pub fn token(&self) -> &SessionToken {
        &self.token
    }

    pub fn identity(&self) -> &SessionIdentity {
        &self.identity
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Some(state) = self.state.upgrade() {
            lock(&state).entries.retain(|entry| entry.id != self.id);
        }
    }
}

impl fmt::Debug for Registration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registration")
            .field("id", &self.id)
            .field("token", &self.token)
            .field("identity", &self.identity)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bongos_mcp_model::SessionKind;

    fn identity(id: &str) -> SessionIdentity {
        SessionIdentity {
            id: id.to_string(),
            kind: SessionKind::Manual,
            project: None,
            task: None,
            label: format!("session {id}"),
        }
    }

    #[test]
    fn registry_empty_refuses_every_token() {
        let registry = SessionRegistry::new();
        assert!(registry.is_empty());
        for token in ["", "00", &SessionToken::generate().0] {
            assert_eq!(registry.lookup(token), None, "{token:?}");
        }
        // A registration that is gone leaves the registry empty again.
        let registration = registry.register(identity("a"));
        let token = registration.token().expose_secret().to_string();
        assert_eq!(registry.lookup(&token), Some(identity("a")));
        drop(registration);
        assert!(registry.is_empty());
        assert_eq!(registry.lookup(&token), None);
    }

    #[test]
    fn registry_dropping_older_registration_keeps_newer_token_valid() {
        let registry = SessionRegistry::new();
        let older = registry.register(identity("a"));
        let newer = registry.register(identity("a"));
        let older_token = older.token().expose_secret().to_string();
        let newer_token = newer.token().expose_secret().to_string();
        assert_ne!(older_token, newer_token);
        drop(older);
        assert_eq!(registry.lookup(&older_token), None);
        assert_eq!(registry.lookup(&newer_token), Some(identity("a")));
        assert_eq!(registry.len(), 1);
        // The same holds when both registrations share one token.
        let shared = SessionToken::from_secret("ab".repeat(TOKEN_BYTES));
        let first = registry.register_with_token(shared.clone(), identity("b"));
        let second = registry.register_with_token(shared.clone(), identity("b"));
        drop(first);
        assert_eq!(registry.lookup(shared.expose_secret()), Some(identity("b")));
        drop(second);
        assert_eq!(registry.lookup(shared.expose_secret()), None);
        drop(newer);
        assert!(registry.is_empty());
    }

    #[test]
    fn registry_tokens_never_show_in_debug_and_compare_exactly() {
        let registry = SessionRegistry::new();
        let registration = registry.register(identity("a"));
        let secret = registration.token().expose_secret().to_string();
        assert_eq!(secret.len(), TOKEN_BYTES * 2);
        assert!(secret.bytes().all(|byte| byte.is_ascii_hexdigit()));
        for debug in [
            format!("{registration:?}"),
            format!("{:?}", registration.token()),
            format!("{registry:?}"),
        ] {
            assert!(!debug.contains(&secret), "{debug}");
        }
        // Prefixes, extensions and one-byte changes are all refused.
        let mut changed = secret.clone().into_bytes();
        changed[TOKEN_BYTES] ^= 1;
        let changed = String::from_utf8(changed).unwrap();
        for wrong in [&secret[..secret.len() - 1], &format!("{secret}0"), &changed] {
            assert_eq!(registry.lookup(wrong), None, "{wrong}");
        }
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"abc\0"));
        assert!(constant_time_eq(b"", b""));
    }
}
