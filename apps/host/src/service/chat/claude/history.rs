//! The conversation a Claude Code session already holds, read from the file
//! the agent keeps of it: `projects/<folder>/<session>.jsonl` in the agent's
//! configuration directory.
//!
//! One JSON object per line. The entries of a conversation carry a `uuid`
//! and the `parentUuid` of the entry before them, so the file is a tree: a
//! session resumed part of the way grows a new branch. The conversation is
//! the chain from the newest entry back to the root.
//!
//! The format is the agent's own and not documented. Whatever cannot be read
//! is left out, and the chat says earlier messages are not available.

use std::{
    collections::BTreeMap,
    io::{BufRead, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

use serde_json::Value;
use tmux_agent_protocol::v1::{self, ChatItemKind as Kind};

use super::{Reader, Said, said, taken_mid_turn};
use crate::service::chat::items::{self, string};

/// How much of the end of a session's file is read first. A conversation
/// whose chain runs off it is read again from twice as far back, up to
/// [`MAX_TAIL_BYTES`]; one longer than that opens on its newest part.
pub(in crate::service::chat) const TAIL_BYTES: u64 = 8 * 1024 * 1024;
const MAX_TAIL_BYTES: u64 = 64 * 1024 * 1024;
/// The most entries one conversation is followed back through.
const MAX_CHAIN: usize = 20_000;
/// A window that holds this much of the conversation is not read again from
/// further back: it opens on its newest part. Fewer is a window a few large
/// messages filled, images mostly.
const ENOUGH_CHAIN: usize = 64;

pub(in crate::service::chat) struct History {
    /// Oldest first.
    pub(super) items: Vec<v1::ChatItem>,
    /// False when the conversation has more than could be read.
    pub(super) complete: bool,
    /// Where the conversation stands: the tools still running, and the
    /// message its last block belongs to.
    pub(super) reader: Box<Reader>,
    /// The name the session goes by in its file: the newest the user gave
    /// it, else the newest the agent gave it. Empty when it has none.
    pub(super) name: String,
}

impl History {
    fn unavailable() -> Self {
        Self {
            items: Vec::new(),
            complete: false,
            reader: Box::default(),
            name: String::new(),
        }
    }
}

/// The newest name of each kind the end of a session's file holds. The
/// agent writes them again with every turn, so the end of the file has them.
#[derive(Default)]
struct Names {
    /// The user's: a rename, `--name`.
    custom: String,
    /// The one the agent made up.
    ai: String,
    agent: String,
}

impl Names {
    fn read(&mut self, entry: &Value) {
        let (name, field) = match string(entry, "type") {
            "custom-title" => (&mut self.custom, "customTitle"),
            "ai-title" => (&mut self.ai, "aiTitle"),
            "agent-name" => (&mut self.agent, "agentName"),
            _ => return,
        };
        string(entry, field).trim().clone_into(name);
    }

    fn best(self) -> String {
        [self.custom, self.ai, self.agent]
            .into_iter()
            .find(|name| !name.is_empty())
            .unwrap_or_default()
    }
}

/// The session's file, if it has one. `Err` for a session id that is not
/// one: an id is a UUID, so it names nothing but a file of that name.
fn session_file(configuration: &Path, session: &str) -> Result<Option<PathBuf>, ()> {
    let session = uuid::Uuid::parse_str(session).map_err(drop)?.to_string();
    let Ok(projects) = std::fs::read_dir(configuration.join("projects")) else {
        return Ok(None);
    };
    Ok(projects
        .flatten()
        .map(|project| project.path().join(format!("{session}.jsonl")))
        .find(|file| file.is_file()))
}

/// The session's own file holds a message. A copy's holds none until
/// something is said in it, though the agent may have named it there already.
pub(in crate::service::chat) fn has_record(configuration: &Path, session: &str) -> bool {
    last_message(configuration, session).is_some()
}

struct Entry {
    parent: Option<String>,
    value: Value,
}

type Entries = BTreeMap<String, Entry>;

/// The entries of the end of the file, read far enough back to hold the
/// chain from `leaf`, or from the newest entry when there is none: the
/// window grows while the chain runs off its start, up to `max_window`.
/// Answers the entries, the leaf, which is `None` when the file holds no
/// entry, and the name the window gives the session.
fn read_back(
    file: &Path,
    leaf: Option<&str>,
    max_window: u64,
) -> Option<(Entries, Option<String>, String)> {
    let mut window = TAIL_BYTES;
    loop {
        let (entries, newest, whole, name) = read_entries(file, window)?;
        let leaf = leaf.map(str::to_owned).or(newest);
        let short = !whole
            && window < max_window
            && leaf.as_ref().is_none_or(|leaf| runs_off(&entries, leaf));
        if !short {
            return Some((entries, leaf, name));
        }
        window *= 2;
    }
}

/// The chain from `leaf` ends at an entry whose parent was not read: it
/// started before what was read of the file.
fn runs_off(entries: &Entries, leaf: &str) -> bool {
    if !entries.contains_key(leaf) {
        return true;
    }
    let (ids, _) = chain(entries, leaf);
    ids.len() < ENOUGH_CHAIN
        && ids
            .last()
            .and_then(|id| entries[id].parent.as_ref())
            .is_some_and(|parent| !entries.contains_key(parent))
}

/// The entries of the last `window` bytes of the file by their id, the id of
/// the newest, whether that was the whole file, and the name they give the
/// session.
fn read_entries(file: &Path, window: u64) -> Option<(Entries, Option<String>, bool, String)> {
    let mut file = std::fs::File::open(file).ok()?;
    let length = file.metadata().ok()?.len();
    let cut = length > window;
    if cut {
        file.seek(SeekFrom::Start(length - window)).ok()?;
    }
    let mut reader = std::io::BufReader::new(file.take(window));
    let mut line = Vec::new();
    if cut {
        // What is left of the line the cut fell in.
        reader.read_until(b'\n', &mut line).ok()?;
    }
    let mut entries = BTreeMap::new();
    let mut newest = None;
    let mut names = Names::default();
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line).ok()? == 0 {
            break;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        names.read(&value);
        // A subagent's entries are a conversation of its own.
        let uuid = string(&value, "uuid");
        if uuid.is_empty() || value["isSidechain"].as_bool() == Some(true) {
            continue;
        }
        newest = Some(uuid.to_owned());
        entries.insert(
            uuid.to_owned(),
            Entry {
                parent: value["parentUuid"].as_str().map(str::to_owned),
                value,
            },
        );
    }
    Some((entries, newest, !cut, names.best()))
}

/// The ids from `leaf` back to the root, newest first, and whether the root
/// was reached.
fn chain(entries: &BTreeMap<String, Entry>, leaf: &str) -> (Vec<String>, bool) {
    let mut ids = Vec::new();
    let mut next = Some(leaf.to_owned());
    while let Some(id) = next {
        let Some(entry) = entries.get(&id) else {
            return (ids, false);
        };
        if ids.len() >= MAX_CHAIN {
            return (ids, false);
        }
        // A conversation that was compacted starts again at its summary;
        // what came before is not the agent's conversation any more.
        let compacted = !string(&entry.value, "logicalParentUuid").is_empty();
        next = entry.parent.clone();
        ids.push(id);
        if compacted && next.is_none() {
            return (ids, false);
        }
    }
    (ids, true)
}

/// Reads the conversation of `session`. `rewound` is the message a rewind
/// dropped. Until a message follows the rewind, the newest entry is of the
/// branch that was left behind, and the conversation ends before `rewound`;
/// once one does, the newest entry is of a branch `rewound` is not on.
#[cfg(test)]
pub(in crate::service::chat) fn load(
    configuration: &Path,
    session: &str,
    rewound: &str,
) -> History {
    load_restarted(configuration, session, rewound, "")
}

/// `resumed_at` is the last entry the new process inherited after a rewind
/// or fork. A Bash process started before that entry was not inherited.
pub(super) fn load_restarted(
    configuration: &Path,
    session: &str,
    rewound: &str,
    resumed_at: &str,
) -> History {
    let file = match session_file(configuration, session) {
        Ok(Some(file)) => file,
        // A session that has said nothing yet has no file.
        Ok(None) => {
            return History {
                complete: true,
                ..History::unavailable()
            };
        }
        Err(()) => return History::unavailable(),
    };
    let Some((entries, Some(newest), name)) = read_back(&file, None, MAX_TAIL_BYTES) else {
        return History::unavailable();
    };
    // A rewind does not take the name back: it is the session's, not part
    // of its conversation.
    History {
        name,
        ..read_chain(&entries, &newest, rewound, resumed_at)
    }
}

/// Reads the conversation of `session` as it was up to and including the
/// entry `through`: what a copy cut there holds.
pub(in crate::service::chat) fn load_through(
    configuration: &Path,
    session: &str,
    through: &str,
) -> History {
    let Ok(Some(file)) = session_file(configuration, session) else {
        return History::unavailable();
    };
    match read_back(&file, Some(through), MAX_TAIL_BYTES) {
        // Without the source's name: the copy is not called that.
        Some((entries, _, _)) if entries.contains_key(through) => {
            read_chain(&entries, through, "", through)
        }
        _ => History::unavailable(),
    }
}

/// The newest message of `session`'s conversation, the user's or the
/// agent's: where a copy of all of it is cut. `None` when there is none.
pub(in crate::service::chat) fn last_message(
    configuration: &Path,
    session: &str,
) -> Option<String> {
    let file = session_file(configuration, session).ok()??;
    // Only the newest message is wanted: the first window has it.
    let (entries, newest, _, _) = read_entries(&file, TAIL_BYTES)?;
    let (ids, _) = chain(&entries, &newest?);
    ids.into_iter()
        .find(|id| matches!(string(&entries[id].value, "type"), "assistant" | "user"))
}

/// The conversation from `leaf` back to its root, as items, without
/// `rewound` and what came before it on that chain.
fn read_chain(
    entries: &BTreeMap<String, Entry>,
    leaf: &str,
    rewound: &str,
    resumed_at: &str,
) -> History {
    let (mut ids, rooted) = chain(entries, leaf);
    if let Some(dropped) = ids.iter().position(|id| id == rewound) {
        ids.drain(..=dropped);
    }
    let mut reader = Reader::default();
    // Subagents started side by side each record their start as an entry of
    // its own, and only one of those is on the chain: what the others were
    // asked to do is learnt from the entries beside it.
    for entry in entries.values() {
        reader.learn_launch(&entry.value);
    }
    let mut items = Vec::new();
    let mut inherited = None;
    let mut previous = None;
    for id in ids.iter().rev() {
        if previous == Some(resumed_at) {
            inherited = Some(items.len());
        }
        previous = Some(id.as_str());
        let entry = &entries[id].value;
        match string(entry, "type") {
            "assistant" => {
                items.extend(reader.take_woken());
                items.extend(reader.assistant(entry));
            }
            "user" => {
                reader.woke(entry);
                for finished in reader.results(entry) {
                    // A tool's row stays where the tool was called.
                    match items.iter_mut().find(|item| item.id == finished.id) {
                        Some(item) => *item = finished,
                        None => items.push(finished),
                    }
                }
                let (kind, text, attachments) = match said(entry) {
                    Said::User(text, attachments) => {
                        reader.drop_woken();
                        (Kind::User, text, attachments)
                    }
                    Said::Interrupted => (Kind::Notice, "Interrupted".to_owned(), Vec::new()),
                    Said::Nothing => continue,
                };
                let mut item = items::text(id.as_str(), kind, text);
                item.attachments = attachments;
                item.rewindable = kind == Kind::User;
                item.at_unix_millis = items::unix_millis(string(entry, "timestamp"));
                items.push(item);
            }
            "attachment" => {
                if let Some(item) = taken_mid_turn(entry) {
                    reader.drop_woken();
                    items.push(item);
                }
            }
            "system" if string(entry, "subtype") == "compact_boundary" => {
                // The session's record names its fields in camel case.
                let text = super::compacted(&entry["compactMetadata"]);
                items.push(items::text(id.as_str(), Kind::Notice, text));
            }
            _ => {}
        }
    }
    if previous == Some(resumed_at) {
        inherited = Some(items.len());
    }
    // Tools that ran side by side each record their result as an entry of
    // its own, and only one of those is on the chain. A tool the chain left
    // running may have its result in an entry beside it.
    if reader.has_open() {
        let on_chain: std::collections::BTreeSet<&String> = ids.iter().collect();
        for (id, entry) in entries {
            if on_chain.contains(id) || string(&entry.value, "type") != "user" {
                continue;
            }
            for finished in reader.results(&entry.value) {
                if let Some(item) = items.iter_mut().find(|item| item.id == finished.id) {
                    *item = finished;
                }
            }
        }
        // A notification on the chain can refer to a command whose launch
        // response was only available off the chain. Stay within the chain
        // for notifications, since a rewind may cut before the command ends.
        for id in ids.iter().rev() {
            if let Some(finished) = reader.recorded_command_end(&entries[id].value)
                && let Some(item) = items.iter_mut().find(|item| item.id == finished.id)
            {
                *item = finished;
            }
        }
    }
    if let Some(inherited) = inherited {
        for item in &mut items[..inherited] {
            if reader.detached.remove(&item.id).is_some()
                || (super::is_command(item) && reader.open.remove(&item.id).is_some())
            {
                super::items::stop(item);
            }
        }
    }
    History {
        name: String::new(),
        items,
        // A chain that ran off the part of the file that was read has more.
        complete: rooted,
        reader: Box::new(reader),
    }
}

/// The most entries that are not messages a cut is walked back past: a
/// hook's summary, a turn's duration, files the agent attached.
const MAX_SKIPPED: usize = 64;

/// The message before `uuid` in its conversation, the user's or the
/// agent's: where a rewind of that message goes back to, and where a copy
/// that ends before it is cut. The agent cuts a session only at a message
/// (`--resume-session-at`), and between two messages it may record entries
/// that are not one, such as a Stop hook's summary. `Some(None)` when no
/// message comes before it, `None` when the session's file does not hold
/// it or what came before it.
pub(in crate::service::chat) fn message_before(
    configuration: &Path,
    session: &str,
    uuid: &str,
) -> Option<Option<String>> {
    let file = session_file(configuration, session).ok()??;
    let mut parent = recorded(&file, uuid)?.parent;
    for _ in 0..MAX_SKIPPED {
        let Some(id) = parent else {
            return Some(None);
        };
        let entry = recorded(&file, &id)?;
        if entry.message {
            return Some(Some(id));
        }
        parent = entry.parent;
    }
    None
}

/// What the session's file says of one entry of its conversation.
struct Recorded {
    parent: Option<String>,
    /// It is a message, the user's or the agent's.
    message: bool,
}

/// The entry `uuid` as the session's file last records it, `None` when it
/// does not. A message taken mid-turn is recorded under an id of the
/// record's own, and is found by the one it was sent with: see
/// [`taken_mid_turn`].
fn recorded(file: &Path, uuid: &str) -> Option<Recorded> {
    let file = std::fs::File::open(file).ok()?;
    let mut found = None;
    for line in std::io::BufReader::new(file).split(b'\n') {
        let line = line.ok()?;
        // Most lines are not it, and a line can be megabytes of tool output.
        if !line
            .windows(uuid.len())
            .any(|window| window == uuid.as_bytes())
        {
            continue;
        }
        let Ok(value) = serde_json::from_slice::<Value>(&line) else {
            continue;
        };
        let named =
            string(&value, "uuid") == uuid || string(&value["attachment"], "source_uuid") == uuid;
        if named && value["isSidechain"].as_bool() != Some(true) {
            // The last record of it is the one that counts.
            found = Some(Recorded {
                parent: value["parentUuid"].as_str().map(str::to_owned),
                message: matches!(string(&value, "type"), "user" | "assistant"),
            });
        }
    }
    found
}
