//! The two canvas pages, checked without a browser.

#[test]
fn every_element_the_canvas_writes_to_exists() {
    let page = include_str!("../src/canvas.html");
    let missing: Vec<&str> = page
        .split("$(\"")
        .skip(1)
        .filter_map(|rest| rest.split_once("\")").map(|(id, _)| id))
        .filter(|id| !page.contains(&format!("id=\"{id}\"")))
        .collect();
    assert!(missing.is_empty(), "no element with id {missing:?}");
}
