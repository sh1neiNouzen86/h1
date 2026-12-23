//! How done each module is, as a picture that follows the work. The blocks come
//! from `h1.modules.json` in the scope; what is being worked on right now comes
//! from the daemon's terminals.

use crate::daemon::Pane;
use gpui::{AnyElement, Div, FontWeight, div, prelude::*, px, relative, rgb};
use serde_json::Value;
use std::path::Path;

/// Every check passed.
const DONE: u32 = 0x2f6feb;
/// As much as is done of a part that is not finished.
const PART: u32 = 0x454545;
const EDGE: u32 = 0x3d3d3d;
const TEXT: u32 = 0xececec;
const SOFT: u32 = 0xc4c4c4;

#[derive(Clone)]
pub struct Block {
    pub name: String,
    /// None: not scored yet.
    pub percent: Option<u64>,
    pub line: String,
    /// Names of the terminals working on it.
    pub jobs: Vec<String>,
    /// Whether it counts in "N of M done".
    pub counted: bool,
}

#[derive(Clone, Default)]
pub struct Modules {
    pub note: String,
    pub rows: Vec<Vec<Block>>,
}

fn parse(v: &Value) -> Modules {
    let word = |v: &Value| v.as_str().unwrap_or_default().to_owned();
    let block = |b: &Value| Block {
        name: word(&b["name"]),
        percent: b["percent"].as_u64().map(|p| p.min(100)),
        line: word(&b["line"]),
        jobs: b["jobs"]
            .as_array()
            .map(|j| j.iter().map(&word).collect())
            .unwrap_or_default(),
        counted: b["counted"].as_bool().unwrap_or(true),
    };
    let row = |r: &Value| {
        r.as_array()
            .map(|r| r.iter().map(block).collect())
            .unwrap_or_default()
    };
    Modules {
        note: word(&v["note"]),
        rows: v["rows"]
            .as_array()
            .map(|r| r.iter().map(row).collect())
            .unwrap_or_default(),
    }
}

pub fn read(scope: &Path) -> Option<Modules> {
    let file = scope.join("h1.modules.json");
    if std::fs::metadata(&file).ok()?.len() > 256 * 1024 {
        return None;
    }
    Some(parse(
        &serde_json::from_slice(&std::fs::read(file).ok()?).ok()?,
    ))
}

/// What is being done on a block right now, if anything.
fn live(block: &Block, panes: &[Pane]) -> Option<String> {
    let working: Vec<String> = block
        .jobs
        .iter()
        .filter_map(|job| panes.iter().find(|p| &p.name == job && p.exit.is_none()))
        .map(|p| match p.quiet {
            0..=60 => p.name.clone(),
            q => format!("{} (quiet {}m)", p.name, q / 60),
        })
        .collect();
    (!working.is_empty()).then(|| format!("● working now: {}", working.join(", ")))
}

fn card(block: &Block, panes: &[Pane]) -> Div {
    let done = block.percent == Some(100);
    let now = live(block, panes);
    let share = block.percent.unwrap_or(0) as f32 / 100.0;
    div()
        .flex_1()
        .min_w_0()
        .relative()
        .overflow_hidden()
        .rounded_lg()
        .border_2()
        .border_color(rgb(if now.is_some() { SOFT } else { EDGE }))
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(relative(share))
                .bg(rgb(if done { DONE } else { PART })),
        )
        .child(
            div()
                .relative()
                .p_3()
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .gap_2()
                        .text_size(px(16.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(div().min_w_0().truncate().child(block.name.clone()))
                        .child(block.percent.map_or("new".to_owned(), |p| format!("{p}%"))),
                )
                .child(
                    div()
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(rgb(if done { TEXT } else { SOFT }))
                        .child(block.line.clone()),
                )
                .child(
                    div()
                        .min_h(px(17.0))
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(rgb(TEXT))
                        .child(now.unwrap_or_default()),
                ),
        )
}

pub fn view(modules: Option<&Modules>, panes: &[Pane]) -> AnyElement {
    let Some(modules) = modules else {
        return div()
            .flex_1()
            .p_6()
            .child("No h1.modules.json in this folder.")
            .into_any_element();
    };
    let counted = || modules.rows.iter().flatten().filter(|b| b.counted);
    let done = counted().filter(|b| b.percent == Some(100)).count();
    div()
        .id("modules")
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scroll()
        .p_6()
        .flex()
        .flex_col()
        .gap_3()
        .child(
            div()
                .text_size(px(26.0))
                .font_weight(FontWeight::BOLD)
                .child(format!("{done} of {} modules are done", counted().count())),
        )
        .child(
            div()
                .pb_2()
                .text_size(px(13.0))
                .text_color(rgb(SOFT))
                .child(modules.note.clone()),
        )
        .children(modules.rows.iter().map(|row| {
            div()
                .flex()
                .items_stretch()
                .gap_3()
                .children(row.iter().map(|b| card(b, panes)))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_block_keeps_its_share_and_counts() {
        let v = serde_json::json!({ "rows": [[
            { "name": "a", "percent": 100 },
            { "name": "b", "percent": 250, "counted": false },
            { "name": "c" },
        ]]});
        let m = super::parse(&v);
        let shares: Vec<_> = m.rows[0].iter().map(|b| (b.percent, b.counted)).collect();
        assert_eq!(
            shares,
            [(Some(100), true), (Some(100), false), (None, true)]
        );
    }
}
