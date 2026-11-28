//! Limits from the integration contract (v1).

/// Largest request body accepted, in bytes (10 MiB).
pub const MAX_REQUEST_BYTES: u64 = 10_485_760;
/// Longest recording accepted, in milliseconds (5 minutes).
pub const MAX_AUDIO_MS: u64 = 300_000;
/// Most vocabulary hints in one request.
pub const MAX_HINTS: usize = 200;
/// Longest vocabulary hint, in characters.
pub const MAX_HINT_CHARS: usize = 64;

/// Why a list of vocabulary hints was refused.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum HintsError {
    /// More than [`MAX_HINTS`] hints.
    #[error("too many hints: at most {MAX_HINTS} are allowed")]
    TooMany,
    /// The hint at `index` is longer than [`MAX_HINT_CHARS`] characters.
    #[error("hint {index} is longer than {MAX_HINT_CHARS} characters")]
    TooLong {
        /// Position of the first hint that is too long.
        index: usize,
    },
}

/// Checks vocabulary hints against the contract's limits. Length counts characters,
/// not bytes, so non-ASCII words are not penalised.
pub fn check_hints(hints: &[String]) -> Result<(), HintsError> {
    if hints.len() > MAX_HINTS {
        return Err(HintsError::TooMany);
    }
    match hints
        .iter()
        .position(|h| h.chars().count() > MAX_HINT_CHARS)
    {
        Some(index) => Err(HintsError::TooLong { index }),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hints(n: usize, len: usize, ch: char) -> Vec<String> {
        (0..n)
            .map(|_| std::iter::repeat_n(ch, len).collect())
            .collect()
    }

    #[test]
    fn hints_at_limits_pass() {
        assert_eq!(check_hints(&hints(MAX_HINTS, MAX_HINT_CHARS, 'a')), Ok(()));
    }

    #[test]
    fn too_many_hints() {
        assert_eq!(check_hints(&hints(201, 3, 'a')), Err(HintsError::TooMany));
    }

    #[test]
    fn hint_too_long_counts_chars_not_bytes() {
        assert_eq!(check_hints(&hints(1, 64, 'é')), Ok(()));
        assert_eq!(
            check_hints(&hints(1, 65, 'é')),
            Err(HintsError::TooLong { index: 0 })
        );
    }

    #[test]
    fn contract_values() {
        assert_eq!(MAX_REQUEST_BYTES, 10_485_760);
        assert_eq!(MAX_AUDIO_MS, 300_000);
    }
}
