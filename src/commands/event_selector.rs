//! Pick a recent event in a room buffer the way `/reply` and `/redact` do:
//! by event ID, by 1-based index from the newest event, or by `/pattern/`.

use std::collections::HashSet;

use matrix_sdk::ruma::{EventId, OwnedEventId};
use weechat::{buffer::Buffer, Weechat};

const EVENT_ID_TAG_PREFIX: &str = "matrix_id_";

/// Resolve `argument` to an event in `buffer`.
pub(crate) fn select_event(
    buffer: &Buffer,
    argument: &str,
) -> Result<OwnedEventId, String> {
    if argument.starts_with('$') {
        return EventId::parse(argument)
            .map_err(|_| format!("Invalid Matrix event ID: {argument}"));
    }

    if let Some(index) = parse_index(argument) {
        return event_id_at_index(buffer, index).ok_or_else(|| {
            format!("No Matrix event found at index {argument}.")
        });
    }

    match parse_pattern(argument)? {
        Some(pattern) => {
            event_id_matching_pattern(buffer, pattern).ok_or_else(|| {
                format!("No unredacted Matrix event matches /{pattern}/.")
            })
        }
        None => Err(format!(
            "Expected an event ID, an index or /pattern/, got {argument}."
        )),
    }
}

/// The root of the thread whose reply `event_id` is shown as a copy in
/// the room buffer `buffer`, if it is one.
pub(crate) fn thread_root_of_copy(
    buffer: &Buffer,
    event_id: &EventId,
) -> Option<OwnedEventId> {
    let event_tag = format!("{EVENT_ID_TAG_PREFIX}{event_id}");
    buffer.lines().find_map(|line| {
        let tags = line.tags();
        if !tags.iter().any(|tag| tag.as_ref() == event_tag) {
            return None;
        }
        tags.iter()
            .find_map(|tag| tag.as_ref().strip_prefix("matrix_thread_copy_"))
            .and_then(|root| EventId::parse(root).ok())
    })
}

/// `1`, `0` and `-1` select the latest event; `2` or `-2` the one before.
fn parse_index(argument: &str) -> Option<usize> {
    let index = argument.parse::<isize>().ok()?;

    match index {
        0 | -1 => Some(1),
        n if n > 0 => Some(n as usize),
        n => n.checked_abs().map(|n| n as usize),
    }
}

fn parse_pattern(argument: &str) -> Result<Option<&str>, String> {
    let Some(pattern) = argument
        .strip_prefix('/')
        .and_then(|argument| argument.strip_suffix('/'))
    else {
        return Ok(None);
    };

    if pattern.is_empty() {
        Err("The pattern cannot be empty.".to_owned())
    } else {
        Ok(Some(pattern))
    }
}

fn line_event_id(line: &weechat::buffer::BufferLine) -> Option<OwnedEventId> {
    let tags = line.tags();

    if tags.iter().any(|tag| tag.as_ref() == "matrix_redacted") {
        return None;
    }

    tags.iter()
        .find_map(|tag| tag.as_ref().strip_prefix(EVENT_ID_TAG_PREFIX))
        .and_then(|event_id| EventId::parse(event_id).ok())
}

/// The `index`th most recent event, counting a multi-line message once.
fn event_id_at_index(buffer: &Buffer, index: usize) -> Option<OwnedEventId> {
    nth_distinct(
        buffer.lines().rev().filter_map(|line| line_event_id(&line)),
        index,
    )
}

/// The `index`th (1-based) distinct item of `ids`.
fn nth_distinct<I>(ids: I, index: usize) -> Option<OwnedEventId>
where
    I: Iterator<Item = OwnedEventId>,
{
    let mut seen = HashSet::new();
    ids.filter(|id| seen.insert(id.clone()))
        .nth(index.saturating_sub(1))
}

fn event_id_matching_pattern(
    buffer: &Buffer,
    pattern: &str,
) -> Option<OwnedEventId> {
    buffer.lines().rev().find_map(|line| {
        if !Weechat::remove_color(&line.message()).contains(pattern) {
            return None;
        }
        line_event_id(&line)
    })
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::owned_event_id;

    use super::{nth_distinct, parse_index, parse_pattern};

    #[test]
    fn index_counts_each_message_once() {
        let a = owned_event_id!("$a:x");
        let b = owned_event_id!("$b:x");
        // Newest first: a three-line message, then an older one.
        let ids = || vec![a.clone(), a.clone(), a.clone(), b.clone()].into_iter();
        assert_eq!(nth_distinct(ids(), 1), Some(a.clone()));
        assert_eq!(nth_distinct(ids(), 2), Some(b.clone()));
        assert_eq!(nth_distinct(ids(), 3), None);
    }

    #[test]
    fn index_accepts_recent_event_forms() {
        assert_eq!(parse_index("1"), Some(1));
        assert_eq!(parse_index("0"), Some(1));
        assert_eq!(parse_index("-1"), Some(1));
        assert_eq!(parse_index("4"), Some(4));
        assert_eq!(parse_index("-4"), Some(4));
        assert_eq!(parse_index("$abc"), None);
        assert_eq!(parse_index("/x/"), None);
    }

    #[test]
    fn pattern_uses_slash_delimiters() {
        assert_eq!(parse_pattern("/edit/"), Ok(Some("edit")));
        assert_eq!(parse_pattern("edit"), Ok(None));
        assert!(parse_pattern("//").is_err());
    }
}
