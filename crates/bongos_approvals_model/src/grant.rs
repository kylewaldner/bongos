use std::collections::HashSet;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, SecondsFormat, Utc};
use ring::signature::{ED25519, KeyPair as _, UnparsedPublicKey};

use crate::keys::key_pair;
use crate::statement::{decode, encode, split_signed_line, split_signing_bytes};
use crate::{KeyLookup, LineError, SignError, TrustedApprovers, UnverifiedReason};

/// Who wrote a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AuthorKind {
    Person,
    Agent,
}

impl AuthorKind {
    fn as_str(self) -> &'static str {
        match self {
            AuthorKind::Person => "person",
            AuthorKind::Agent => "agent",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "person" => AuthorKind::Person,
            "agent" => AuthorKind::Agent,
            _ => return None,
        })
    }
}

/// What a grant lets stand in for a person's approval.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GrantScope {
    /// Exactly these change ids.
    Changes(Vec<String>),
    /// Every change by an author of `author_kind`, limited to the subtree of `within_task` when
    /// set.
    Class {
        author_kind: AuthorKind,
        within_task: Option<String>,
    },
}

/// A person's signed advance approval of a set of changes, valid from `created_at` until (and
/// not including) `expires_at`. Its only signed form is [`ApprovalGrant::signing_bytes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalGrant {
    pub grant_id: String,
    pub project_id: String,
    pub approver: String,
    /// The id of the signing key (see [`crate::key_id`]).
    pub key_id: String,
    pub scope: GrantScope,
    pub created_at: DateTime<Utc>,
    pub expires_at: DateTime<Utc>,
}

/// The first line of a grant's signing bytes; it versions the format.
const HEADER: &str = "bongos-approval-grant/1";

/// The fields of a grant's signing bytes, in their fixed order.
const FIELDS: [&str; 7] = [
    "grant_id",
    "project_id",
    "approver",
    "key_id",
    "scope",
    "created_at",
    "expires_at",
];

/// The prefix of a signed grant's line form.
const LINE_PREFIX: &str = "bag1";

fn time_text(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::AutoSi, true)
}

fn parse_time(text: &str) -> Result<DateTime<Utc>, LineError> {
    Ok(DateTime::parse_from_rfc3339(text)
        .map_err(|_| LineError::BadField("bad time".into()))?
        .with_timezone(&Utc))
}

impl ApprovalGrant {
    /// The bytes that are signed and verified: `bongos-approval-grant/1\n`, then one
    /// `key=value\n` line per field in a fixed order, values percent-encoded as in
    /// [`crate::ApprovalStatement::signing_bytes`].
    ///
    /// `scope` is `changes,<count>` followed by `,<change id>` per change, or
    /// `class,<person|agent>,-` or `class,<person|agent>,+<task id>`; times are RFC 3339 in UTC.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let scope = match &self.scope {
            GrantScope::Changes(changes) => {
                let mut scope = format!("changes,{}", changes.len());
                for change in changes {
                    scope.push(',');
                    scope.push_str(&encode(change));
                }
                scope
            }
            GrantScope::Class {
                author_kind,
                within_task,
            } => {
                let task = match within_task {
                    None => "-".to_string(),
                    Some(task) => format!("+{}", encode(task)),
                };
                format!("class,{},{task}", author_kind.as_str())
            }
        };
        let values = [
            encode(&self.grant_id),
            encode(&self.project_id),
            encode(&self.approver),
            encode(&self.key_id),
            scope,
            time_text(self.created_at),
            time_text(self.expires_at),
        ];
        let mut out = String::new();
        out.push_str(HEADER);
        out.push('\n');
        for (key, value) in FIELDS.iter().zip(values) {
            out.push_str(key);
            out.push('=');
            out.push_str(&value);
            out.push('\n');
        }
        out.into_bytes()
    }

    /// Parses signing bytes back into a grant. Only the canonical form is accepted: the bytes
    /// must equal the parsed grant's own [`Self::signing_bytes`].
    pub fn parse(bytes: &[u8]) -> Result<Self, LineError> {
        let values = split_signing_bytes(bytes, HEADER, &FIELDS)?;
        let field = |index: usize| decode(values[index], FIELDS[index]);
        let bad_scope = || LineError::BadField("bad scope".into());

        let mut parts = values[4].split(',');
        let scope = match parts.next() {
            Some("changes") => {
                let count: usize = parts
                    .next()
                    .and_then(|count| count.parse().ok())
                    .ok_or_else(bad_scope)?;
                let changes = parts
                    .map(|change| decode(change, "scope"))
                    .collect::<Result<Vec<_>, _>>()?;
                if changes.len() != count {
                    return Err(LineError::BadField(
                        "the scope's change count does not match".into(),
                    ));
                }
                GrantScope::Changes(changes)
            }
            Some("class") => {
                let author_kind = parts
                    .next()
                    .and_then(AuthorKind::parse)
                    .ok_or_else(bad_scope)?;
                let within_task = match parts.next() {
                    Some("-") => None,
                    Some(task) => match task.strip_prefix('+') {
                        Some(task) => Some(decode(task, "scope")?),
                        None => return Err(bad_scope()),
                    },
                    None => return Err(bad_scope()),
                };
                if parts.next().is_some() {
                    return Err(bad_scope());
                }
                GrantScope::Class {
                    author_kind,
                    within_task,
                }
            }
            _ => return Err(bad_scope()),
        };

        let grant = ApprovalGrant {
            grant_id: field(0)?,
            project_id: field(1)?,
            approver: field(2)?,
            key_id: field(3)?,
            scope,
            created_at: parse_time(values[5])?,
            expires_at: parse_time(values[6])?,
        };
        if grant.signing_bytes() != bytes {
            return Err(LineError::NotCanonical);
        }
        Ok(grant)
    }
}

/// A grant with its Ed25519 signature over [`ApprovalGrant::signing_bytes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedGrant {
    pub grant: ApprovalGrant,
    pub signature: Vec<u8>,
}

impl SignedGrant {
    /// The line form: `bag1.<base64url(signing bytes)>.<base64url(signature)>`, unpadded.
    pub fn to_line(&self) -> String {
        format!(
            "{LINE_PREFIX}.{}.{}",
            URL_SAFE_NO_PAD.encode(self.grant.signing_bytes()),
            URL_SAFE_NO_PAD.encode(&self.signature)
        )
    }

    /// Parses [`Self::to_line`]'s form. It checks the format only; [`verify_grant`] checks the
    /// signature.
    pub fn from_line(line: &str) -> Result<Self, LineError> {
        let (bytes, signature) = split_signed_line(line, LINE_PREFIX)?;
        Ok(SignedGrant {
            grant: ApprovalGrant::parse(&bytes)?,
            signature,
        })
    }
}

/// Signs `grant` with a PKCS#8 Ed25519 key pair. An empty `key_id` is filled in from the key; a
/// `key_id` that names another key is refused.
pub fn sign_grant_with(pkcs8: &[u8], mut grant: ApprovalGrant) -> Result<SignedGrant, SignError> {
    let pair = key_pair(pkcs8)?;
    let id = crate::key_id(pair.public_key().as_ref());
    if grant.key_id.is_empty() {
        grant.key_id = id;
    } else if grant.key_id != id {
        return Err(SignError::Failed(format!(
            "the grant names the key {} but the signing key is {id}",
            grant.key_id
        )));
    }
    let signature = pair.sign(&grant.signing_bytes()).as_ref().to_vec();
    Ok(SignedGrant { grant, signature })
}

/// Verifies a signed grant: its key is trusted at the grant's `created_at` (a valid chain, not
/// retired by then), the signature is the key's over the signing bytes, and the grant's approver
/// is the one the key is enrolled under. Whether the grant covers a change is [`covers`].
pub fn verify_grant(
    signed: &SignedGrant,
    trusted: &dyn TrustedApprovers,
) -> Result<(), UnverifiedReason> {
    let grant = &signed.grant;
    let (approver, public_key, retired_at) = match trusted.lookup(&grant.key_id, grant.created_at) {
        KeyLookup::Trusted {
            approver,
            public_key,
        } => (approver, public_key, None),
        KeyLookup::Retired {
            approver,
            public_key,
            retired_at,
        } => (approver, public_key, Some(retired_at)),
        KeyLookup::NoValidChain => return Err(UnverifiedReason::NoValidChain),
        KeyLookup::RootChanged => return Err(UnverifiedReason::RootChanged),
        KeyLookup::Unknown => return Err(UnverifiedReason::UnknownKey),
    };
    if crate::key_id(&public_key) != grant.key_id {
        return Err(UnverifiedReason::UnknownKey);
    }
    if UnparsedPublicKey::new(&ED25519, &public_key)
        .verify(&grant.signing_bytes(), &signed.signature)
        .is_err()
    {
        return Err(UnverifiedReason::SignatureMismatch);
    }
    if retired_at.is_some_and(|retired_at| retired_at <= grant.created_at) {
        return Err(UnverifiedReason::KeyRetired);
    }
    if approver != grant.approver {
        return Err(UnverifiedReason::ApproverMismatch);
    }
    Ok(())
}

/// The facts about a change that decide whether a grant covers it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeFacts {
    pub project_id: String,
    pub change_id: String,
    pub author_kind: AuthorKind,
    /// The change's task followed by that task's ancestors; empty when the change has no task.
    pub task_path: Vec<String>,
}

/// Why a grant does not cover a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NotCovered {
    Revoked,
    NotYetValid,
    Expired,
    OtherProject,
    ChangeNotNamed,
    OtherAuthorKind,
    OutsideTask,
}

impl NotCovered {
    pub fn text(self) -> &'static str {
        match self {
            NotCovered::Revoked => "grant revoked",
            NotCovered::NotYetValid => "grant not yet valid",
            NotCovered::Expired => "grant expired",
            NotCovered::OtherProject => "grant is for another project",
            NotCovered::ChangeNotNamed => "grant does not name the change",
            NotCovered::OtherAuthorKind => "grant is for another kind of author",
            NotCovered::OutsideTask => "change is outside the grant's task",
        }
    }
}

impl fmt::Display for NotCovered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.text())
    }
}

/// Whether `grant` covers the change at `now`. A grant is valid from `created_at` up to but not
/// including `expires_at`. This does not check the signature; see [`verify_grant`].
pub fn covers(
    grant: &ApprovalGrant,
    facts: &ChangeFacts,
    now: DateTime<Utc>,
    revoked: &HashSet<String>,
) -> Result<(), NotCovered> {
    if revoked.contains(&grant.grant_id) {
        return Err(NotCovered::Revoked);
    }
    if now < grant.created_at {
        return Err(NotCovered::NotYetValid);
    }
    if now >= grant.expires_at {
        return Err(NotCovered::Expired);
    }
    if grant.project_id != facts.project_id {
        return Err(NotCovered::OtherProject);
    }
    match &grant.scope {
        GrantScope::Changes(changes) => {
            if !changes.contains(&facts.change_id) {
                return Err(NotCovered::ChangeNotNamed);
            }
        }
        GrantScope::Class {
            author_kind,
            within_task,
        } => {
            if *author_kind != facts.author_kind {
                return Err(NotCovered::OtherAuthorKind);
            }
            if let Some(task) = within_task
                && !facts.task_path.contains(task)
            {
                return Err(NotCovered::OutsideTask);
            }
        }
    }
    Ok(())
}

/// The first of `grants` that covers the change at `now`; none when there are no grants.
pub fn first_covering<'a>(
    grants: &'a [ApprovalGrant],
    facts: &ChangeFacts,
    now: DateTime<Utc>,
    revoked: &HashSet<String>,
) -> Option<&'a ApprovalGrant> {
    grants
        .iter()
        .find(|grant| covers(grant, facts, now, revoked).is_ok())
}
