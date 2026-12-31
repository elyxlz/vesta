//! What an agent may learn from an error of the Claude API: its type, and the text when it is one
//! that the CLI acts on. The API's own words can name the organization of the token that the gateway
//! holds, so every other text becomes a neutral one.

use serde_json::Value;

/// Each error type of the API, with the text that stands in for the words of the API.
const TYPES: [(&str, &str); 10] = [
    ("invalid_request_error", "the claude api refused the request"),
    ("authentication_error", "the claude api refused the credential"),
    ("billing_error", "the claude api reports a billing problem"),
    ("permission_error", "the claude api does not permit this request"),
    ("not_found_error", "the claude api did not find what the request names"),
    ("request_too_large", "the request is larger than the claude api takes"),
    ("rate_limit_error", "the claude api limits this account for now"),
    ("timeout_error", "the claude api took too long"),
    ("api_error", "the claude api failed"),
    ("overloaded_error", "Overloaded"),
];

/// The texts by which the CLI tells one error from another, longest form first. `#` stands for a
/// number and `@` for one word of the request (a field, a beta). Only the part of a message that
/// matches passes, so nothing around it does.
const KNOWN_TEXTS: [&str; 32] = [
    "prompt is too long: # tokens > # maximum",
    "prompt is too long",
    "input is too long",
    "input length and `max_tokens` exceed context limit: # + # > #",
    "Extra usage is required for long context",
    "Usage credits are required for long context",
    "At least one of the image dimensions exceed max allowed size for many-image requests: # pixels",
    "At least one of the image dimensions exceed max allowed size: # pixels",
    "image exceeds # MB maximum",
    "Could not process image",
    "image does not match the provided media type",
    "image cannot be empty",
    "maximum of # PDF pages",
    "The PDF specified is password protected",
    "The PDF specified was not valid",
    "`tool_use` ids were found without `tool_result` blocks immediately after",
    "unexpected `tool_use_id` found in `tool_result`",
    "`tool_use` ids must be unique",
    "Invalid `signature` in `thinking` block",
    "Invalid signature in thinking block",
    "Invalid data in redacted_thinking block",
    "thinking.signature: Field required",
    "`thinking` or `redacted_thinking` blocks in the latest assistant message cannot be modified",
    "text content blocks must be non-empty",
    "text content blocks must contain non-whitespace text",
    "Unexpected value(s) `@` for the `anthropic-beta` header",
    "@: Extra inputs are not permitted",
    "invalid model name",
    "credit balance is too low",
    "OAuth token has been revoked",
    "OAuth access token has been revoked",
    "OAuth authentication is currently not allowed for this organization",
];
const MAX_WORD_LEN: usize = 64;

fn type_of_status(status: u16) -> &'static str {
    match status {
        401 => "authentication_error",
        402 => "billing_error",
        403 => "permission_error",
        404 => "not_found_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        504 => "timeout_error",
        529 => "overloaded_error",
        500.. => "api_error",
        _ => "invalid_request_error",
    }
}

/// How many bytes at the start of `text` the pattern matches.
fn match_len(pattern: &str, text: &str) -> Option<usize> {
    let mut rest = text;
    for expected in pattern.chars() {
        let len = match expected {
            '#' => rest.bytes().take_while(u8::is_ascii_digit).count(),
            '@' => rest
                .bytes()
                .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
                .count(),
            _ => usize::from(rest.starts_with(|found: char| found.eq_ignore_ascii_case(&expected))),
        };
        if !(1..=MAX_WORD_LEN).contains(&len) {
            return None;
        }
        rest = &rest[len..];
    }
    Some(text.len() - rest.len())
}

fn known_text(message: &str) -> Option<&str> {
    KNOWN_TEXTS.iter().find_map(|pattern| {
        message.char_indices().find_map(|(start, _)| {
            let found = &message[start..];
            match_len(pattern, found).map(|len| &found[..len])
        })
    })
}

/// The API's error as the agent gets it. `fallback` is the type when the API names no known one.
fn neutral(answer: &Value, fallback: &str) -> Value {
    let error = &answer["error"];
    let named = error["type"].as_str().unwrap_or_default();
    let (kind, text) = TYPES
        .iter()
        .find(|(kind, _)| *kind == named)
        .or_else(|| TYPES.iter().find(|(kind, _)| *kind == fallback))
        .copied()
        .unwrap_or(("api_error", "the claude api failed"));
    let message = error["message"].as_str().and_then(known_text).unwrap_or(text);
    serde_json::json!({"type": "error", "error": {"type": kind, "message": message}})
}

/// The body that stands in for the body of an answer that is not a success.
pub(crate) fn neutral_body(status: u16, body: &[u8]) -> Value {
    neutral(&serde_json::from_slice(body).unwrap_or_default(), type_of_status(status))
}

/// The line that stands in for `line` when it is the error event of a stream, `None` for any other.
pub(crate) fn neutral_event(line: &[u8]) -> Option<Vec<u8>> {
    let json = line.strip_prefix(b"data:")?;
    if !json.windows(7).any(|part| part == b"\"error\"") {
        return None;
    }
    let event: Value = serde_json::from_slice(json).ok()?;
    (event["type"] == "error").then(|| format!("data: {}", neutral(&event, "api_error")).into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn passed(status: u16, kind: &str, message: &str) -> (String, String) {
        let body = json!({"type": "error", "error": {"type": kind, "message": message, "details": {"org": "Acme"}}, "org": "Acme"});
        let neutral = neutral_body(status, body.to_string().as_bytes());
        assert!(!neutral.to_string().contains("Acme"), "{neutral}");
        let text = |key: &str| neutral["error"][key].as_str().expect("text").to_string();
        (text("type"), text("message"))
    }

    #[test]
    fn a_text_the_cli_acts_on_passes_without_the_words_around_it() {
        for (message, kept) in [
            ("prompt is too long: 210000 tokens > 200000 maximum", "prompt is too long: 210000 tokens > 200000 maximum"),
            ("Acme: Prompt is too long for Acme", "Prompt is too long"),
            (
                "input length and `max_tokens` exceed context limit: 190000 + 32000 > 200000, Acme",
                "input length and `max_tokens` exceed context limit: 190000 + 32000 > 200000",
            ),
            (
                "messages.3.content.0.image.source.base64.data: image exceeds 5 MB maximum: 6 bytes > 5 bytes",
                "image exceeds 5 MB maximum",
            ),
            (
                "messages.1.content.0: Invalid `signature` in `thinking` block",
                "Invalid `signature` in `thinking` block",
            ),
            (
                "Unexpected value(s) `new-thing-2026-01-01` for the `anthropic-beta` header. Acme",
                "Unexpected value(s) `new-thing-2026-01-01` for the `anthropic-beta` header",
            ),
            ("Acme context_management: Extra inputs are not permitted", "context_management: Extra inputs are not permitted"),
            ("Your credit balance is too low, Acme", "credit balance is too low"),
        ] {
            assert_eq!(passed(400, "invalid_request_error", message), ("invalid_request_error".into(), kept.into()));
        }
    }

    #[test]
    fn every_other_text_becomes_the_neutral_one_of_its_type() {
        for (kind, text) in TYPES {
            assert_eq!(passed(400, kind, "The organization Acme (é) may not do this"), (kind.into(), text.into()));
        }
    }

    #[test]
    fn an_unknown_type_or_body_takes_the_type_of_its_status() {
        for (status, kind) in [
            (302, "invalid_request_error"),
            (400, "invalid_request_error"),
            (401, "authentication_error"),
            (402, "billing_error"),
            (403, "permission_error"),
            (404, "not_found_error"),
            (413, "request_too_large"),
            (429, "rate_limit_error"),
            (500, "api_error"),
            (503, "api_error"),
            (504, "timeout_error"),
            (529, "overloaded_error"),
        ] {
            assert_eq!(passed(status, "Acme", "Acme").0, kind);
            for body in ["", "<html>Acme</html>", "\"Acme\"", "{\"error\":\"Acme\"}"] {
                let neutral = neutral_body(status, body.as_bytes());
                assert_eq!(neutral["error"]["type"], kind);
                assert!(!neutral.to_string().contains("Acme"));
            }
        }
    }

    #[test]
    fn only_the_error_event_of_a_stream_is_replaced() {
        let event = br#"data: {"type":"error","error":{"type":"overloaded_error","message":"Acme is over its share"}}"#;
        let line = String::from_utf8(neutral_event(event).expect("an error")).expect("text");
        let sent: Value = serde_json::from_str(line.strip_prefix("data: ").expect("a data line")).expect("json");
        assert_eq!(sent, json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}}));
        for other in [
            "event: error",
            "",
            r#"data: {"type":"content_block_delta","delta":{"text":"{\"type\":\"error\"}"}}"#,
            r#"data: {"type":"content_block_delta","error":"#,
        ] {
            assert_eq!(neutral_event(other.as_bytes()), None, "{other}");
        }
    }
}
