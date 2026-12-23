//! How done each part is, as a figure that follows the work. The drawing is
//! `h1.modules.svg` in the scope, read again on every poll; `{{working:a,b}}`
//! in it turns on while terminal `a` or `b` is writing.

use crate::daemon::Pane;
use gpui::{AnyElement, Image, ImageFormat, Pixels, Size, div, img, prelude::*, px};
use std::path::Path;
use std::sync::Arc;

pub fn read(scope: &Path) -> Option<String> {
    let file = scope.join("h1.modules.svg");
    if std::fs::metadata(&file).ok()?.len() > 512 * 1024 {
        return None;
    }
    std::fs::read_to_string(file).ok()
}

/// The drawing with each working mark set on or off.
fn marked(figure: &str, panes: &[Pane]) -> String {
    let busy = |names: &str| {
        names.split(',').any(|n| {
            panes
                .iter()
                .any(|p| p.name == n && p.exit.is_none() && p.quiet <= 90)
        })
    };
    let mut out = String::with_capacity(figure.len());
    let mut rest = figure;
    while let Some((before, after)) = rest.split_once("{{working:") {
        let Some((names, tail)) = after.split_once("}}") else {
            break;
        };
        out.push_str(before);
        out.push(if busy(names) { '1' } else { '0' });
        rest = tail;
    }
    out.push_str(rest);
    out
}

fn attribute<'a>(figure: &'a str, name: &str) -> Option<&'a str> {
    let (_, after) = figure.split_once(&format!("{name}='"))?;
    after.split_once('\'').map(|(value, _)| value)
}

/// The parts the drawing is folded into, as (top, height), and its width.
fn panels(figure: &str) -> Option<(f32, Vec<(f32, f32)>)> {
    let width = attribute(figure, "data-width")?.parse().ok()?;
    let parts = attribute(figure, "data-panels")?
        .split(';')
        .map(|p| {
            let (top, high) = p.split_once(',')?;
            Some((top.parse().ok()?, high.parse().ok()?))
        })
        .collect::<Option<Vec<_>>>()?;
    Some((width, parts))
}

/// The panels side by side, as large as the space allows.
pub fn view(figure: Option<&str>, panes: &[Pane], space: Size<Pixels>) -> AnyElement {
    let Some((figure, (width, parts))) = figure.and_then(|f| Some((f, panels(f)?))) else {
        return div()
            .flex_1()
            .p_6()
            .child("No h1.modules.svg in this folder.")
            .into_any_element();
    };
    let figure = marked(figure, panes);
    let tallest = parts.iter().map(|p| p.1).fold(1.0f32, f32::max);
    let wide = width * parts.len() as f32;
    let z = ((f32::from(space.height) - 24.0) / tallest)
        .min((f32::from(space.width) - 72.0) / wide)
        .max(0.2);
    div()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_hidden()
        .flex()
        .justify_center()
        .items_start()
        .gap_6()
        .p_3()
        .children(parts.into_iter().map(|(top, high)| {
            let (w, h) = ((width * z).round(), (high * z).round());
            let svg = figure
                .replace("{{view}}", &format!("0 {top} {width} {high}"))
                .replace("{{width}}", &w.to_string())
                .replace("{{height}}", &h.to_string());
            img(Arc::new(Image::from_bytes(
                ImageFormat::Svg,
                svg.into_bytes(),
            )))
            .flex_none()
            .w(px(w))
            .h(px(h))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_figure_says_how_it_folds_and_who_is_busy() {
        let f =
            "<svg data-width='440' data-panels='0,694;694,870'><g opacity='{{working:x}}'/></svg>";
        assert_eq!(
            super::panels(f),
            Some((440.0, vec![(0.0, 694.0), (694.0, 870.0)]))
        );
        assert!(super::marked(f, &[]).contains("opacity='0'"));
    }
}
