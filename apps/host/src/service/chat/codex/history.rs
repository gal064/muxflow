//! Read the two backwards streams from the same resume point. Turns alone
//! can be much larger than the socket limit, especially with generated images.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{Asked, Codex, Output, string};

#[derive(Clone, Copy)]
pub(super) enum Page {
    Turns,
    Items,
}

pub(super) struct Turn {
    pub(super) id: String,
    pub(super) root: String,
    pub(super) status: String,
    pub(super) items: Vec<Value>,
}

#[derive(Default)]
pub(super) struct History {
    turns: Vec<Turn>,
    by_id: BTreeMap<String, usize>,
    items_cursor: Option<String>,
    /// Events after the snapshot belong on top of it, in wire order.
    pub(super) events: Vec<Value>,
}

impl Codex {
    pub(super) fn read_history(&mut self, result: &Value, out: &mut Output) {
        self.history = Some(History {
            items_cursor: result["itemsBackwardsCursor"].as_str().map(str::to_owned),
            ..History::default()
        });
        self.request_page(Page::Turns, result["turnsBackwardsCursor"].as_str(), out);
    }

    fn request_page(&mut self, page: Page, cursor: Option<&str>, out: &mut Output) {
        let mut params = json!({"threadId": self.thread, "sortDirection": "desc"});
        if let Some(cursor) = cursor {
            params["cursor"] = json!(cursor);
        }
        let method = match page {
            Page::Turns => {
                params["itemsView"] = json!("notLoaded");
                params["limit"] = json!(100);
                "thread/turns/list"
            }
            Page::Items => {
                // History only needs image metadata. One generated image
                // can otherwise add several MiB to the socket message.
                params["deferImages"] = json!(true);
                params["limit"] = json!(24);
                "thread/items/list"
            }
        };
        self.request(method, params, Asked::History(page), out);
    }

    pub(super) fn history_page(&mut self, page: Page, result: &mut Value, out: &mut Output) {
        let Some(history) = self.history.as_mut() else {
            return;
        };
        let Some(rows) = result.get_mut("data").and_then(Value::as_array_mut) else {
            return self.failed("The agent could not load the conversation history.", out);
        };
        for mut row in rows.drain(..) {
            match page {
                Page::Turns => {
                    let id = string(&row, "id");
                    if id.is_empty()
                        || history
                            .by_id
                            .insert(id.to_owned(), history.turns.len())
                            .is_some()
                    {
                        return self.failed("The agent returned an invalid turn.", out);
                    }
                    history.turns.push(Turn {
                        id: id.to_owned(),
                        root: string(&row, "rootTurnId").to_owned(),
                        status: string(&row, "status").to_owned(),
                        items: Vec::new(),
                    });
                }
                Page::Items => {
                    let Some(&index) = history.by_id.get(string(&row, "turnId")) else {
                        return self.failed("The agent returned an item without its turn.", out);
                    };
                    let mut item = row["item"].take();
                    let Some(fields) = item.as_object_mut() else {
                        return self.failed("The agent returned an invalid history item.", out);
                    };
                    // Drop tool results that the timeline never displays.
                    fields.remove("result");
                    fields.remove("inputImages");
                    // Keep one extra character so the timeline still marks
                    // a command preview as truncated.
                    if let Some(Value::String(output)) = fields.get_mut("aggregatedOutput") {
                        let keep =
                            output.ceil_char_boundary(super::super::MAX_OUTPUT_PREVIEW_BYTES + 1);
                        super::super::cut(output, keep);
                    }
                    history.turns[index].items.push(item);
                }
            }
        }
        if let Some(cursor) = result["nextCursor"].as_str() {
            return self.request_page(page, Some(cursor), out);
        }
        if matches!(page, Page::Turns) && !history.turns.is_empty() {
            let cursor = history.items_cursor.take();
            return self.request_page(Page::Items, cursor.as_deref(), out);
        }
        let mut history = self.history.take().unwrap();
        history.turns.reverse();
        for turn in &mut history.turns {
            turn.items.reverse();
        }
        self.show_history(&history.turns, history.events, out);
    }
}
