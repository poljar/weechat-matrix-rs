use clap::{App as Argparse, AppSettings as ArgParseSettings, Arg};
use std::collections::HashSet;

use matrix_sdk::ruma::{EventId, OwnedEventId, UserId};
use weechat::{
    buffer::Buffer,
    hooks::{Command, CommandCallback, CommandSettings},
    Args, Prefix, Weechat,
};

use super::parse_and_run;
use crate::{utils::ToTag, Servers};

const EVENT_ID_TAG_PREFIX: &str = "matrix_id_";

fn message_matches_pattern(message: &str, pattern: &str) -> bool {
    message.contains(pattern)
}

/// The event ID tagged on a line, if it is an unredacted event.
fn line_event_id(tags: &[String]) -> Option<OwnedEventId> {
    if tags.iter().any(|tag| tag == "matrix_redacted") {
        return None;
    }
    tags.iter()
        .find_map(|tag| tag.strip_prefix(EVENT_ID_TAG_PREFIX))
        .and_then(|event_id| EventId::parse(event_id).ok())
}

/// The own user's unredacted events in `lines` (newest first), each once,
/// keeping those with a line containing `pattern` if one is given.
fn own_event_ids(
    lines: &[(Vec<String>, String)],
    own_tag: &str,
    pattern: Option<&str>,
) -> Vec<OwnedEventId> {
    let mut seen = HashSet::new();

    lines
        .iter()
        .filter(|(tags, _)| tags.iter().any(|tag| tag == own_tag))
        .filter(|(_, text)| {
            pattern.map_or(true, |p| message_matches_pattern(text, p))
        })
        .filter_map(|(tags, _)| line_event_id(tags))
        .filter(|event_id| seen.insert(event_id.clone()))
        .collect()
}

pub struct RedactCommand {
    servers: Servers,
}

impl RedactCommand {
    pub fn create(servers: &Servers) -> Result<Command, ()> {
        let settings = CommandSettings::new("redact")
            .description("Redact a Matrix event in the current room.")
            .add_argument("[event-id|index|/pattern/] [reason...]")
            .arguments_description(
                "event-id: The Matrix event ID to redact.
    index: 1-based index of your recent unredacted messages. 1, 0, or -1 \
           select your latest message; 2 or -2 the one before that.
  pattern: A case-sensitive substring enclosed in slashes, spaces \
           included. Your most recent unredacted message containing it is \
           selected. An unclosed pattern is an error.
   reason: Optional reason for the redaction. If no event ID or index is given, \
           all text is used as the reason for redacting the latest unredacted \
           event.",
            );

        Command::new(
            settings,
            RedactCommand {
                servers: servers.clone(),
            },
        )
    }

    /// The buffer's lines, newest first, as tags and uncolored text.
    fn lines_newest_first(buffer: &Buffer) -> Vec<(Vec<String>, String)> {
        buffer
            .lines()
            .rev()
            .map(|line| {
                let tags =
                    line.tags().iter().map(|tag| tag.to_string()).collect();
                (tags, Weechat::remove_color(&line.message()))
            })
            .collect()
    }

    fn parse_index(argument: &str) -> Option<usize> {
        let index = argument.parse::<isize>().ok()?;

        match index {
            0 | -1 => Some(1),
            n if n > 0 => Some(n as usize),
            n => n.checked_abs().map(|n| n as usize),
        }
    }

    /// Split `text` starting with `/pattern/` into the pattern and the
    /// rest. Text not starting with `/` has no pattern; an unclosed or
    /// empty pattern is an error, so a typo never redacts the wrong event.
    fn parse_pattern(text: &str) -> Result<Option<(&str, &str)>, String> {
        let Some(body) = text.strip_prefix('/') else {
            return Ok(None);
        };
        let Some((pattern, rest)) = body.split_once('/') else {
            return Err(format!(
                "Unterminated pattern in {text}; use /pattern/ [reason]."
            ));
        };

        if pattern.is_empty() {
            Err("The redaction pattern cannot be empty.".to_owned())
        } else {
            Ok(Some((pattern, rest.trim())))
        }
    }

    /// An index, a pattern or no target picks only `own_user_id`'s
    /// messages; an event ID can name anyone's.
    fn parse_arguments(
        buffer: &Buffer,
        own_user_id: &UserId,
        arguments: Option<Vec<&str>>,
    ) -> Result<(OwnedEventId, Option<String>), String> {
        let own_tag = own_user_id.to_tag();
        let lines = Self::lines_newest_first(buffer);
        let own = |pattern: Option<&str>| own_event_ids(&lines, &own_tag, pattern);
        let latest = || {
            own(None)
                .into_iter()
                .next()
                .ok_or_else(|| "No message of yours to redact.".to_owned())
        };

        let Some(arguments) = arguments else {
            return latest().map(|event_id| (event_id, None));
        };

        let Some((first, rest)) = arguments.split_first() else {
            return latest().map(|event_id| (event_id, None));
        };

        if first.starts_with('$') && EventId::parse(*first).is_err() {
            return Err(format!("Invalid Matrix event ID: {}", first));
        }

        if let Ok(event_id) = EventId::parse(*first) {
            let reason = if rest.is_empty() {
                None
            } else {
                Some(rest.join(" "))
            };

            Ok((event_id, reason))
        } else if let Some(index) = Self::parse_index(first) {
            let reason = if rest.is_empty() {
                None
            } else {
                Some(rest.join(" "))
            };

            own(None)
                .into_iter()
                .nth(index - 1)
                .map(|event_id| (event_id, reason))
                .ok_or_else(|| {
                    format!("No message of yours at redaction index {first}.")
                })
        } else if let Some((pattern, reason)) =
            Self::parse_pattern(&arguments.join(" "))?
        {
            let reason = (!reason.is_empty()).then(|| reason.to_owned());

            own(Some(pattern))
                .into_iter()
                .next()
                .map(|event_id| (event_id, reason))
                .ok_or_else(|| {
                    format!("No message of yours matches /{pattern}/.")
                })
        } else {
            latest().map(|event_id| (event_id, Some(arguments.join(" "))))
        }
    }

    fn redact(
        &self,
        buffer: &Buffer,
        event_id: OwnedEventId,
        reason: Option<String>,
    ) {
        if let Some(room) = self.servers.find_room(buffer) {
            Weechat::spawn(async move {
                room.send_redaction(event_id, reason).await
            })
            .detach();
        } else {
            Weechat::print(
                "The /redact command needs to be run in a Matrix room buffer.",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{message_matches_pattern, own_event_ids, RedactCommand};

    #[test]
    fn redaction_index_accepts_recent_event_forms() {
        assert_eq!(Some(1), RedactCommand::parse_index("1"));
        assert_eq!(Some(1), RedactCommand::parse_index("0"));
        assert_eq!(Some(1), RedactCommand::parse_index("-1"));
        assert_eq!(Some(2), RedactCommand::parse_index("2"));
        assert_eq!(Some(2), RedactCommand::parse_index("-2"));
    }

    #[test]
    fn redaction_index_rejects_non_indices() {
        assert_eq!(None, RedactCommand::parse_index("reason"));
        assert_eq!(None, RedactCommand::parse_index("$event:example.org"));
    }

    #[test]
    fn redaction_pattern_uses_slash_delimiters() {
        assert_eq!(
            Ok(Some(("needle", ""))),
            RedactCommand::parse_pattern("/needle/")
        );
        assert_eq!(
            Ok(Some(("two words", "a reason"))),
            RedactCommand::parse_pattern("/two words/ a reason")
        );
        assert_eq!(Ok(None), RedactCommand::parse_pattern("needle"));
        assert!(RedactCommand::parse_pattern("/needle").is_err());
        assert!(RedactCommand::parse_pattern("/two words").is_err());
    }

    #[test]
    fn redaction_pattern_rejects_empty_match() {
        assert_eq!(
            Err("The redaction pattern cannot be empty.".to_owned()),
            RedactCommand::parse_pattern("//")
        );
    }

    #[test]
    fn only_own_messages_are_selected_and_counted_once() {
        use matrix_sdk::ruma::event_id;

        let line = |event: &str, sender: &str, text: &str| {
            (
                vec![
                    format!("matrix_id_{event}"),
                    format!("matrix_sender_{sender}"),
                ],
                text.to_owned(),
            )
        };
        let me = "@me:example.org";
        let other = "@other:example.org";
        let own_tag = format!("matrix_sender_{me}");
        let lines = vec![
            line("$c:x", other, "needle latest"),
            line("$b:x", me, "line two"),
            line("$b:x", me, "line one needle"),
            line("$a:x", me, "needle oldest"),
        ];

        assert_eq!(
            own_event_ids(&lines, &own_tag, None),
            vec![event_id!("$b:x").to_owned(), event_id!("$a:x").to_owned()]
        );
        assert_eq!(
            own_event_ids(&lines, &own_tag, Some("needle")).first(),
            Some(&event_id!("$b:x").to_owned())
        );
    }

    #[test]
    fn redaction_pattern_matches_message_substrings() {
        assert!(message_matches_pattern(
            "the self-hosted version",
            "self-hosted"
        ));
        assert!(!message_matches_pattern(
            "the hosted version",
            "self-hosted"
        ));
    }
}

impl CommandCallback for RedactCommand {
    fn callback(&mut self, _: &Weechat, buffer: &Buffer, arguments: Args) {
        let parser = Argparse::new("redact")
            .about("Redact a Matrix event in the current room.")
            .settings(&[
                ArgParseSettings::DisableHelpFlags,
                ArgParseSettings::DisableVersion,
            ])
            .arg(
                Arg::with_name("arguments")
                    .multiple(true)
                    .allow_hyphen_values(true),
            );

        parse_and_run(parser, arguments, |matches| {
            let arguments = matches.values_of("arguments").map(|a| a.collect());

            let Some(room) = self.servers.find_room(buffer) else {
                Weechat::print(
                    "The /redact command needs to be run in a Matrix room buffer.",
                );
                return;
            };

            match Self::parse_arguments(buffer, &room.own_user_id(), arguments) {
                Ok((event_id, reason)) => self.redact(buffer, event_id, reason),
                Err(error) => Weechat::print(&format!(
                    "{}{}",
                    Weechat::prefix(Prefix::Error),
                    error
                )),
            }
        });
    }
}
