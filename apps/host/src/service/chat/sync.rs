//! The pane retains one authoritative timeline. A reconnect needs only the
//! last write to each item, never the intervening streaming events.
use super::*;

pub(super) struct SyncState {
    generation: String,
    changed: BTreeMap<String, u64>,
    catalog: u64,
    // A client that missed a rewind must replace its suffix.
    rewind: u64,
}

impl SyncState {
    pub(super) fn new() -> Self {
        Self {
            generation: uuid::Uuid::new_v4().to_string(),
            changed: BTreeMap::new(),
            catalog: 0,
            rewind: 0,
        }
    }

    pub(super) fn record(&mut self, change: &mut Change, revision: u64) {
        match change {
            Change::Item(item) | Change::Updated(item) => {
                self.changed.insert(item.id.clone(), revision);
                compact(item);
            }
            Change::Delta(delta) => {
                self.changed.insert(delta.item_id.clone(), revision);
            }
            Change::Catalog(_) => self.catalog = revision,
            Change::Truncate(_) => {
                self.rewind = revision;
                self.changed.clear();
            }
            Change::State(_) | Change::Snapshot(_) => {}
        }
    }

    pub(super) fn forget(&mut self, item: &v1::ChatItem) {
        self.changed.remove(&item.id);
    }
}

// Hash the bounded, unabridged tool. A response stays useful across a
// reconnect only while the row still names exactly the same content.
fn details_key(tool: &v1::ChatTool) -> String {
    blake3::hash(&tool.encode_to_vec()).to_hex().to_string()
}

const SUBJECT_BYTES: usize = 256;

fn compact(item: &mut v1::ChatItem) {
    if let Some(tool) = &mut item.tool
        && (!tool.output_preview.is_empty() || tool.detail.len() > SUBJECT_BYTES)
    {
        tool.details_key = details_key(tool);
        tool.has_output = !tool.output_preview.is_empty();
        tool.output_preview = String::new();
        tool.detail_truncated = cut(&mut tool.detail, SUBJECT_BYTES);
    }
}

impl ChatRuntime {
    pub(crate) fn tool_details(
        &self,
        key: &PaneKey,
        adapter: &str,
        id: &str,
        expected: &str,
    ) -> Result<v1::ChatResponse, ChatError> {
        self.with_pane(key, adapter, |pane| {
            let tool = pane
                .items
                .iter()
                .find(|item| item.id == id)
                .and_then(|item| item.tool.as_ref())
                .filter(|tool| details_key(tool) == expected)
                .ok_or_else(|| {
                    ChatError::new(
                        "chat_tool_changed",
                        "This tool result changed or is no longer available.",
                    )
                })?;
            Ok(v1::ChatResponse {
                tool: Some(tool.clone()),
                ..Default::default()
            })
        })
    }
}

impl Pane {
    // OPEN and subscription happen under the same lock. The next event
    // follows the snapshot's revision even when no items crossed the wire.
    pub(super) fn snapshot(&self, resume: Option<&v1::ChatResume>) -> v1::ChatSnapshot {
        let patch = resume.and_then(|base| self.patch(base));
        let (items, older_cursor, base_revision) = match patch {
            Some((items, cursor)) => (items, cursor, resume.map(|r| r.revision)),
            None => {
                let (items, cursor) = self.page(self.items.len(), true);
                (items, cursor, None)
            }
        };
        v1::ChatSnapshot {
            revision: self.revision,
            state: Some(self.state.clone()),
            catalog: base_revision
                .is_none_or(|r| r < self.sync.catalog)
                .then(|| self.catalog.clone()),
            items,
            older_cursor,
            generation: self.sync.generation.clone(),
            base_revision,
        }
    }

    fn patch(&self, base: &v1::ChatResume) -> Option<(Vec<v1::ChatItem>, String)> {
        if base.generation != self.sync.generation
            || !(self.sync.rewind..=self.revision).contains(&base.revision)
        {
            return None;
        }
        let start = if base.first_item_id.is_empty() {
            // The first turn may have arrived since an empty snapshot.
            if self.items.iter().any(|i| {
                self.sync
                    .changed
                    .get(&i.id)
                    .is_none_or(|&r| r <= base.revision)
            }) {
                return None;
            }
            0
        } else {
            self.items.iter().position(|i| i.id == base.first_item_id)?
        };
        let mut items = Vec::new();
        let mut bytes = 0;
        for item in &self.items[start..] {
            if self
                .sync
                .changed
                .get(&item.id)
                .is_some_and(|&r| r > base.revision)
            {
                let mut row = item.clone();
                compact(&mut row);
                bytes += row.encoded_len();
                if bytes > MAX_SNAPSHOT_BYTES || items.len() >= MAX_PAGE_ITEMS {
                    return None;
                }
                items.push(row);
            }
        }
        let cursor = if start > 0 {
            base.first_item_id.clone()
        } else {
            String::new()
        };
        Some((items, cursor))
    }

    // Size pages after omitting details. Start at the latest reply and
    // extend the initial window only for live context within the byte cap.
    pub(super) fn page(&self, end: usize, opening: bool) -> (Vec<v1::ChatItem>, String) {
        let max_bytes = if opening {
            MAX_SNAPSHOT_BYTES
        } else {
            MAX_PAGE_BYTES
        };
        let mut limit = MAX_PAGE_ITEMS;
        let mut required = 0;
        let mut hard_limit = MAX_PAGE_BYTES;
        if opening {
            let tail = &self.items[end.saturating_sub(MAX_PAGE_ITEMS)..end];
            let user = |item: &v1::ChatItem| item.kind == i32::from(v1::ChatItemKind::User);
            let turn = self
                .items
                .iter()
                .rposition(|i| user(i) && !i.queued)
                .or_else(|| self.items.iter().rposition(user))
                .map(|at| at.saturating_sub(end.saturating_sub(MAX_PAGE_ITEMS)));
            let reply = tail
                .iter()
                .rposition(|item| item.kind == i32::from(v1::ChatItemKind::Assistant));
            let agent = tail.iter().position(|item| {
                item.tool.as_ref().is_some_and(|tool| {
                    tool.kind == i32::from(v1::ChatToolKind::Subagent)
                        && tool.status == i32::from(v1::ChatToolStatus::Running)
                })
            });
            // SEND_NOW, turn timing and running subagents are derived from
            // these rows. Keep that context even across a long streaming row.
            let queued = tail.iter().any(|i| i.queued);
            if queued {
                // Preserve the old safety limit for SEND_NOW. Losing a
                // queued row changes the stop button into an interrupt.
                hard_limit = 1024 * 1024;
            }
            let active = matches!(
                self.state.turn(),
                v1::ChatTurnState::Working | v1::ChatTurnState::Waiting
            ) || queued;
            if let Some(at) = turn
                .filter(|_| active)
                .into_iter()
                .chain(agent)
                .chain(reply)
                .min()
            {
                required = tail.len() - at;
            }
            limit = MAX_SNAPSHOT_ITEMS
                .max(required)
                .max(turn.map_or(0, |at| tail.len() - at));
        }
        let mut items = Vec::new();
        let mut bytes = 0;
        for item in self.items[..end].iter().rev().take(limit) {
            let mut row = item.clone();
            compact(&mut row);
            bytes += row.encoded_len();
            if !items.is_empty()
                && (bytes > hard_limit || (bytes > max_bytes && items.len() >= required))
            {
                break;
            }
            items.push(row);
        }
        items.reverse();
        let cursor = if items.len() < end {
            items[0].id.clone()
        } else {
            String::new()
        };
        (items, cursor)
    }
}
