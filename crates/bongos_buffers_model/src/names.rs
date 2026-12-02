//! Scratch buffer names.

/// The name of the first scratch buffer.
pub const DEFAULT: &str = "*scratch*";

/// Why a name was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameError {
    /// The name is empty after trimming.
    Empty,
}

/// Returns the lowest free `*scratch-N*` for N from 2. Never offers
/// `*scratch*` itself.
pub fn next_free<S: AsRef<str>>(taken: &[S]) -> String {
    let mut n: usize = 2;
    loop {
        let candidate = format!("*scratch-{n}*");
        if !taken.iter().any(|name| name.as_ref() == candidate) {
            return candidate;
        }
        n += 1;
    }
}

/// Trims surrounding whitespace and refuses an empty name. Asterisks are
/// neither added nor removed.
pub fn validate(input: &str) -> Result<String, NameError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        Err(NameError::Empty)
    } else {
        Ok(trimmed.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_free_skips_taken_numbers() {
        let taken = vec![
            "*scratch*".to_string(),
            "*scratch-2*".to_string(),
            "*scratch-4*".to_string(),
        ];
        assert_eq!(next_free(&taken), "*scratch-3*");
    }

    #[test]
    fn default_is_never_offered() {
        let none: [String; 0] = [];
        assert_eq!(next_free(&none), "*scratch-2*");
        assert_ne!(next_free(&["*scratch-2*"]), DEFAULT);
    }

    #[test]
    fn validate_trims_and_refuses_empty() {
        assert_eq!(validate("  notes \n"), Ok("notes".to_string()));
        assert_eq!(validate(" *x* "), Ok("*x*".to_string()));
        assert_eq!(validate("   "), Err(NameError::Empty));
        assert_eq!(validate(""), Err(NameError::Empty));
    }
}
