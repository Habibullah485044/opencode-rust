//! Small text helpers for what one agent hands another. Moved from
//! `company.rs` (H-company-split, no logic change).

use serde_json::Value;

pub(super) fn first_line(text: &str) -> String {
    clip(text.lines().find(|l| !l.trim().is_empty()).unwrap_or("-").trim(), 200)
}

/// An agent's own words: its report without the header line and the
/// "Files written" line (`subagent::report`).
pub(super) fn body(report: &str) -> &str {
    let mut rest = report;
    for prefix in ["[subagent ", "Files written:"] {
        if rest.starts_with(prefix) {
            rest = rest.split_once('\n').map_or("", |(_, r)| r);
        }
    }
    rest.trim()
}

/// At most `max` characters of `text`.
pub(super) fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max).collect::<String>() + "…"
}

/// The first JSON value in `text` that starts with `open` and is `wanted`:
/// a model's reply may have prose or a code fence around it, and an agent's
/// report starts with a `[subagent …]` line that is not JSON.
pub(super) fn first_json(text: &str, open: char, wanted: impl Fn(&Value) -> bool) -> Option<Value> {
    text.char_indices().filter(|&(_, c)| c == open).find_map(|(at, _)| {
        let mut values = serde_json::Deserializer::from_str(&text[at..]).into_iter::<Value>();
        match values.next() {
            Some(Ok(v)) if wanted(&v) => Some(v),
            _ => None,
        }
    })
}
