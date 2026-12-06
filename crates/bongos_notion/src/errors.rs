//! What a failed Notion request says. Every message is worded here, from the error and the page
//! it was about, and passes [`Token::redact`] so a token a server quoted back never reaches the
//! echo area, a toast or the log.

use bongos_notion_model::ApiError;

use crate::token::Token;

/// The message of a request about the page `subject` (its title, else its URL) that failed with
/// `error`.
pub fn api_message(error: &ApiError, subject: &str, token: &Token) -> String {
    let text = match error {
        ApiError::NotShared => format!(
            "Notion page \"{subject}\" is not shared with your bongos integration. In Notion, open \
             the page, choose \u{2022}\u{2022}\u{2022} > Connections, and add the integration \
             (or add it on a parent page)."
        ),
        ApiError::Unauthorized => "Notion rejected the token; run notion: set token.".to_string(),
        ApiError::Network(reason) | ApiError::Server(reason) => {
            format!("Could not reach Notion: {reason}")
        }
        ApiError::NotFound => format!("Notion page \"{subject}\" was not found."),
        ApiError::TooLarge => format!(
            "Notion page \"{subject}\" has more than {} blocks; it is too large to pull.",
            bongos_notion_model::MAX_TREE_BLOCKS
        ),
        ApiError::RateLimited { .. } | ApiError::Validation(_) | ApiError::Conflict => {
            format!("Notion could not read \"{subject}\": {error}")
        }
    };
    token.redact(&text)
}

/// `message` with the token left out, for a message that did not come from [`api_message`].
pub fn redacted(message: &str, token: &Token) -> String {
    token.redact(message)
}
