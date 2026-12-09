//! Thread summaries shown after a thread's root in the room buffer:
//! ` [ Thread: Ssb Replies: 3 ]`.

use std::collections::HashMap;

use matrix_sdk::ruma::{EventId, MilliSecondsSinceUnixEpoch, OwnedEventId};

/// Shortest thread ID shown, in characters.
const MIN_ID_LEN: usize = 3;

#[derive(Default)]
struct Summary {
    /// Reply count from the server's bundled summary of the root.
    bundled: u64,
    /// Time of the latest reply the bundled count includes.
    bundled_latest: Option<MilliSecondsSinceUnixEpoch>,
    /// Replies seen in the timeline, with their times.
    seen: HashMap<OwnedEventId, MilliSecondsSinceUnixEpoch>,
}

impl Summary {
    fn count(&self) -> u64 {
        let Some(latest) = self.bundled_latest else {
            return self.bundled.max(self.seen.len() as u64);
        };
        let newer = self.seen.values().filter(|ts| **ts > latest).count();
        self.bundled + newer as u64
    }
}

#[derive(Default)]
pub struct Threads {
    summaries: HashMap<OwnedEventId, Summary>,
    /// Short IDs assigned to thread roots, unique within the room.
    ids: HashMap<OwnedEventId, String>,
}

impl Threads {
    /// Record the server's summary of the thread under `root`.
    pub fn set_bundled(
        &mut self,
        root: &EventId,
        count: u64,
        latest: Option<MilliSecondsSinceUnixEpoch>,
    ) {
        let summary = self.summaries.entry(root.to_owned()).or_default();
        summary.bundled = count;
        summary.bundled_latest = latest;
    }

    /// Record a reply in the thread under `root`. Returns whether it is new.
    pub fn add_reply(
        &mut self,
        root: &EventId,
        reply: &EventId,
        ts: MilliSecondsSinceUnixEpoch,
    ) -> bool {
        self.summaries
            .entry(root.to_owned())
            .or_default()
            .seen
            .insert(reply.to_owned(), ts)
            .is_none()
    }

    pub fn reply_count(&self, root: &EventId) -> u64 {
        self.summaries.get(root).map_or(0, Summary::count)
    }

    /// The short ID of the thread under `root`, assigning one if needed.
    /// Returns the roots whose IDs had to grow to stay unique.
    pub fn short_id(&mut self, root: &EventId) -> (String, Vec<OwnedEventId>) {
        if let Some(id) = self.ids.get(root) {
            return (id.clone(), Vec::new());
        }

        let full = id_chars(root);
        let mut len = MIN_ID_LEN.min(full.len());
        let mut grown = Vec::new();
        loop {
            let candidate: String = full.chars().take(len).collect();
            let clashes: Vec<OwnedEventId> = self
                .ids
                .iter()
                .filter(|(_, id)| id.starts_with(&candidate) || candidate.starts_with(id.as_str()))
                .map(|(other, _)| other.clone())
                .collect();
            if clashes.is_empty() || len >= full.len() {
                self.ids.insert(root.to_owned(), candidate.clone());
                return (candidate, grown);
            }
            len += 1;
            for other in clashes {
                let other_full = id_chars(&other);
                let longer: String = other_full.chars().take(len.max(
                    self.ids[&other].chars().count() + 1,
                )).collect();
                self.ids.insert(other.clone(), longer);
                if !grown.contains(&other) {
                    grown.push(other);
                }
            }
        }
    }

    /// The root whose short ID is `id`, if any.
    pub fn root_for_id(&self, id: &str) -> Option<OwnedEventId> {
        self.ids
            .iter()
            .find(|(_, short)| short.as_str() == id)
            .map(|(root, _)| root.clone())
    }
}

/// The characters a thread ID is taken from.
fn id_chars(root: &EventId) -> String {
    root.as_str()
        .trim_start_matches('$')
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect()
}

/// The indicator text for a thread with `count` replies, empty for none.
pub fn indicator(id: &str, count: u64, color: &str, reset: &str) -> String {
    if count == 0 {
        String::new()
    } else {
        format!(" {color}[ Thread: {id} Replies: {count} ]{reset}")
    }
}

#[cfg(test)]
mod tests {
    use matrix_sdk::ruma::{event_id, uint};

    use super::*;

    fn ts(ms: u64) -> MilliSecondsSinceUnixEpoch {
        MilliSecondsSinceUnixEpoch(uint!(0) + matrix_sdk::ruma::UInt::new(ms).unwrap())
    }

    #[test]
    fn counts_bundled_and_newer_replies_once() {
        let root = event_id!("$root:x");
        let mut threads = Threads::default();
        threads.set_bundled(root, 2, Some(ts(200)));
        // Already in the bundled count.
        assert!(threads.add_reply(root, event_id!("$a:x"), ts(100)));
        assert!(threads.add_reply(root, event_id!("$b:x"), ts(200)));
        assert_eq!(threads.reply_count(root), 2);
        // A live reply after the summary.
        assert!(threads.add_reply(root, event_id!("$c:x"), ts(300)));
        assert!(!threads.add_reply(root, event_id!("$c:x"), ts(300)));
        assert_eq!(threads.reply_count(root), 3);
    }

    #[test]
    fn counts_seen_replies_without_a_summary() {
        let root = event_id!("$root:x");
        let mut threads = Threads::default();
        assert_eq!(threads.reply_count(root), 0);
        threads.add_reply(root, event_id!("$a:x"), ts(1));
        assert_eq!(threads.reply_count(root), 1);
    }

    #[test]
    fn short_ids_are_unique_prefixes() {
        let mut threads = Threads::default();
        let (a, grown) = threads.short_id(event_id!("$Ssbk_HoDYLRo"));
        assert_eq!((a.as_str(), grown.len()), ("Ssb", 0));
        let (b, grown) = threads.short_id(event_id!("$SsbQ12345"));
        assert_eq!(b, "SsbQ");
        assert_eq!(grown, vec![event_id!("$Ssbk_HoDYLRo").to_owned()]);
        assert_eq!(threads.short_id(event_id!("$Ssbk_HoDYLRo")).0, "Ssbk");
        assert_eq!(
            threads.root_for_id("SsbQ"),
            Some(event_id!("$SsbQ12345").to_owned())
        );
        assert_eq!(threads.root_for_id("Ssb"), None);
    }

    #[test]
    fn indicator_is_empty_without_replies() {
        assert_eq!(indicator("Ssb", 0, "", ""), "");
        assert_eq!(indicator("Ssb", 3, "", ""), " [ Thread: Ssb Replies: 3 ]");
    }
}
