//! Cleaning text that came from the speech worker (the untrusted side) before it is
//! shown, sent to an app or typed.

/// Text from the worker without control characters other than newline and tab.
pub fn clean_text(text: &str) -> String {
    text.chars()
        .filter(|c| (!c.is_control() || *c == '\n' || *c == '\t') && !is_format_char(*c))
        .collect()
}

/// Invisible Unicode "format" characters (general category Cf), which can reorder or
/// hide text where it is pasted: bidi controls, zero-width characters, the byte-order
/// mark, tags. The zero-width joiner stays, since emoji sequences need it.
pub fn is_format_char(c: char) -> bool {
    matches!(
        c as u32,
        0x00AD
            | 0x0600..=0x0605
            | 0x061C
            | 0x06DD
            | 0x070F
            | 0x0890..=0x0891
            | 0x08E2
            | 0x180E
            | 0x200B
            | 0x200C
            | 0x200E..=0x200F
            | 0x202A..=0x202E
            | 0x2060..=0x2064
            | 0x2066..=0x206F
            | 0xFEFF
            | 0xFFF9..=0xFFFB
            | 0x110BD
            | 0x110CD
            | 0x13430..=0x1343F
            | 0x1BCA0..=0x1BCA3
            | 0x1D173..=0x1D17A
            | 0xE0001
            | 0xE0020..=0xE007F
    )
}

#[cfg(test)]
mod tests {
    use super::clean_text;

    #[test]
    fn clean_text_drops_invisible_format_characters_but_keeps_zwj() {
        let input = "a\u{202E}b\u{200B}c\u{FEFF}d\u{2066}e\u{00AD}f\u{E0041}g";
        assert_eq!(clean_text(input), "abcdefg");
        let family = "\u{1F468}\u{200D}\u{1F469}";
        assert_eq!(clean_text(family), family, "zero-width joiner kept");
        assert_eq!(clean_text("line\nnext\tx\u{7}"), "line\nnext\tx");
    }
}
