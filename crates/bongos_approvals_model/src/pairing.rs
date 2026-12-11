use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::digest::{SHA256, digest};

use crate::statement::split_signed_line;
use crate::{ApprovalStatement, LineError, Method, SignedApproval};

/// The prefix of a pairing request line.
const REQUEST_PREFIX: &str = "bap1";

/// The prefix of a pairing response line.
const RESPONSE_PREFIX: &str = "bar1";

/// Why a pairing line could not be made or read.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PairingError {
    #[error("a pairing request is for a statement signed by pairing")]
    NotPaired,
    #[error("a pairing line has the wrong shape")]
    BadShape,
    #[error("a pairing line starts with the wrong prefix")]
    BadPrefix,
    #[error("a pairing line is not valid unpadded base64url")]
    BadBase64,
    #[error("a pairing line carries a bad statement: {0}")]
    Statement(LineError),
    #[error("the pairing response is for another request")]
    OtherRequest,
}

fn require_paired(statement: &ApprovalStatement) -> Result<(), PairingError> {
    match statement.method {
        Method::Paired { .. } => Ok(()),
        _ => Err(PairingError::NotPaired),
    }
}

/// The request line a machine without the key shows to the machine that holds it:
/// `bap1.<base64url(signing bytes)>`, unpadded. The statement's method must be
/// [`Method::Paired`].
pub fn request_line(statement: &ApprovalStatement) -> Result<String, PairingError> {
    require_paired(statement)?;
    Ok(format!(
        "{REQUEST_PREFIX}.{}",
        URL_SAFE_NO_PAD.encode(statement.signing_bytes())
    ))
}

/// Parses [`request_line`]'s form back into the statement to sign.
pub fn parse_request(line: &str) -> Result<ApprovalStatement, PairingError> {
    let parts: Vec<&str> = line.split('.').collect();
    let [prefix, bytes] = parts.as_slice() else {
        return Err(PairingError::BadShape);
    };
    if *prefix != REQUEST_PREFIX {
        return Err(PairingError::BadPrefix);
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(bytes)
        .map_err(|_| PairingError::BadBase64)?;
    let statement =
        ApprovalStatement::from_signing_bytes(&bytes).map_err(PairingError::Statement)?;
    require_paired(&statement)?;
    Ok(statement)
}

/// The response line the key machine sends back:
/// `bar1.<base64url(signing bytes)>.<base64url(signature)>`, unpadded.
pub fn response_line(signed: &SignedApproval) -> String {
    format!(
        "{RESPONSE_PREFIX}.{}.{}",
        URL_SAFE_NO_PAD.encode(signed.statement.signing_bytes()),
        URL_SAFE_NO_PAD.encode(&signed.signature)
    )
}

/// Parses [`response_line`]'s form, and checks it answers `request`. It checks the format only;
/// [`crate::verify`] checks the signature.
pub fn parse_response(
    line: &str,
    request: &ApprovalStatement,
) -> Result<SignedApproval, PairingError> {
    let (bytes, signature) =
        split_signed_line(line, RESPONSE_PREFIX).map_err(|error| match error {
            LineError::BadShape => PairingError::BadShape,
            LineError::BadPrefix => PairingError::BadPrefix,
            LineError::BadBase64 => PairingError::BadBase64,
            other => PairingError::Statement(other),
        })?;
    let statement =
        ApprovalStatement::from_signing_bytes(&bytes).map_err(PairingError::Statement)?;
    if statement != *request {
        return Err(PairingError::OtherRequest);
    }
    Ok(SignedApproval {
        statement,
        signature,
    })
}

/// The six-digit code both machines show so a person can confirm they hold the same request:
/// the first four bytes of the SHA-256 of the signing bytes, big-endian, modulo 1,000,000,
/// zero-padded.
pub fn pairing_code(signing_bytes: &[u8]) -> String {
    let hash = digest(&SHA256, signing_bytes);
    let mut first = [0u8; 4];
    first.copy_from_slice(&hash.as_ref()[..4]);
    format!("{:06}", u32::from_be_bytes(first) % 1_000_000)
}
