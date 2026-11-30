//! The `options` part of a transcription request: parsing and checking.
//!
//! Errors keep only the kind of problem and its position, never the values sent, so no
//! client text can reach a response message or the log through them.

use std::fmt;

use crate::limits::{MAX_HINT_CHARS, MAX_HINTS};
use crate::types::RequestOptions;

/// Why the `options` part was refused (HTTP 400 `bad_options`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OptionsError {
    /// Not valid JSON.
    NotJson {
        /// Line of the problem, from 1.
        line: usize,
        /// Column of the problem, from 1.
        column: usize,
    },
    /// Valid JSON, but not an object, or a known option has the wrong type.
    WrongType {
        /// Line of the problem, from 1.
        line: usize,
        /// Column of the problem, from 1.
        column: usize,
    },
    /// More hints than the contract allows.
    TooManyHints,
    /// The hint at `index` is too long.
    HintTooLong {
        /// Position of the hint, from 0.
        index: usize,
    },
    /// The hint at `index` contains control characters.
    HintControlChars {
        /// Position of the hint, from 0.
        index: usize,
    },
    /// `lang` is not shaped like a language code.
    BadLang,
}

impl fmt::Display for OptionsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OptionsError::NotJson { line, column } => {
                write!(
                    f,
                    "options is not valid JSON (line {line}, column {column})"
                )
            }
            OptionsError::WrongType { line, column } => write!(
                f,
                "options must be a JSON object and each known option must have the right type (line {line}, column {column})"
            ),
            OptionsError::TooManyHints => write!(f, "at most {MAX_HINTS} hints are allowed"),
            OptionsError::HintTooLong { index } => {
                write!(f, "hint {index} is longer than {MAX_HINT_CHARS} characters")
            }
            OptionsError::HintControlChars { index } => {
                write!(f, "hint {index} contains control characters")
            }
            OptionsError::BadLang => write!(
                f,
                "lang must be a language code such as \"en\" or \"en-US\""
            ),
        }
    }
}

impl std::error::Error for OptionsError {}

/// Parses and checks the `options` part.
pub fn parse_options(bytes: &[u8]) -> Result<RequestOptions, OptionsError> {
    let mut opts: RequestOptions = serde_json::from_slice(bytes).map_err(|e| {
        let (line, column) = (e.line(), e.column());
        match e.classify() {
            serde_json::error::Category::Data => OptionsError::WrongType { line, column },
            _ => OptionsError::NotJson { line, column },
        }
    })?;
    validate(&mut opts)?;
    Ok(opts)
}

/// Checks options and normalises `lang` (`EN-us` becomes `en-US`).
pub fn validate(opts: &mut RequestOptions) -> Result<(), OptionsError> {
    if opts.hints.len() > MAX_HINTS {
        return Err(OptionsError::TooManyHints);
    }
    for (index, hint) in opts.hints.iter().enumerate() {
        if hint.chars().count() > MAX_HINT_CHARS {
            return Err(OptionsError::HintTooLong { index });
        }
        if hint.chars().any(char::is_control) {
            return Err(OptionsError::HintControlChars { index });
        }
    }
    if let Some(lang) = &opts.lang {
        opts.lang = Some(normalise_lang(lang).ok_or(OptionsError::BadLang)?);
    }
    Ok(())
}

/// `xx` or `xxx`, optionally followed by `-` and a 2–8 character region or script, in
/// any case. Returns the conventional spelling: language lower case, a two-letter region
/// upper case, a four-letter script title case, anything else lower case.
fn normalise_lang(lang: &str) -> Option<String> {
    let (primary, rest) = match lang.split_once('-') {
        Some((p, r)) => (p, Some(r)),
        None => (lang, None),
    };
    if !(2..=3).contains(&primary.len()) || !primary.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let mut out = primary.to_ascii_lowercase();
    if let Some(region) = rest {
        if !(2..=8).contains(&region.len()) || !region.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return None;
        }
        out.push('-');
        let alpha = region.bytes().all(|b| b.is_ascii_alphabetic());
        match region.len() {
            2 if alpha => out.push_str(&region.to_ascii_uppercase()),
            4 if alpha => {
                let lower = region.to_ascii_lowercase();
                out.push_str(&lower[..1].to_ascii_uppercase());
                out.push_str(&lower[1..]);
            }
            _ => out.push_str(&region.to_ascii_lowercase()),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_errors_never_echo_values() {
        let secret = "zzsecretzz";
        let inputs = [
            format!("{{\"lang\": \"{secret}\"}}"),
            format!("{{\"keep\": \"{secret}\"}}"),
            format!("{{\"hints\": [\"{secret}\\u0007\"]}}"),
            format!("{{\"hints\": [\"{}\"]}}", secret.repeat(10)),
            format!("{{{secret}"),
            format!("[\"{secret}\"]"),
        ];
        for input in inputs {
            let e = parse_options(input.as_bytes()).expect_err(&input);
            assert!(!e.to_string().contains(secret), "{input} -> {e}");
            assert!(!format!("{e:?}").contains(secret), "{input} -> {e:?}");
        }
    }

    #[test]
    fn json_errors_keep_position() {
        assert_eq!(
            parse_options(b"{\n  \"keep\": tru }"),
            Err(OptionsError::NotJson {
                line: 2,
                column: 14
            })
        );
        assert!(matches!(
            parse_options(b"{\"keep\": \"yes\"}"),
            Err(OptionsError::WrongType { line: 1, .. })
        ));
        assert!(matches!(
            parse_options(b"[1]"),
            Err(OptionsError::WrongType { .. })
        ));
    }

    #[test]
    fn lang_rules() {
        for (sent, kept) in [
            ("en", "en"),
            ("EN", "en"),
            ("en-us", "en-US"),
            ("EN-us", "en-US"),
            ("yue", "yue"),
            ("es-419", "es-419"),
            ("zh-hant", "zh-Hant"),
        ] {
            let mut o = RequestOptions {
                lang: Some(sent.into()),
                ..RequestOptions::default()
            };
            validate(&mut o).expect(sent);
            assert_eq!(o.lang.as_deref(), Some(kept), "{sent}");
        }
        for bad in [
            "",
            "e",
            "english",
            "en_US",
            "en-",
            "en-a",
            "en-toolongxx",
            "e1",
            "en US",
            "én",
        ] {
            let mut o = RequestOptions {
                lang: Some(bad.into()),
                ..RequestOptions::default()
            };
            assert_eq!(validate(&mut o), Err(OptionsError::BadLang), "{bad:?}");
        }
    }

    #[test]
    fn hint_control_chars_rejected() {
        let mut o = RequestOptions {
            hints: vec!["ok".into(), "tab\there".into()],
            ..RequestOptions::default()
        };
        assert_eq!(
            validate(&mut o),
            Err(OptionsError::HintControlChars { index: 1 })
        );
    }

    #[test]
    fn hint_limits_checked() {
        let mut o = RequestOptions {
            hints: vec!["x".into(); 201],
            ..RequestOptions::default()
        };
        assert_eq!(validate(&mut o), Err(OptionsError::TooManyHints));
        let mut o = RequestOptions {
            hints: vec!["y".repeat(65)],
            ..RequestOptions::default()
        };
        assert_eq!(
            validate(&mut o),
            Err(OptionsError::HintTooLong { index: 0 })
        );
    }

    #[test]
    fn unknown_option_ignored_and_defaults_kept() {
        let o = parse_options(b"{\"future\": {\"x\": 1}, \"correct\": true}").expect("ok");
        assert!(o.correct);
        assert!(o.keep);
        assert!(o.hints.is_empty());
    }

    #[test]
    fn valid_options_parsed() {
        let o = parse_options(
            b"{\"lang\": \"EN\", \"hints\": [\"switchboard\", \"htmx\"], \"keep\": false}",
        )
        .expect("ok");
        assert_eq!(o.lang.as_deref(), Some("en"));
        assert_eq!(o.hints.len(), 2);
        assert!(!o.keep);
    }
}
