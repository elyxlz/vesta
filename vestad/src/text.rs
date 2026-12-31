//! The length limits of short texts that a client or an agent reports and vestad keeps.

use serde::{Deserialize, Deserializer};

/// The longest label, zone, place, or id a report carries, far above any real one.
pub(crate) const REPORTED_TEXT_MAX_CHARS: usize = 200;

/// Truncate to at most `max` chars on a char boundary, appending an ellipsis when it cut. Counting by
/// `char` keeps multibyte text from being split mid-codepoint.
pub(crate) fn truncate_chars(value: &str, max: usize) -> String {
    match value.char_indices().nth(max) {
        None => value.to_string(),
        Some((end, _)) => format!("{}…", &value[..end]),
    }
}

/// `deserialize_with` for a reported text: one that is too long is shortened, so its report counts.
pub(crate) fn reported<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<String>, D::Error> {
    let text = Option::<String>::deserialize(deserializer)?;
    Ok(text.map(|text| truncate_chars(&text, REPORTED_TEXT_MAX_CHARS)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncate_chars_cuts_on_char_boundaries_with_an_ellipsis() {
        // Under the cap: unchanged, no ellipsis.
        assert_eq!(truncate_chars("hello", 10), "hello");
        assert_eq!(truncate_chars("hello", 5), "hello");
        // Over the cap: multibyte text is counted and cut by char, never mid-codepoint.
        let multibyte = "éé😀é"; // 4 chars, each multiple bytes
        assert_eq!(truncate_chars(multibyte, 2), "éé…");
        assert_eq!(truncate_chars(multibyte, 3), "éé😀…");
        assert_eq!(truncate_chars(multibyte, 4), "éé😀é");
    }
}
