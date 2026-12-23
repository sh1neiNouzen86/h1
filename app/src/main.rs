//! The H1 desktop app: the canvas and a chat-like view of the agents, with
//! docked and floating panels. Native (GPUI); a client of the daemon.

mod chat;
mod daemon;
mod modules;
mod plan_graph;
mod plan_view;

use daemon::{Daemon, Pane, Plan, State};
use gpui::{
    AnyElement, App, BorderStyle, Bounds, ContentMask, Context, Div, ElementId, FocusHandle, Font,
    FontWeight, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PinchEvent, Pixels, Point, ScrollEvent, ScrollHandle, SharedString, Stateful, TextAlign,
    TextRun, TitlebarOptions, Window, WindowBounds, WindowDecorations, WindowOptions, canvas, div,
    fill, font, point, prelude::*, px, quad, rgb, size,
};
use gpui_platform::application;
use plan_view::{PlanFile, Style};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

// Neutral greys; the only colour on screen is what a status or a terminal says.
const BG: u32 = 0x212121;
const SIDE: u32 = 0x171717;
const SURFACE: u32 = 0x2a2a2a;
const TERM: u32 = 0x181818;
const LINE: u32 = 0x343434;
const HOVER: u32 = 0x303030;
const TEXT: u32 = 0xececec;
const MUTED: u32 = 0x9b9b9b;
const INK: u32 = 0xcfcfcf;

const MONO: &str = "JetBrainsMono Nerd Font";
const PAD: f32 = 10.0;
const HEAD: f32 = 30.0;
const GAP: f32 = 28.0;
/// The plan card: one column a section.
const COLUMN: f32 = 248.0;
const PLAN: &str = "\0plan";
const GRAPH: &str = "\0graph";

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    Canvas,
    Focus,
    Modules,
}

#[derive(Clone, PartialEq)]
enum Selected {
    Nothing,
    Agent(String),
    Section(usize),
}

struct Drag {
    /// The box being moved; none means the canvas itself.
    key: Option<String>,
    from: (f32, f32),
    start: (f32, f32),
}

struct View {
    focus: FocusHandle,
    daemon: Daemon,
    state: State,
    error: Option<String>,
    tab: Tab,
    zoom: f32,
    offset: (f32, f32),
    touched: bool,
    places: HashMap<String, (f32, f32)>,
    moved: HashSet<String>,
    selected: Selected,
    /// The agent that keys typed on the canvas go to.
    typing: Option<String>,
    sidebar: bool,
    details: bool,
    settings: bool,
    dots: bool,
    font_size: f32,
    /// Width of one cell per point of font size.
    cell: f32,
    draft: String,
    /// Whose part of the conversation shows; empty is everyone's.
    members: Vec<String>,
    /// One member's terminal instead of the words.
    terminal: bool,
    talk: ScrollHandle,
    drag: Option<Drag>,
    canvas_at: Rc<Cell<Bounds<Pixels>>>,
    plan_size: Rc<Cell<(f32, f32)>>,
    /// The newest `.bp` file in the scope, shown instead of the plan card.
    plan_file: Option<PlanFile>,
    /// The battle plan graph drawn from the plan file, left of its text.
    graph: Option<plan_graph::Graph>,
    /// Keys leave in order, on their own thread.
    keys: mpsc::Sender<(String, String, bool)>,
}

fn x_y(p: Point<Pixels>) -> (f32, f32) {
    (f32::from(p.x), f32::from(p.y))
}

fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_2()
        .py_1()
        .rounded_md()
        .cursor_pointer()
        .when(on, |d| d.bg(rgb(HOVER)))
        .hover(|s| s.bg(rgb(HOVER)))
        .child(label.into())
}

fn heading(text: &'static str) -> Div {
    div()
        .px_3()
        .pt_4()
        .pb_1()
        .text_size(px(11.0))
        .text_color(rgb(MUTED))
        .child(text)
}

fn dot(colour: u32) -> Div {
    div()
        .flex_none()
        .w(px(7.0))
        .h(px(7.0))
        .rounded_full()
        .bg(rgb(colour))
}

fn line(
    window: &mut Window,
    cx: &mut App,
    at: Point<Pixels>,
    text: String,
    size_px: f32,
    runs: Vec<TextRun>,
    cell: Option<f32>,
) {
    if text.is_empty() {
        return;
    }
    let shaped = window
        .text_system()
        .shape_line(text.into(), px(size_px), &runs, cell.map(px));
    let height = px(size_px * 1.35);
    let _ = shaped.paint_background(at, height, TextAlign::Left, None, window, cx);
    let _ = shaped.paint(at, height, TextAlign::Left, None, window, cx);
}

fn plain(text: &str, face: Font, colour: u32) -> Vec<TextRun> {
    vec![TextRun {
        len: text.len(),
        font: face,
        color: rgb(colour).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }]
}

/// One terminal in its box, `z` times its size on the canvas.
#[allow(clippy::too_many_arguments)]
fn paint_terminal(
    window: &mut Window,
    cx: &mut App,
    b: Bounds<Pixels>,
    z: f32,
    pane: &Pane,
    shown: (usize, usize),
    chosen: bool,
    font_size: f32,
    cell: f32,
) {
    let edge = if chosen { 0x8a8a8a } else { LINE };
    window.paint_quad(quad(
        b,
        px(12.0 * z),
        rgb(TERM),
        px(1.0),
        rgb(edge),
        BorderStyle::Solid,
    ));
    window.with_content_mask(Some(ContentMask { bounds: b }), |window| {
        let ui = font(".SystemUIFont");
        let (x, y) = x_y(b.origin);
        let width = f32::from(b.size.width);
        let head = 13.0 * z;
        if head >= 5.0 {
            let (word, colour) = pane.status();
            window.paint_quad(quad(
                Bounds::new(
                    point(px(x + 12.0 * z), px(y + 11.5 * z)),
                    size(px(7.0 * z), px(7.0 * z)),
                ),
                px(3.5 * z),
                rgb(colour),
                px(0.0),
                rgb(colour),
                BorderStyle::Solid,
            ));
            let mut bold = ui.clone();
            bold.weight = FontWeight::MEDIUM;
            line(
                window,
                cx,
                point(px(x + 26.0 * z), px(y + 6.0 * z)),
                pane.name.clone(),
                head,
                plain(&pane.name, bold, TEXT),
                None,
            );
            let note = format!("{word} · quiet {}s", pane.quiet);
            let at = x + width - (note.chars().count() as f32 * head * 0.52 + 12.0 * z);
            line(
                window,
                cx,
                point(px(at), px(y + 6.0 * z)),
                note.clone(),
                head * 0.92,
                plain(&note, ui.clone(), MUTED),
                None,
            );
        }
        let size_px = font_size * z;
        let row_high = (font_size * 1.35) * z;
        let top = y + HEAD * z;
        let left = x + PAD * z;
        let mono = font(MONO);
        let mut heavy = mono.clone();
        heavy.weight = FontWeight::BOLD;
        for (row, runs) in pane.screen.iter().take(shown.1).enumerate() {
            let at = top + row as f32 * row_high;
            if size_px < 4.0 {
                // Too small to read: a bar for each word.
                let mut col = 0;
                for run in runs {
                    let n = run.text.chars().count();
                    if !run.text.trim().is_empty() {
                        window.paint_quad(fill(
                            Bounds::new(
                                point(
                                    px(left + col as f32 * cell * size_px),
                                    px(at + row_high * 0.3),
                                ),
                                size(
                                    px(run.text.trim_end().chars().count() as f32 * cell * size_px),
                                    px(row_high * 0.4),
                                ),
                            ),
                            rgb(run.fg.unwrap_or(0x6f6f6f)),
                        ));
                    }
                    col += n;
                }
                continue;
            }
            let mut text = String::new();
            let mut styled = Vec::new();
            for run in runs {
                if run.text.is_empty() {
                    continue;
                }
                text.push_str(&run.text);
                styled.push(TextRun {
                    len: run.text.len(),
                    font: if run.bold {
                        heavy.clone()
                    } else {
                        mono.clone()
                    },
                    color: rgb(run.fg.unwrap_or(INK)).into(),
                    background_color: run.bg.map(|c| rgb(c).into()),
                    underline: None,
                    strikethrough: None,
                });
            }
            line(
                window,
                cx,
                point(px(left), px(at)),
                text,
                size_px,
                styled,
                Some(cell * size_px),
            );
        }
    });
}

impl View {
    fn new(daemon: Daemon, tab: Tab, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let sample = "MMMMMMMMMMMMMMMMMMMM";
        let measured = window.text_system().shape_line(
            sample.into(),
            px(20.0),
            &plain(sample, font(MONO), INK),
            None,
        );
        let cell = f32::from(measured.width()) / 400.0;
        let (keys, outbox) = mpsc::channel::<(String, String, bool)>();
        let mut sender = daemon.clone();
        std::thread::spawn(move || {
            for (name, text, enter) in outbox {
                let body = serde_json::json!({ "name": name, "text": text, "enter": enter });
                if let Err(e) = sender.call("send", &body) {
                    eprintln!("h1-app: could not type into {name}: {e}");
                }
            }
        });
        cx.spawn(async move |this, cx| {
            loop {
                let Ok((mut daemon, panes)) =
                    this.read_with(cx, |v, _| (v.daemon.clone(), v.state.panes.clone()))
                else {
                    break;
                };
                let (daemon, result) = cx
                    .background_executor()
                    .spawn(async move {
                        let result = daemon.state(&panes);
                        (daemon, result)
                    })
                    .await;
                let updated = this.update(cx, |v, cx| {
                    v.daemon = daemon;
                    v.apply(result);
                    cx.notify();
                });
                if updated.is_err() {
                    break;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(350))
                    .await;
            }
        })
        .detach();
        View {
            focus,
            daemon,
            state: State {
                scope: String::new(),
                panes: Vec::new(),
                plan: None,
                modules: None,
                chat: Default::default(),
            },
            error: None,
            tab,
            zoom: 1.0,
            offset: (24.0, 24.0),
            touched: false,
            places: HashMap::new(),
            moved: HashSet::new(),
            selected: Selected::Nothing,
            typing: None,
            // The diagram gets the whole window when it is opened on its own.
            sidebar: tab != Tab::Modules,
            details: false,
            settings: false,
            dots: true,
            font_size: 12.0,
            cell,
            draft: String::new(),
            members: Vec::new(),
            terminal: false,
            talk: ScrollHandle::new(),
            drag: None,
            canvas_at: Rc::default(),
            plan_size: Rc::default(),
            plan_file: None,
            graph: None,
            keys,
        }
    }

    fn apply(&mut self, result: Result<State, String>) {
        match result {
            Ok(state) => {
                let behind = self.talk.offset().y + self.talk.max_offset().y;
                let more = state.chat.entries.len() != self.state.chat.entries.len()
                    || state.chat.entries.last().map(|e| e.at)
                        != self.state.chat.entries.last().map(|e| e.at);
                if more && behind <= px(40.0) {
                    self.talk.scroll_to_bottom();
                }
                self.state = state;
                self.error = None;
            }
            Err(e) => self.error = Some(e),
        }
        self.plan_file = PlanFile::refresh(&self.daemon.scope, self.plan_file.take());
        self.graph = self.plan_file.as_ref().and_then(|f| {
            plan_graph::graph(
                &f.lines
                    .iter()
                    .map(|l| l.text())
                    .collect::<Vec<_>>()
                    .join("\n"),
            )
        });
        self.arrange();
        if !self.touched {
            self.fit();
        }
    }

    /// Columns and rows a terminal's box shows.
    fn shown(&self, p: &Pane) -> (usize, usize) {
        (p.used.0.max(40).min(p.cols), p.used.1.max(6).min(p.rows))
    }

    fn box_size(&self, p: &Pane) -> (f32, f32) {
        let (cols, rows) = self.shown(p);
        (
            cols as f32 * self.cell * self.font_size + 2.0 * PAD,
            HEAD + rows as f32 * self.font_size * 1.35 + PAD,
        )
    }

    fn plan_box(&self) -> (f32, f32) {
        if let Some(file) = &self.plan_file {
            return (
                file.display_cols() as f32 * self.cell * self.font_size + 2.0 * PAD,
                HEAD + file.lines.len().max(1) as f32 * self.font_size * 1.35 + PAD,
            );
        }
        let sections = self
            .state
            .plan
            .as_ref()
            .map_or(0, |p| p.sections.len())
            .max(1) as f32;
        let measured = self.plan_size.get().1 / self.zoom.max(0.05);
        (
            sections * COLUMN + (sections - 1.0) * 12.0 + 40.0,
            if measured > 1.0 { measured } else { 480.0 },
        )
    }

    /// Every box with its size, the plan first.
    fn items(&self) -> Vec<(String, (f32, f32))> {
        let plan = (self.plan_file.is_some() || self.state.plan.is_some())
            .then(|| (PLAN.to_owned(), self.plan_box()));
        let graph = self
            .graph
            .as_ref()
            .map(|g| (GRAPH.to_owned(), (g.width, g.height)));
        graph
            .into_iter()
            .chain(plan)
            .chain(
                self.state
                    .panes
                    .iter()
                    .map(|p| (p.name.clone(), self.box_size(p))),
            )
            .collect()
    }

    /// Shelves for what was not moved by hand, at the width that shows it largest.
    fn arrange(&mut self) {
        let free: Vec<_> = self
            .items()
            .into_iter()
            .filter(|(k, _)| !self.moved.contains(k))
            .collect();
        let view = self.canvas_at.get().size;
        let (vw, vh) = (
            f32::from(view.width).max(800.0),
            f32::from(view.height).max(600.0),
        );
        let shelve = |wide: f32| {
            let (mut x, mut y, mut high, mut width) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
            let mut put = Vec::new();
            for (key, (w, h)) in &free {
                if x > 0.0 && x + w > wide {
                    x = 0.0;
                    y += high + GAP;
                    high = 0.0;
                }
                put.push((key.clone(), (x, y)));
                x += w + GAP;
                width = width.max(x - GAP);
                high = high.max(*h);
            }
            (put, width, y + high)
        };
        let (mut best, mut score, mut sum) = (Vec::new(), 0.0, 0.0);
        for (_, (w, _)) in &free {
            sum += w + GAP;
            let (put, width, height) = shelve(sum);
            let z = (vw / width).min(vh / height);
            if z > score {
                (best, score) = (put, z);
            }
        }
        self.places.extend(best);
    }

    fn show_rect(&mut self, (x, y, w, h): (f32, f32, f32, f32), most: f32) {
        let view = self.canvas_at.get().size;
        let (vw, vh) = (f32::from(view.width), f32::from(view.height));
        if vw < 1.0 || w < 1.0 {
            return;
        }
        self.zoom = ((vw - 56.0) / w).min((vh - 100.0) / h).min(most).max(0.05);
        self.offset = (
            (vw - w * self.zoom) / 2.0 - x * self.zoom,
            (vh - 44.0 - h * self.zoom) / 2.0 - y * self.zoom,
        );
    }

    fn rect_of(&self, key: &str) -> Option<(f32, f32, f32, f32)> {
        let (_, (w, h)) = self.items().into_iter().find(|(k, _)| k == key)?;
        let (x, y) = *self.places.get(key)?;
        Some((x, y, w, h))
    }

    fn fit(&mut self) {
        if self.graph.is_some()
            && let Some(rect) = self.rect_of(GRAPH)
        {
            self.show_rect(rect, 1.0);
            return;
        }
        let mut all: Option<(f32, f32, f32, f32)> = None;
        for (key, _) in self.items() {
            if let Some((x, y, w, h)) = self.rect_of(&key) {
                let (a, b, c, d) = all.unwrap_or((x, y, x + w, y + h));
                all = Some((a.min(x), b.min(y), c.max(x + w), d.max(y + h)));
            }
        }
        if let Some((a, b, c, d)) = all {
            self.show_rect((a, b, c - a, d - b), 1.0);
        }
    }

    fn zoom_at(&mut self, at: (f32, f32), by: f32) {
        let z = (self.zoom * by).clamp(0.05, 3.0);
        self.offset = (
            at.0 - (at.0 - self.offset.0) * z / self.zoom,
            at.1 - (at.1 - self.offset.1) * z / self.zoom,
        );
        self.zoom = z;
        self.touched = true;
    }

    /// A window position as a point of the canvas element.
    fn local(&self, p: Point<Pixels>) -> (f32, f32) {
        let (x, y) = x_y(p);
        let (ox, oy) = x_y(self.canvas_at.get().origin);
        (x - ox, y - oy)
    }

    fn hit(&self, at: (f32, f32)) -> Option<String> {
        let world = (
            (at.0 - self.offset.0) / self.zoom,
            (at.1 - self.offset.1) / self.zoom,
        );
        // Terminals are drawn over one another in order, under the plan card.
        let mut keys: Vec<String> = self.items().into_iter().map(|(k, _)| k).collect();
        let cards = keys
            .iter()
            .take_while(|k| *k == GRAPH || *k == PLAN)
            .count();
        keys.rotate_left(cards);
        keys.into_iter().rev().find(|key| {
            self.rect_of(key).is_some_and(|(x, y, w, h)| {
                world.0 >= x && world.0 <= x + w && world.1 >= y && world.1 <= y + h
            })
        })
    }

    fn wheel(&mut self, e: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let delta = e.delta.pixel_delta(px(24.0));
        let (dx, dy) = x_y(delta);
        if e.modifiers.control || e.modifiers.platform {
            let at = self.local(e.position);
            self.zoom_at(at, (dy * 0.006).exp());
        } else {
            self.offset = (self.offset.0 + dx, self.offset.1 + dy);
            self.touched = true;
        }
        cx.notify();
    }

    /// Two fingers on the trackpad: zoom about the point between them.
    fn pinch(&mut self, e: &PinchEvent, _: &mut Window, cx: &mut Context<Self>) {
        let at = self.local(e.position);
        self.zoom_at(at, (1.0 + e.delta).max(0.5));
        cx.notify();
    }

    fn press(&mut self, e: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.settings = false;
        let at = self.local(e.position);
        let hit = self.hit(at);
        self.typing = hit.clone().filter(|k| k != PLAN && k != GRAPH);
        if let Some(name) = &self.typing {
            self.selected = Selected::Agent(name.clone());
        }
        if e.click_count == 2 {
            match hit.as_deref().and_then(|k| self.rect_of(k)) {
                Some(rect) => {
                    self.touched = true;
                    self.show_rect(rect, 1.6);
                }
                None => {
                    self.touched = false;
                    self.fit();
                }
            }
        } else {
            let start = hit.as_ref().and_then(|k| self.places.get(k)).copied();
            self.drag = Some(Drag {
                key: hit,
                from: at,
                start: start.unwrap_or(self.offset),
            });
        }
        cx.notify();
    }

    fn pull(&mut self, e: &MouseMoveEvent, _: &mut Window, cx: &mut Context<Self>) {
        let at = self.local(e.position);
        let Some(drag) = &self.drag else { return };
        if e.pressed_button != Some(MouseButton::Left) {
            self.drag = None;
            return;
        }
        let by = (at.0 - drag.from.0, at.1 - drag.from.1);
        if by.0.hypot(by.1) < 4.0 {
            return;
        }
        match &drag.key {
            Some(key) => {
                let to = (
                    drag.start.0 + by.0 / self.zoom,
                    drag.start.1 + by.1 / self.zoom,
                );
                self.places.insert(key.clone(), to);
                self.moved.insert(key.clone());
            }
            None => self.offset = (drag.start.0 + by.0, drag.start.1 + by.1),
        }
        self.touched = true;
        cx.notify();
    }

    fn release(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.drag = None;
    }

    /// The agent the chat-like view shows.
    fn current(&self) -> Option<&Pane> {
        let named = match &self.selected {
            Selected::Agent(name) => self.state.panes.iter().find(|p| &p.name == name),
            _ => None,
        };
        named.or_else(|| self.state.panes.first())
    }

    fn send(&self, name: &str, text: &str, enter: bool) {
        let _ = self.keys.send((name.to_owned(), text.to_owned(), enter));
    }

    fn key(&mut self, e: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = &e.keystroke;
        let command = k.modifiers.control || k.modifiers.platform;
        if command {
            match k.key.as_str() {
                "1" => self.tab = Tab::Canvas,
                "2" => self.tab = Tab::Focus,
                "b" => self.sidebar = !self.sidebar,
                "i" => self.details = !self.details,
                "," => self.settings = !self.settings,
                "v" if self.tab == Tab::Focus => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|c| c.text()) {
                        self.draft.push_str(&text.replace('\n', " "));
                    }
                }
                _ => {}
            }
            if matches!(k.key.as_str(), "1" | "2" | "b" | "i" | "," | "v") {
                cx.notify();
                return;
            }
        }
        if self.tab == Tab::Focus {
            match k.key.as_str() {
                "enter" => {
                    let known: Vec<String> =
                        self.state.panes.iter().map(|p| p.name.clone()).collect();
                    let (to, text) = chat::addressed(&self.draft, &self.members, &known);
                    if !to.is_empty() {
                        for name in to {
                            self.send(&name, &text, true);
                        }
                        self.draft.clear();
                        self.talk.scroll_to_bottom();
                    }
                }
                "backspace" => {
                    self.draft.pop();
                }
                "escape" => self.draft.clear(),
                _ => {
                    if let Some(text) = k.key_char.as_ref().filter(|_| !command) {
                        self.draft.push_str(text);
                    }
                }
            }
        } else if let Some(name) = self.typing.clone() {
            let text = match k.key.as_str() {
                "enter" => Some("\r".to_owned()),
                "tab" => Some("\t".to_owned()),
                "escape" => Some("\x1b".to_owned()),
                "backspace" => Some("\x7f".to_owned()),
                "up" => Some("\x1b[A".to_owned()),
                "down" => Some("\x1b[B".to_owned()),
                "right" => Some("\x1b[C".to_owned()),
                "left" => Some("\x1b[D".to_owned()),
                key if k.modifiers.control && key.len() == 1 => {
                    Some(((key.as_bytes()[0].to_ascii_uppercase() & 31) as char).to_string())
                }
                _ => k.key_char.clone(),
            };
            if let Some(text) = text {
                self.send(&name, &text, false);
            }
        } else if matches!(k.key.as_str(), "escape" | "f") {
            self.touched = false;
            self.fit();
        }
        cx.notify();
    }

    fn pick(&mut self, what: Selected, cx: &mut Context<Self>) {
        self.selected = what;
        let key = match &self.selected {
            Selected::Agent(name) => Some(name.clone()),
            Selected::Section(_) => Some(PLAN.to_owned()),
            Selected::Nothing => None,
        };
        self.typing = key.clone().filter(|k| k != PLAN && k != GRAPH);
        if let (Tab::Focus, Selected::Agent(name)) = (self.tab, &self.selected) {
            self.members = vec![name.clone()];
            self.terminal = false;
            self.talk.scroll_to_bottom();
        }
        if let (Tab::Canvas, Some(rect)) = (self.tab, key.and_then(|k| self.rect_of(&k))) {
            self.touched = true;
            self.show_rect(rect, 1.4);
        }
        if matches!(self.selected, Selected::Section(_)) {
            self.details = true;
        }
        cx.notify();
    }

    fn side(&self, cx: &mut Context<Self>) -> AnyElement {
        let tabs = [
            (Tab::Canvas, "Canvas", "tab-canvas"),
            (Tab::Focus, "Focus", "tab-focus"),
        ];
        let tabs = tabs.map(|(tab, name, id)| {
            button(id, name, self.tab == tab)
                .flex_1()
                .flex()
                .justify_center()
                .on_click(cx.listener(move |v, _, _, cx| {
                    v.tab = tab;
                    cx.notify();
                }))
        });
        let row = |id: ElementId, on: bool| {
            div()
                .id(id)
                .mx_2()
                .px_2()
                .py_1()
                .flex()
                .items_center()
                .gap_2()
                .rounded_md()
                .cursor_pointer()
                .when(on, |d| d.bg(rgb(HOVER)))
                .hover(|s| s.bg(rgb(SURFACE)))
        };
        let sections = self
            .state
            .plan
            .iter()
            .flat_map(|p| p.sections.iter().enumerate());
        let sections = sections.map(|(i, s)| {
            row(("section", i).into(), self.selected == Selected::Section(i))
                .child(div().flex_1().min_w_0().truncate().child(s.name.clone()))
                .child(
                    div()
                        .text_size(px(11.0))
                        .text_color(rgb(MUTED))
                        .child(format!("{} agents", s.steps.len())),
                )
                .on_click(cx.listener(move |v, _, _, cx| v.pick(Selected::Section(i), cx)))
        });
        let agents = self.state.panes.iter().map(|p| {
            let (word, colour) = p.status();
            let name = p.name.clone();
            let on = self.selected == Selected::Agent(p.name.clone());
            row(("agent", p.id as usize).into(), on)
                .child(dot(colour))
                .child(div().flex_1().min_w_0().truncate().child(p.name.clone()))
                .child(div().text_size(px(11.0)).text_color(rgb(MUTED)).child(word))
                .on_click(cx.listener(move |v, _, _, cx| v.pick(Selected::Agent(name.clone()), cx)))
        });
        div()
            .w(px(248.0))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(SIDE))
            .border_r_1()
            .border_color(rgb(LINE))
            .child(
                div()
                    .m_2()
                    .p_1()
                    .flex()
                    .gap_1()
                    .rounded_lg()
                    .bg(rgb(BG))
                    .children(tabs),
            )
            .child(
                div()
                    .id("side-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(heading("Battle plan"))
                    .children(sections)
                    .child(heading("Agents"))
                    .children(agents),
            )
            .child(div().p_2().border_t_1().border_color(rgb(LINE)).child(
                button("open-settings", "Settings", self.settings).on_click(cx.listener(
                    |v, _, _, cx| {
                        v.settings = !v.settings;
                        cx.notify();
                    },
                )),
            ))
            .into_any_element()
    }

    fn top(&self, cx: &mut Context<Self>) -> AnyElement {
        let title = match (&self.selected, &self.state.plan) {
            (Selected::Agent(name), _) if self.tab == Tab::Canvas => name.clone(),
            (Selected::Section(i), Some(plan)) if *i < plan.sections.len() => {
                plan.sections[*i].name.clone()
            }
            _ if self.tab == Tab::Modules => "Modules".to_owned(),
            (_, Some(plan)) if self.tab == Tab::Canvas => plan.name.clone(),
            _ if self.tab == Tab::Focus && self.members.is_empty() => {
                "Conversation: everyone".to_owned()
            }
            _ if self.tab == Tab::Focus => format!("Conversation: {}", self.members.join(", ")),
            _ => "Canvas".to_owned(),
        };
        let running = self.state.panes.iter().filter(|p| p.exit.is_none()).count();
        let under = self.error.clone().unwrap_or_else(|| {
            format!(
                "{running} agent{} running",
                if running == 1 { "" } else { "s" }
            )
        });
        div()
            .h(px(46.0))
            .flex_none()
            .px_3()
            .flex()
            .items_center()
            .gap_2()
            .border_b_1()
            .border_color(rgb(LINE))
            .child(
                button("toggle-side", "☰", false).on_click(cx.listener(|v, _, _, cx| {
                    v.sidebar = !v.sidebar;
                    cx.notify();
                })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(rgb(MUTED))
                            .child(under),
                    ),
            )
            .child(
                button("toggle-details", "Details", self.details).on_click(cx.listener(
                    |v, _, _, cx| {
                        v.details = !v.details;
                        cx.notify();
                    },
                )),
            )
            .into_any_element()
    }

    /// The battle plan graph, left of the plan file text.
    fn graph_card(&self) -> Option<AnyElement> {
        let &(x, y) = self.places.get(GRAPH)?;
        let graph = self.graph.clone()?;
        let (z, offset) = (self.zoom, self.offset);
        Some(
            div()
                .absolute()
                .left(px(offset.0 + x * z))
                .top(px(offset.1 + y * z))
                .w(px(graph.width * z))
                .h(px(graph.height * z))
                .child(
                    canvas(
                        |_, _, _| {},
                        move |b, _, window, cx| {
                            let (ox, oy) = x_y(b.origin);
                            let at = |gx: f32, gy: f32| point(px(ox + gx * z), px(oy + gy * z));
                            window.with_content_mask(Some(ContentMask { bounds: b }), |window| {
                                for arrow in &graph.arrows {
                                    let colour = if arrow.dashed { 0x555555 } else { 0x8a8a8a };
                                    for pair in arrow.points.windows(2) {
                                        let (x1, y1) = pair[0];
                                        let (x2, y2) = pair[1];
                                        let w = (x2 - x1).abs().max(2.0);
                                        let h = (y2 - y1).abs().max(2.0);
                                        window.paint_quad(fill(
                                            Bounds::new(
                                                at(
                                                    x1.min(x2) - if w <= 2.0 { 1.0 } else { 0.0 },
                                                    y1.min(y2) - if h <= 2.0 { 1.0 } else { 0.0 },
                                                ),
                                                size(px(w * z), px(h * z)),
                                            ),
                                            rgb(colour),
                                        ));
                                    }
                                    if let Some(&(hx, hy)) = arrow.points.last() {
                                        window.paint_quad(fill(
                                            Bounds::new(
                                                at(hx - 4.0, hy - 4.0),
                                                size(px(8.0 * z), px(8.0 * z)),
                                            ),
                                            rgb(colour),
                                        ));
                                    }
                                }
                                let ui = font(".SystemUIFont");
                                let mut bold = ui.clone();
                                bold.weight = FontWeight::MEDIUM;
                                for node in &graph.nodes {
                                    let (bg, edge) = match node.kind {
                                        plan_graph::Kind::Objective => (0x1c261c, 0x7aa87a),
                                        plan_graph::Kind::Observer => (SIDE, 0x6a8aaa),
                                        plan_graph::Kind::Production => (TERM, 0x4a4a4a),
                                    };
                                    let edge = if node.dashed { 0x555555 } else { edge };
                                    window.paint_quad(quad(
                                        Bounds::new(
                                            at(node.x, node.y),
                                            size(px(node.w * z), px(node.h * z)),
                                        ),
                                        px(10.0 * z),
                                        rgb(bg),
                                        px(1.0),
                                        rgb(edge),
                                        BorderStyle::Solid,
                                    ));
                                    if 13.0 * z < 4.0 {
                                        let mut bar = |row: f32, text: &str, colour: u32| {
                                            let width = (text.chars().count() as f32 * 7.0)
                                                .min(node.w - 24.0);
                                            window.paint_quad(fill(
                                                Bounds::new(
                                                    at(node.x + 12.0, node.y + row),
                                                    size(px(width * z), px((6.0 * z).max(1.0))),
                                                ),
                                                rgb(colour),
                                            ));
                                        };
                                        bar(12.0, &node.title, TEXT);
                                        for (i, ln) in node.lines.iter().enumerate() {
                                            bar(38.0 + i as f32 * 19.0, &ln.text, 0x6f6f6f);
                                        }
                                        continue;
                                    }
                                    let title_colour = if node.dashed { MUTED } else { TEXT };
                                    line(
                                        window,
                                        cx,
                                        at(node.x + 12.0, node.y + 9.0),
                                        node.title.clone(),
                                        13.0 * z,
                                        plain(&node.title, bold.clone(), title_colour),
                                        None,
                                    );
                                    for (i, ln) in node.lines.iter().enumerate() {
                                        let colour = if ln.muted || node.dashed {
                                            MUTED
                                        } else {
                                            0xc8c8c8
                                        };
                                        line(
                                            window,
                                            cx,
                                            at(node.x + 12.0, node.y + 34.0 + i as f32 * 19.0),
                                            ln.text.clone(),
                                            13.0 * z,
                                            plain(&ln.text, ui.clone(), colour),
                                            None,
                                        );
                                    }
                                }
                                if 11.5 * z >= 4.0 {
                                    for arrow in &graph.arrows {
                                        if let Some(label) = &arrow.label {
                                            let (lx, ly) = arrow.label_at;
                                            let shift = label.chars().count() as f32 * 3.2;
                                            line(
                                                window,
                                                cx,
                                                at(lx - shift, ly - 7.0),
                                                label.clone(),
                                                11.5 * z,
                                                plain(label, ui.clone(), MUTED),
                                                None,
                                            );
                                        }
                                    }
                                }
                            });
                        },
                    )
                    .size_full(),
                )
                .into_any_element(),
        )
    }

    /// The plan file itself, read-only, where the plan card would be.
    fn plan_card(&self, file: &PlanFile) -> Option<AnyElement> {
        let &(x, y) = self.places.get(PLAN)?;
        let (z, offset, font_size, cell) = (self.zoom, self.offset, self.font_size, self.cell);
        let (w, h) = self.plan_box();
        let file = file.clone();
        Some(
            div()
                .absolute()
                .left(px(offset.0 + x * z))
                .top(px(offset.1 + y * z))
                .w(px(w * z))
                .h(px(h * z))
                .rounded(px(12.0 * z))
                .bg(rgb(SIDE))
                .border_1()
                .border_color(rgb(LINE))
                .child(
                    canvas(
                        |_, _, _| {},
                        move |b, _, window, cx| {
                            let (ox, oy) = x_y(b.origin);
                            window.with_content_mask(Some(ContentMask { bounds: b }), |window| {
                                let mono = font(MONO);
                                let mut bold = mono.clone();
                                bold.weight = FontWeight::BOLD;
                                if 13.0 * z >= 5.0 {
                                    let title = format!("{} · read-only", file.name);
                                    line(
                                        window,
                                        cx,
                                        point(px(ox + PAD * z), px(oy + 6.0 * z)),
                                        title.clone(),
                                        13.0 * z,
                                        plain(&title, bold.clone(), TEXT),
                                        None,
                                    );
                                }
                                let size_px = font_size * z;
                                if size_px < 4.0 {
                                    for (i, ln) in file.lines.iter().enumerate() {
                                        let text = ln.text();
                                        if text.trim().is_empty() {
                                            continue;
                                        }
                                        let row = font_size * 1.35 * z;
                                        let width = (text.trim_end().chars().count() as f32
                                            * cell
                                            * size_px)
                                            .min(f32::from(b.size.width) - 2.0 * PAD * z);
                                        window.paint_quad(fill(
                                            Bounds::new(
                                                point(
                                                    px(ox + PAD * z),
                                                    px(oy
                                                        + (HEAD + i as f32 * font_size * 1.35) * z
                                                        + row * 0.3),
                                                ),
                                                size(px(width.max(1.0)), px((row * 0.4).max(1.0))),
                                            ),
                                            rgb(0x6f6f6f),
                                        ));
                                    }
                                    return;
                                }
                                let digits = file.lines.len().max(1).to_string().len();
                                for (i, ln) in file.lines.iter().enumerate() {
                                    let prefix = format!("{:>digits$}  ", i + 1);
                                    let text = format!("{prefix}{}", ln.text());
                                    let mut runs = plain(&prefix, mono.clone(), 0x6f6f6f);
                                    for run in &ln.runs {
                                        if run.text.is_empty() {
                                            continue;
                                        }
                                        runs.push(TextRun {
                                            len: run.text.len(),
                                            font: if run.style == Style::Header {
                                                bold.clone()
                                            } else {
                                                mono.clone()
                                            },
                                            color: rgb(match run.style {
                                                Style::Normal => INK,
                                                Style::Comment => MUTED,
                                                Style::Header => TEXT,
                                            })
                                            .into(),
                                            background_color: None,
                                            underline: None,
                                            strikethrough: None,
                                        });
                                    }
                                    line(
                                        window,
                                        cx,
                                        point(
                                            px(ox + PAD * z),
                                            px(oy + (HEAD + i as f32 * font_size * 1.35) * z),
                                        ),
                                        text,
                                        size_px,
                                        runs,
                                        Some(cell * size_px),
                                    );
                                }
                            });
                        },
                    )
                    .size_full(),
                )
                .into_any_element(),
        )
    }

    /// The battle plan as a card on the canvas: a column for each section, and
    /// in it the agents that work it, one after another.
    fn card(&self, plan: &Plan) -> Option<AnyElement> {
        let &(x, y) = self.places.get(PLAN)?;
        let z = self.zoom;
        let s = |v: f32| px(v * z);
        let measure = self.plan_size.clone();
        let columns = plan.sections.iter().enumerate().map(|(i, section)| {
            let chosen = self.selected == Selected::Section(i);
            let steps = section.steps.iter().enumerate().map(|(n, step)| {
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .when(n > 0, |d| {
                        d.child(div().w(s(2.0)).h(s(12.0)).bg(rgb(0x4a4a4a)))
                    })
                    .child(
                        div()
                            .w_full()
                            .p(s(8.0))
                            .rounded(s(8.0))
                            .bg(rgb(BG))
                            .border_1()
                            .border_color(rgb(LINE))
                            .child(
                                div()
                                    .text_size(s(12.0))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(step.role.clone()),
                            )
                            .child(
                                div()
                                    .text_size(s(11.0))
                                    .text_color(rgb(MUTED))
                                    .child(step.task.clone()),
                            ),
                    )
            });
            div()
                .w(s(COLUMN))
                .flex_none()
                .p(s(10.0))
                .rounded(s(10.0))
                .bg(rgb(SURFACE))
                .border_1()
                .border_color(rgb(if chosen { 0x8a8a8a } else { LINE }))
                .child(
                    div()
                        .text_size(s(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(section.name.clone()),
                )
                .child(
                    div()
                        .pb(s(8.0))
                        .text_size(s(11.0))
                        .text_color(rgb(MUTED))
                        .child(section.note.clone()),
                )
                .children(steps)
        });
        Some(
            div()
                .absolute()
                .left(px(self.offset.0 + x * z))
                .top(px(self.offset.1 + y * z))
                .w(s(self.plan_box().0))
                .p(s(19.0))
                .rounded(s(16.0))
                .bg(rgb(SIDE))
                .border_1()
                .border_color(rgb(LINE))
                .child(
                    div()
                        .text_size(s(19.0))
                        .font_weight(FontWeight::BOLD)
                        .child(plan.name.clone()),
                )
                .child(
                    div()
                        .pb(s(12.0))
                        .text_size(s(12.0))
                        .text_color(rgb(MUTED))
                        .child(plan.note.clone()),
                )
                .child(div().flex().items_start().gap(s(12.0)).children(columns))
                .child(
                    canvas(
                        move |b, _, _| {
                            measure.set((f32::from(b.size.width), f32::from(b.size.height)))
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                )
                .into_any_element(),
        )
    }

    fn board(&self, cx: &mut Context<Self>) -> AnyElement {
        let (z, offset, dots, font_size, cell) =
            (self.zoom, self.offset, self.dots, self.font_size, self.cell);
        let at = self.canvas_at.clone();
        let boxes: Vec<_> = self
            .state
            .panes
            .iter()
            .filter_map(|p| {
                let rect = self.rect_of(&p.name)?;
                Some((
                    p.clone(),
                    self.shown(p),
                    rect,
                    self.typing.as_deref() == Some(&p.name),
                ))
            })
            .collect();
        let terminals = canvas(
            move |b, _, _| at.set(b),
            move |b, _, window, cx| {
                let (ox, oy) = x_y(b.origin);
                let (w, h) = (f32::from(b.size.width), f32::from(b.size.height));
                window.with_content_mask(Some(ContentMask { bounds: b }), |window| {
                    let step = 24.0 * z * if z < 0.45 { 4.0 } else { 1.0 };
                    if dots && step > 6.0 {
                        let mut x = offset.0.rem_euclid(step);
                        while x < w {
                            let mut y = offset.1.rem_euclid(step);
                            while y < h {
                                window.paint_quad(fill(
                                    Bounds::new(
                                        point(px(ox + x), px(oy + y)),
                                        size(px(1.5), px(1.5)),
                                    ),
                                    rgb(0x3a3a3a),
                                ));
                                y += step;
                            }
                            x += step;
                        }
                    }
                    for (pane, shown, (x, y, bw, bh), chosen) in &boxes {
                        let place = Bounds::new(
                            point(px(ox + offset.0 + x * z), px(oy + offset.1 + y * z)),
                            size(px(bw * z), px(bh * z)),
                        );
                        if place.intersects(&b) {
                            paint_terminal(
                                window, cx, place, z, pane, *shown, *chosen, font_size, cell,
                            );
                        }
                    }
                });
            },
        )
        .size_full();
        // Pinching zooms; these only say how far and go back to seeing it all.
        let controls = div()
            .absolute()
            .left_3()
            .bottom_3()
            .flex()
            .items_center()
            .gap_1()
            .p_1()
            .rounded_lg()
            .bg(rgb(SIDE))
            .border_1()
            .border_color(rgb(LINE))
            .child(div().px_2().child(format!("{}%", (z * 100.0).round())))
            .child(
                button("zoom-fit", "Fit", false).on_click(cx.listener(|v, _, _, cx| {
                    v.touched = false;
                    v.fit();
                    cx.notify();
                })),
            );
        div()
            .flex_1()
            .min_w_0()
            .h_full()
            .relative()
            .overflow_hidden()
            .on_scroll(cx.listener(Self::wheel))
            .on_pinch(cx.listener(Self::pinch))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::press))
            .on_mouse_move(cx.listener(Self::pull))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::release))
            .child(terminals)
            .children(self.graph_card())
            .children(
                self.plan_file
                    .as_ref()
                    .and_then(|f| self.plan_card(f))
                    .or_else(|| self.state.plan.as_ref().and_then(|p| self.card(p))),
            )
            .child(controls)
            .into_any_element()
    }

    fn panel(&self) -> AnyElement {
        let mut rows: Vec<(String, String)> = Vec::new();
        let mut title = "Details".to_owned();
        match (&self.selected, &self.state.plan) {
            (Selected::Section(i), Some(plan)) if *i < plan.sections.len() => {
                let section = &plan.sections[*i];
                title = section.name.clone();
                rows.push(("About".into(), section.note.clone()));
                rows.extend(
                    section
                        .steps
                        .iter()
                        .map(|s| (s.role.clone(), s.task.clone())),
                );
            }
            _ => {
                if let Some(p) = self.current() {
                    title = p.name.clone();
                    let (cols, lines) = self.shown(p);
                    rows.push(("Status".into(), p.status().0.into()));
                    rows.push(("Command".into(), p.command.clone()));
                    rows.push((
                        "Terminal".into(),
                        format!("{}×{}, showing {cols}×{lines}", p.cols, p.rows),
                    ));
                    rows.push(("Quiet for".into(), format!("{}s", p.quiet)));
                    rows.push((
                        "Running for".into(),
                        format!("{}m {}s", p.age / 60, p.age % 60),
                    ));
                    rows.push(("Process".into(), p.pid.to_string()));
                }
                rows.push(("Scope".into(), self.state.scope.clone()));
            }
        }
        div()
            .id("panel")
            .w(px(280.0))
            .flex_none()
            .h_full()
            .overflow_y_scroll()
            .p_4()
            .bg(rgb(SIDE))
            .border_l_1()
            .border_color(rgb(LINE))
            .child(div().pb_2().font_weight(FontWeight::SEMIBOLD).child(title))
            .children(rows.into_iter().map(|(label, value)| {
                div()
                    .pb_3()
                    .child(
                        div()
                            .text_size(px(11.0))
                            .text_color(rgb(MUTED))
                            .child(label),
                    )
                    .child(div().child(value))
            }))
            .into_any_element()
    }

    /// Settings float over the window; nothing in them needs a page.
    fn floating(&self, cx: &mut Context<Self>) -> AnyElement {
        let toggle = |id: &'static str,
                      name: &str,
                      on: bool,
                      flip: fn(&mut View),
                      cx: &mut Context<Self>| {
            button(
                id,
                format!("{}  {name}", if on { "✓" } else { "  " }),
                false,
            )
            .on_click(cx.listener(move |v, _, _, cx| {
                flip(v);
                cx.notify();
            }))
        };
        div()
            .absolute()
            .left(px(8.0))
            .bottom(px(52.0))
            .w(px(232.0))
            .p_2()
            .rounded_lg()
            .bg(rgb(SURFACE))
            .border_1()
            .border_color(rgb(LINE))
            .shadow_lg()
            .occlude()
            .child(toggle(
                "set-side",
                "Sidebar",
                self.sidebar,
                |v| v.sidebar = !v.sidebar,
                cx,
            ))
            .child(toggle(
                "set-details",
                "Details panel",
                self.details,
                |v| v.details = !v.details,
                cx,
            ))
            .child(toggle(
                "set-dots",
                "Dot grid",
                self.dots,
                |v| v.dots = !v.dots,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_1()
                            .px_2()
                            .child(format!("Terminal text {}", self.font_size)),
                    )
                    .child(
                        button("text-less", "−", false).on_click(cx.listener(|v, _, _, cx| {
                            v.font_size = (v.font_size - 1.0).max(9.0);
                            v.arrange();
                            cx.notify();
                        })),
                    )
                    .child(
                        button("text-more", "+", false).on_click(cx.listener(|v, _, _, cx| {
                            v.font_size = (v.font_size + 1.0).min(20.0);
                            v.arrange();
                            cx.notify();
                        })),
                    ),
            )
            .child(
                button("set-tidy", "Tidy the canvas", false).on_click(cx.listener(
                    |v, _, _, cx| {
                        v.moved.clear();
                        v.touched = false;
                        v.arrange();
                        v.fit();
                        cx.notify();
                    },
                )),
            )
            .into_any_element()
    }
}

impl Render for View {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = match self.tab {
            Tab::Canvas => self.board(cx),
            Tab::Focus => self.chat(cx),
            Tab::Modules => {
                // Less the bars and panels around it.
                let mut space = window.viewport_size();
                space.height -= px(46.0);
                space.width -= px(if self.sidebar { 248.0 } else { 0.0 });
                space.width -= px(if self.details { 280.0 } else { 0.0 });
                modules::view(self.state.modules.as_deref(), &self.state.panes, space)
            }
        };
        div()
            .size_full()
            .relative()
            .flex()
            .bg(rgb(BG))
            .text_color(rgb(TEXT))
            .text_size(px(13.0))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .when(self.sidebar, |d| d.child(self.side(cx)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(self.top(cx))
                    .child(
                        div()
                            .flex_1()
                            .min_h_0()
                            .flex()
                            .child(main)
                            .when(self.details, |d| d.child(self.panel())),
                    ),
            )
            .when(self.settings, |d| d.child(self.floating(cx)))
    }
}

fn main() {
    let mut h1 = std::env::var("H1_BIN").unwrap_or_else(|_| "h1".to_owned());
    let mut scope = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut tab = Tab::Canvas;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match (arg.as_str(), args.next()) {
            ("--scope", Some(dir)) => scope = PathBuf::from(dir),
            ("--h1", Some(path)) => h1 = path,
            ("--view", Some(view)) if view == "chat" || view == "focus" => tab = Tab::Focus,
            ("--view", Some(view)) if view == "modules" => tab = Tab::Modules,
            ("--view", Some(_)) => {}
            _ => {
                eprintln!("usage: h1-app [--scope DIR] [--h1 PATH] [--view canvas|chat|modules]");
                std::process::exit(2);
            }
        }
    }
    let daemon = Daemon::new(h1, scope);
    application().run(move |cx: &mut App| {
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1400.0), px(900.0)),
                cx,
            ))),
            titlebar: Some(TitlebarOptions {
                title: Some("Battle plan".into()),
                ..Default::default()
            }),
            // The system draws the frame, as for any other app.
            window_decorations: Some(WindowDecorations::Server),
            app_id: Some("h1".to_owned()),
            ..Default::default()
        };
        let task = cx.open_window(options, move |window, cx| {
            cx.new(|cx| View::new(daemon, tab, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(e) = task.await {
                eprintln!("h1-app: cannot open a window: {e:#}");
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
        cx.activate(true);
    });
}
