use clap::{App as Argparse, AppSettings as ArgParseSettings, Arg};
use matrix_sdk::ruma::{
    events::{
        relation::{InReplyTo, Reply, Thread},
        room::message::{Relation, RoomMessageEventContent},
        Mentions,
    },
    EventId, OwnedEventId, OwnedUserId,
};
use weechat::{
    buffer::Buffer,
    hooks::{Command, CommandCallback, CommandSettings},
    Args, Prefix, Weechat,
};

use super::parse_and_run;
use crate::{room::sender_in_buffer, Servers};

const EVENT_ID_TAG_PREFIX: &str = "matrix_id_";

fn message_matches_pattern(message: &str, pattern: &str) -> bool {
    message.contains(pattern)
}

pub struct ReplyCommand {
    servers: Servers,
}

impl ReplyCommand {
    pub fn create(servers: &Servers) -> Result<Command, ()> {
        let settings = CommandSettings::new("reply")
            .description("Reply to a Matrix event in the current room.")
            .add_argument("[event-id|index|/pattern/] <message>")
            .arguments_description(
                "event-id: The Matrix event ID to reply to.
    index: 1-based recent event index. 1, 0, or -1 select the latest event; \
           2 or -2 select the event before that.
  pattern: A case-sensitive substring enclosed in slashes. The most recent \
           unredacted message containing it is selected.
  message: Reply message text. If no event ID or index is given, all text is \
           sent as a reply to the latest Matrix event in the buffer.",
            );

        Command::new(
            settings,
            ReplyCommand {
                servers: servers.clone(),
            },
        )
    }

    fn latest_event_id(buffer: &Buffer) -> Option<OwnedEventId> {
        Self::event_id_at_index(buffer, 1)
    }

    fn event_id_at_index(
        buffer: &Buffer,
        index: usize,
    ) -> Option<OwnedEventId> {
        buffer
            .lines()
            .rev()
            .filter_map(|line| {
                let tags = line.tags();

                if tags.iter().any(|tag| tag.as_ref() == "matrix_redacted") {
                    return None;
                }

                tags.iter()
                    .find_map(|tag| {
                        tag.as_ref().strip_prefix(EVENT_ID_TAG_PREFIX)
                    })
                    .and_then(|event_id| EventId::parse(event_id).ok())
            })
            .nth(index.saturating_sub(1))
    }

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
            Err("The reply pattern cannot be empty.".to_owned())
        } else {
            Ok(Some(pattern))
        }
    }

    fn event_id_matching_pattern(
        buffer: &Buffer,
        pattern: &str,
    ) -> Option<OwnedEventId> {
        buffer.lines().rev().find_map(|line| {
            let tags = line.tags();

            if tags.iter().any(|tag| tag.as_ref() == "matrix_redacted")
                || !message_matches_pattern(
                    &Weechat::remove_color(&line.message()),
                    pattern,
                )
            {
                return None;
            }

            tags.iter()
                .find_map(|tag| tag.as_ref().strip_prefix(EVENT_ID_TAG_PREFIX))
                .and_then(|event_id| EventId::parse(event_id).ok())
        })
    }

    fn parse_arguments(
        buffer: &Buffer,
        arguments: Option<Vec<&str>>,
    ) -> Result<(OwnedEventId, String), String> {
        let Some(arguments) =
            arguments.filter(|arguments| !arguments.is_empty())
        else {
            return Err(
                "Usage: /reply [event-id|index|/pattern/] <message>".to_owned()
            );
        };

        let (event_id, message) = if let Some((first, rest)) =
            arguments.split_first()
        {
            if first.starts_with('$') && EventId::parse(*first).is_err() {
                return Err(format!("Invalid Matrix event ID: {}", first));
            }

            if let Ok(event_id) = EventId::parse(*first) {
                (event_id, rest.join(" "))
            } else if let Some(index) = Self::parse_index(first) {
                let event_id = Self::event_id_at_index(buffer, index)
                    .ok_or_else(|| {
                        format!(
                            "No Matrix event found at reply index {}.",
                            first
                        )
                    })?;

                (event_id, rest.join(" "))
            } else if let Some(pattern) = Self::parse_pattern(first)? {
                let event_id = Self::event_id_matching_pattern(buffer, pattern)
                    .ok_or_else(|| {
                        format!(
                            "No unredacted Matrix event matches /{}/.",
                            pattern
                        )
                    })?;

                (event_id, rest.join(" "))
            } else {
                let event_id =
                    Self::latest_event_id(buffer).ok_or_else(|| {
                        "No Matrix event found to reply to.".to_owned()
                    })?;

                (event_id, arguments.join(" "))
            }
        } else {
            unreachable!("empty arguments were filtered above");
        };

        if message.is_empty() {
            Err("Reply message cannot be empty.".to_owned())
        } else {
            Ok((event_id, message))
        }
    }

    fn parser() -> Argparse<'static, 'static> {
        Argparse::new("reply")
            .settings(&[
                ArgParseSettings::AllowLeadingHyphen,
                ArgParseSettings::DisableHelpFlags,
                ArgParseSettings::DisableVersion,
            ])
            .arg(Arg::with_name("arguments").multiple(true))
    }

    fn reply(&self, buffer: &Buffer, event_id: OwnedEventId, message: String) {
        if let Some(room) = self.servers.find_room(buffer) {
            let thread_root = buffer
                .get_localvar("thread_root")
                .and_then(|root| EventId::parse(root.as_ref()).ok());
            let content = room.text_message_content(buffer, message);
            let sender = sender_in_buffer(buffer, &event_id);
            Weechat::spawn(async move {
                let mention = room.reply_mention(&event_id, sender).await;
                room.send_message(reply_content(
                    content,
                    event_id,
                    thread_root,
                    mention,
                ))
                .await
            })
            .detach();
        } else {
            Weechat::print(
                "The /reply command needs to be run in a Matrix room buffer.",
            );
        }
    }
}

impl CommandCallback for ReplyCommand {
    fn callback(&mut self, _: &Weechat, buffer: &Buffer, arguments: Args) {
        parse_and_run(Self::parser(), arguments, |args| {
            match Self::parse_arguments(
                buffer,
                args.values_of("arguments").map(|v| v.collect()),
            ) {
                Ok((event_id, message)) => {
                    self.reply(buffer, event_id, message)
                }
                Err(error) => buffer.print(&format!(
                    "{}matrix: {}",
                    Weechat::prefix(Prefix::Error),
                    error
                )),
            }
        });
    }
}

/// Make `content` a reply to `event_id` that also mentions `mention`.
fn reply_content(
    mut content: RoomMessageEventContent,
    event_id: OwnedEventId,
    thread_root: Option<OwnedEventId>,
    mention: Option<OwnedUserId>,
) -> RoomMessageEventContent {
    if let Some(user_id) = mention {
        content = content.add_mentions(Mentions::with_user_ids([user_id]));
    }
    content.relates_to = Some(match thread_root {
        Some(thread_root) => {
            Relation::Thread(Thread::plain(thread_root, event_id))
        }
        None => Relation::Reply(Reply::new(InReplyTo::new(event_id))),
    });
    content
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{
        events::{
            room::message::{Relation, RoomMessageEventContent},
            Mentions,
        },
        owned_event_id, owned_user_id,
    };

    use super::{message_matches_pattern, reply_content, ReplyCommand};

    #[test]
    fn reply_index_accepts_recent_event_forms() {
        assert_eq!(Some(1), ReplyCommand::parse_index("1"));
        assert_eq!(Some(1), ReplyCommand::parse_index("0"));
        assert_eq!(Some(1), ReplyCommand::parse_index("-1"));
        assert_eq!(Some(2), ReplyCommand::parse_index("2"));
        assert_eq!(Some(2), ReplyCommand::parse_index("-2"));
        assert_eq!(None, ReplyCommand::parse_index("abc"));
    }

    #[test]
    fn reply_pattern_uses_slash_delimiters() {
        assert_eq!(Ok(Some("needle")), ReplyCommand::parse_pattern("/needle/"));
        assert_eq!(Ok(None), ReplyCommand::parse_pattern("needle"));
        assert_eq!(Ok(None), ReplyCommand::parse_pattern("/needle"));
    }

    #[test]
    fn reply_pattern_rejects_empty_match() {
        assert_eq!(
            Err("The reply pattern cannot be empty.".to_owned()),
            ReplyCommand::parse_pattern("//")
        );
    }

    #[test]
    fn reply_pattern_matches_message_substrings() {
        assert!(message_matches_pattern(
            "the self-hosted version",
            "self-hosted"
        ));
        assert!(!message_matches_pattern(
            "the hosted version",
            "self-hosted"
        ));
    }

    #[test]
    fn reply_content_sets_reply_relation() {
        let event_id = owned_event_id!("$replyevent:example.org");
        let content = reply_content(
            RoomMessageEventContent::text_plain("Thanks"),
            event_id.clone(),
            None,
            None,
        );

        let Some(Relation::Reply(reply)) = content.relates_to else {
            panic!("reply command must create a Matrix reply relation");
        };

        assert_eq!(event_id, reply.in_reply_to.event_id);
    }

    #[test]
    fn command_parser_discards_the_hook_command_name() {
        let matches = ReplyCommand::parser()
            .get_matches_from_safe(vec![
                "reply",
                "$chosen:example.org",
                "message",
            ])
            .unwrap();
        let arguments: Vec<_> =
            matches.values_of("arguments").unwrap().collect();

        assert_eq!(vec!["$chosen:example.org", "message"], arguments);
    }

    #[test]
    fn command_parser_accepts_negative_reply_indexes() {
        let matches = ReplyCommand::parser()
            .get_matches_from_safe(vec!["reply", "-2", "message"])
            .unwrap();
        let arguments: Vec<_> =
            matches.values_of("arguments").unwrap().collect();

        assert_eq!(vec!["-2", "message"], arguments);
    }

    #[test]
    fn reply_content_keeps_thread_relation_in_thread_buffer() {
        let event_id = owned_event_id!("$replyevent:example.org");
        let thread_root = owned_event_id!("$threadroot:example.org");
        let content = reply_content(
            RoomMessageEventContent::text_plain("Thanks"),
            event_id.clone(),
            Some(thread_root.clone()),
            None,
        );

        let Some(Relation::Thread(thread)) = content.relates_to else {
            panic!("reply from a thread buffer must stay in that thread");
        };

        assert_eq!(thread_root, thread.event_id);
        assert_eq!(
            event_id,
            thread.in_reply_to.expect("fallback reply target").event_id
        );
        assert!(thread.is_falling_back);
    }

    #[test]
    fn replies_mention_the_sender_and_keep_other_mentions() {
        let alice = owned_user_id!("@alice:example.org");
        let bob = owned_user_id!("@bob:example.org");
        let content = reply_content(
            RoomMessageEventContent::text_markdown("**Thanks**")
                .add_mentions(Mentions::with_user_ids([bob.clone()])),
            owned_event_id!("$replyevent:example.org"),
            None,
            Some(alice.clone()),
        );

        let json = serde_json::to_value(&content).unwrap();
        assert_eq!("<strong>Thanks</strong>", json["formatted_body"]);
        assert_eq!(
            "$replyevent:example.org",
            json["m.relates_to"]["m.in_reply_to"]["event_id"]
        );
        let user_ids = content.mentions.unwrap().user_ids;
        assert_eq!(2, user_ids.len());
        assert!(user_ids.contains(&alice) && user_ids.contains(&bob));
    }

    #[test]
    fn command_parser_accepts_reply_pattern() {
        let matches = ReplyCommand::parser()
            .get_matches_from_safe(vec!["reply", "/needle/", "message"])
            .unwrap();
        let arguments: Vec<_> =
            matches.values_of("arguments").unwrap().collect();

        assert_eq!(vec!["/needle/", "message"], arguments);
    }
}
