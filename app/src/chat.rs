//! What the agents say and do, as one group conversation. Their words come from
//! the session files `h1.chat.json` names; what you write is typed into the
//! chosen agents' terminals. Session files are shown as they are written: the
//! daemon's masking does not apply to them.

use crate::{HOVER, LINE, MUTED, SIDE, SURFACE, TEXT, View, button, dot, paint_terminal, x_y};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, FontWeight, canvas, div, point, prelude::*, px, rgb,
    size,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

/// Only the end of a session file is read.
const TAIL: u64 = 384 * 1024;
/// Entries kept of one member, and shown at once.
const KEEP: usize = 150;

#[derive(Clone)]
pub struct Entry {
    pub who: String,
    /// Seconds since 1970.
    pub at: i64,
    pub text: String,
    /// A tool it ran, not words.
    pub tool: bool,
    /// Written to the agent, not by it.
    pub to_it: bool,
}

/// One member's newest session file, as last read: length, modified, entries.
type Cached = HashMap<(String, PathBuf), (u64, SystemTime, Arc<Vec<Entry>>)>;

#[derive(Clone, Default)]
pub struct Chat {
    pub entries: Arc<Vec<Entry>>,
    files: Cached,
}

/// `2026-12-23T10:40:39.614Z` as seconds since 1970.
fn seconds(stamp: &str) -> Option<i64> {
    let n = |from: usize, to: usize| stamp.get(from..to)?.parse::<i64>().ok();
    let (y, m, d) = (n(0, 4)?, n(5, 7)?, n(8, 10)?);
    let (h, min, s) = (n(11, 13)?, n(14, 16)?, n(17, 19)?);
    // Days from a calendar date, with the year starting in March.
    let y = if m <= 2 { y - 1 } else { y };
    let of_era = y.rem_euclid(400);
    let of_year = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let days =
        y.div_euclid(400) * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
    Some(days * 86_400 + h * 3600 + min * 60 + s)
}

fn short(text: &str, most: usize) -> String {
    let text = text.trim();
    match text.char_indices().nth(most) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// The entries in the lines of a pi or Claude Code session.
fn parse(who: &str, lines: &str) -> Vec<Entry> {
    let mut out = Vec::new();
    for line in lines.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let role = v["message"]["role"].as_str().unwrap_or_default();
        if role != "assistant" && role != "user" {
            continue;
        }
        let Some(at) = v["timestamp"].as_str().and_then(seconds) else {
            continue;
        };
        let mut put = |text: String, tool: bool| {
            if !text.is_empty() {
                out.push(Entry {
                    who: who.to_owned(),
                    at,
                    text,
                    tool,
                    to_it: role == "user",
                });
            }
        };
        match &v["message"]["content"] {
            Value::String(text) => put(short(text, 900), false),
            Value::Array(blocks) => {
                for b in blocks {
                    match b["type"].as_str() {
                        Some("text") => {
                            put(short(b["text"].as_str().unwrap_or_default(), 900), false)
                        }
                        Some("toolCall" | "tool_use") => {
                            let given = if b["arguments"].is_object() {
                                &b["arguments"]
                            } else {
                                &b["input"]
                            };
                            let what = ["command", "path", "file_path", "pattern"]
                                .iter()
                                .find_map(|k| given[*k].as_str())
                                .unwrap_or_default();
                            let what = what.lines().next().unwrap_or_default();
                            let name = b["name"].as_str().unwrap_or("tool");
                            put(short(&format!("{name}  {what}"), 140), true);
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    out.drain(..out.len().saturating_sub(KEEP));
    out
}

fn newest(dir: &Path) -> Option<(PathBuf, u64, SystemTime)> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, e.path(), m.len()))
        })
        .max_by_key(|f| f.0)
        .map(|f| (f.1, f.2, f.0))
}

fn tail(path: &Path, len: u64) -> Option<String> {
    let mut file = std::fs::File::open(path).ok()?;
    file.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut bytes = Vec::new();
    file.take(TAIL).read_to_end(&mut bytes).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    // The first line of a cut file is only half there.
    let from = if len > TAIL { text.find('\n')? + 1 } else { 0 };
    Some(text[from..].to_owned())
}

impl Chat {
    /// Read what changed since the last time.
    pub fn read(&mut self, scope: &Path) {
        let listed: Value = std::fs::read(scope.join("h1.chat.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let mut files = HashMap::new();
        let mut changed = false;
        for member in listed["members"].as_array().into_iter().flatten() {
            let (Some(name), Some(dir)) = (member["name"].as_str(), member["sessions"].as_str())
            else {
                continue;
            };
            let Some((path, len, stamp)) = newest(Path::new(dir)) else {
                continue;
            };
            let key = (name.to_owned(), path);
            let entries = match self.files.get(&key) {
                Some((old_len, old_stamp, entries)) if *old_len == len && *old_stamp == stamp => {
                    entries.clone()
                }
                _ => {
                    changed = true;
                    Arc::new(parse(name, &tail(&key.1, len).unwrap_or_default()))
                }
            };
            files.insert(key, (len, stamp, entries));
        }
        if changed
            || files.keys().collect::<HashSet<_>>() != self.files.keys().collect::<HashSet<_>>()
        {
            let mut all: Vec<Entry> = files
                .values()
                .flat_map(|(_, _, e)| e.iter().cloned())
                .collect();
            all.sort_by(|a, b| (a.at, &a.who).cmp(&(b.at, &b.who)));
            self.entries = Arc::new(all);
        }
        self.files = files;
    }
}

fn ago(at: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    match (now - at).max(0) {
        s @ 0..60 => format!("{s}s ago"),
        s @ 60..3600 => format!("{}m ago", s / 60),
        s @ 3600..86400 => format!("{}h ago", s / 3600),
        s => format!("{}d ago", s / 86400),
    }
}

/// Who a message goes to: the chosen members, or the one named with `@`.
pub fn addressed(draft: &str, chosen: &[String], known: &[String]) -> (Vec<String>, String) {
    if let Some((name, text)) = draft.strip_prefix('@').and_then(|d| d.split_once(' '))
        && known.iter().any(|k| k == name)
    {
        return (vec![name.to_owned()], text.to_owned());
    }
    (chosen.to_vec(), draft.to_owned())
}

impl View {
    /// Show only one member, add or drop one, or go back to everyone.
    pub(crate) fn choose(&mut self, name: Option<String>, add: bool) {
        match name {
            None => self.members.clear(),
            Some(name) if add => match self.members.iter().position(|m| *m == name) {
                Some(i) => {
                    self.members.remove(i);
                }
                None => self.members.push(name),
            },
            Some(name) if self.members == [name.clone()] => self.members.clear(),
            Some(name) => self.members = vec![name],
        }
        self.terminal = false;
        self.talk.scroll_to_bottom();
    }

    fn chips(&self, cx: &mut Context<Self>) -> AnyElement {
        let everyone = button("all", "Everyone", self.members.is_empty())
            .border_1()
            .border_color(rgb(LINE))
            .on_click(cx.listener(|v, _, _, cx| {
                v.choose(None, false);
                cx.notify();
            }));
        let each = self.state.panes.iter().map(|p| {
            let name = p.name.clone();
            div()
                .id(("member", p.id as usize))
                .px_2()
                .py_1()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .border_1()
                .border_color(rgb(LINE))
                .cursor_pointer()
                .when(self.members.contains(&p.name), |d| d.bg(rgb(HOVER)))
                .hover(|s| s.bg(rgb(HOVER)))
                .child(dot(p.status().1))
                .child(p.name.clone())
                .on_click(cx.listener(move |v, e: &ClickEvent, _, cx| {
                    let add = e.modifiers().control || e.modifiers().platform;
                    v.choose(Some(name.clone()), add);
                    cx.notify();
                }))
        });
        div()
            .p_2()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_1()
            .border_b_1()
            .border_color(rgb(LINE))
            .child(everyone)
            .children(each)
            .child(
                div()
                    .px_2()
                    .text_size(px(11.0))
                    .text_color(rgb(MUTED))
                    .child("ctrl+click picks several"),
            )
            .into_any_element()
    }

    /// The conversation: one block for each run of entries by the same member.
    fn talk(&self) -> AnyElement {
        let mine = |e: &&Entry| self.members.is_empty() || self.members.contains(&e.who);
        let mut shown: Vec<&Entry> = self.state.chat.entries.iter().filter(mine).collect();
        shown.drain(..shown.len().saturating_sub(KEEP));
        let blocks = shown
            .chunk_by(|a, b| a.who == b.who && a.to_it == b.to_it)
            .map(|run| {
                let first = run[0];
                let pane = self.state.panes.iter().find(|p| p.name == first.who);
                let head = div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(dot(pane.map_or(MUTED, |p| p.status().1)))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(if first.to_it {
                                format!("to {}", first.who)
                            } else {
                                first.who.clone()
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(MUTED))
                            .child(ago(run[run.len() - 1].at)),
                    );
                let body = run.iter().map(|e| {
                    if e.tool {
                        div()
                            .truncate()
                            .font_family(crate::MONO)
                            .text_size(px(11.0))
                            .text_color(rgb(MUTED))
                            .child(e.text.clone())
                    } else {
                        div().pt_1().child(e.text.clone())
                    }
                });
                div()
                    .flex_none()
                    .w_full()
                    .max_w(px(860.0))
                    .p_3()
                    .rounded_xl()
                    .when(first.to_it, |d| d.bg(rgb(SURFACE)))
                    .child(head)
                    .children(body)
            });
        div()
            .id("talk")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.talk)
            .p_3()
            .flex()
            .flex_col()
            .items_center()
            .gap_2()
            .children(blocks)
            .into_any_element()
    }

    /// One member's terminal, as large as the space allows.
    fn screen(&self, name: &str) -> AnyElement {
        let (font_size, cell) = (self.font_size, self.cell);
        let shown = self
            .state
            .panes
            .iter()
            .find(|p| p.name == name)
            .map(|p| (p.clone(), self.shown(p), self.box_size(p)));
        canvas(
            |_, _, _| {},
            move |b, _, window, cx| {
                let Some((pane, shown, (bw, bh))) = &shown else {
                    return;
                };
                let (x, y) = x_y(b.origin);
                let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
                let z = ((w - 48.0) / bw).min((h - 24.0) / bh).clamp(0.1, 1.5);
                let place = Bounds::new(
                    point(px(x + (w - bw * z) / 2.0), px(y + h - bh * z - 8.0)),
                    size(px(bw * z), px(bh * z)),
                );
                paint_terminal(window, cx, place, z, pane, *shown, false, font_size, cell);
            },
        )
        .size_full()
        .into_any_element()
    }

    /// The one chat box, under both the canvas and the conversation.
    /// Clicking an agent picks who it writes to; `@name` overrides that.
    pub(crate) fn composer(&self) -> AnyElement {
        let empty = self.draft.is_empty();
        let hint = match self.members.as_slice() {
            [] => "Write @name and a message, or click an agent to write to it".to_owned(),
            chosen => format!("Message {}", chosen.join(", ")),
        };
        div()
            .p_3()
            .flex()
            .justify_center()
            .bg(rgb(SIDE))
            .border_t_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .w_full()
                    .max_w(px(860.0))
                    .p_3()
                    .rounded_xl()
                    .bg(rgb(SURFACE))
                    .border_1()
                    .border_color(rgb(LINE))
                    .child(
                        div()
                            .min_h(px(22.0))
                            .text_color(rgb(if empty { MUTED } else { TEXT }))
                            .child(if empty {
                                hint
                            } else {
                                format!("{}▏", self.draft)
                            }),
                    ),
            )
            .into_any_element()
    }

    pub(crate) fn chat(&self, cx: &mut Context<Self>) -> AnyElement {
        let solo = match self.members.as_slice() {
            [one] => Some(one.clone()),
            _ => None,
        };
        // Some terminals keep no session to read: show the terminal itself.
        let silent = solo
            .as_ref()
            .is_some_and(|n| !self.state.chat.entries.iter().any(|e| &e.who == n));
        let main = match &solo {
            Some(name) if self.terminal || silent => self.screen(name),
            _ => self.talk(),
        };
        let switch = solo.as_ref().filter(|_| !silent).map(|_| {
            let label = if self.terminal {
                "Show conversation"
            } else {
                "Show terminal"
            };
            button("switch", label, false).on_click(cx.listener(|v, _, _, cx| {
                v.terminal = !v.terminal;
                cx.notify();
            }))
        });
        let has_switch = switch.is_some();
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .child(self.chips(cx))
            .child(div().flex_1().min_h_0().child(main))
            .when(has_switch, |d| {
                d.child(
                    div()
                        .px_3()
                        .pt_2()
                        .flex()
                        .justify_center()
                        .bg(rgb(SIDE))
                        .children(switch),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_becomes_words_and_tools() {
        let lines = concat!(
            r#"{"type":"message","timestamp":"1970-01-02T00:00:01.000Z","message":{"role":"assistant","content":[{"type":"thinking"},{"type":"text","text":"Reading."},{"type":"toolCall","name":"read","arguments":{"path":"a.rs"}}]}}"#,
            "\n",
            r#"{"type":"message","timestamp":"1970-01-02T00:00:02.000Z","message":{"role":"toolResult","content":[{"type":"text","text":"x"}]}}"#,
        );
        let got = parse("a", lines);
        let got: Vec<_> = got
            .iter()
            .map(|e| (e.at, e.tool, e.text.as_str()))
            .collect();
        assert_eq!(
            got,
            [(86_401, false, "Reading."), (86_401, true, "read  a.rs")]
        );
        assert_eq!(seconds("2026-12-23T00:00:00Z"), Some(1_797_984_000));
    }

    #[test]
    fn a_name_in_front_picks_who_is_written_to() {
        let known = ["a".to_owned(), "b".to_owned()];
        assert_eq!(
            addressed("@b go on", &[], &known),
            (vec!["b".into()], "go on".into())
        );
        assert_eq!(
            addressed("@x go", &["a".into()], &known),
            (vec!["a".into()], "@x go".into())
        );
    }

    fn fixture(tag: &str) -> PathBuf {
        let scope = std::env::temp_dir().join(format!("h1-chat-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&scope);
        std::fs::create_dir_all(&scope).unwrap();
        scope
    }

    fn listing(scope: &Path, members: &[(&str, &Path)]) {
        let members: Vec<_> = members
            .iter()
            .map(|(name, dir)| serde_json::json!({"name": name, "sessions": dir.to_str().unwrap()}))
            .collect();
        let listed = serde_json::json!({"members": members}).to_string();
        std::fs::write(scope.join("h1.chat.json"), listed).unwrap();
    }

    fn session(dir: &Path, text: &str) -> PathBuf {
        std::fs::create_dir_all(dir).unwrap();
        let path = dir.join("s.jsonl");
        let line = serde_json::json!({
            "timestamp": "1970-01-02T00:00:01.000Z",
            "message": {"role": "assistant", "content": text},
        });
        std::fs::write(&path, line.to_string()).unwrap();
        path
    }

    fn texts(chat: &Chat) -> Vec<&str> {
        chat.entries.iter().map(|e| e.text.as_str()).collect()
    }

    #[test]
    fn a_same_length_rewrite_is_reread() {
        let scope = fixture("same-length");
        let dir = scope.join("a");
        let file = session(&dir, "one");
        listing(&scope, &[("a", &dir)]);
        let mut chat = Chat::default();
        chat.read(&scope);
        assert_eq!(texts(&chat), ["one"]);
        session(&dir, "two");
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(SystemTime::now() + std::time::Duration::from_secs(5))
            .unwrap();
        chat.read(&scope);
        assert_eq!(texts(&chat), ["two"]);
        let _ = std::fs::remove_dir_all(&scope);
    }

    #[test]
    fn a_swapped_member_is_not_missed() {
        let scope = fixture("swapped-member");
        let (one, two) = (scope.join("one"), scope.join("two"));
        session(&one, "first");
        session(&two, "second");
        listing(&scope, &[("a", &one), ("c", &two)]);
        let mut chat = Chat::default();
        chat.read(&scope);
        let who: Vec<_> = chat.entries.iter().map(|e| e.who.as_str()).collect();
        assert_eq!(who, ["a", "c"]);
        listing(&scope, &[("b", &one), ("c", &two)]);
        chat.read(&scope);
        let who: Vec<_> = chat.entries.iter().map(|e| e.who.as_str()).collect();
        assert_eq!(who, ["b", "c"]);
        let _ = std::fs::remove_dir_all(&scope);
    }

    #[test]
    fn days_are_not_hours() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert_eq!(ago(now - 23 * 3600), "23h ago");
        assert_eq!(ago(now - 86400), "1d ago");
        assert_eq!(ago(now - 2 * 86400 - 3600), "2d ago");
    }
}
