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

/// Just enough of a browser for the hub page: elements that hold text and
/// children, and a box ten lines high that clamps its scroll as one does.
const BROWSER: &str = r#"
class El {
  constructor(tag) { this.tag = tag; this.kids = []; this.dataset = {}; this.own = ''; this.top = 0; }
  append(...n) { this.kids.push(...n); }
  replaceChildren(...n) { this.kids = n; }
  set textContent(t) { this.own = String(t); this.kids = []; }
  get textContent() { return this.own + this.kids.map(k => k.textContent).join(''); }
  get scrollHeight() { return Math.max(10, this.textContent.split('\n').length); }
  get clientHeight() { return 10; }
  get scrollTop() { return this.top; }
  set scrollTop(v) { this.top = Math.max(0, Math.min(v, this.scrollHeight - this.clientHeight)); }
  querySelectorAll(tag) { return this.kids.flatMap(k => [...(k.tag === tag ? [k] : []), ...k.querySelectorAll(tag)]); }
}
const byId = { app: new El('main'), counts: new El('span'), status: new El('span') };
globalThis.document = { getElementById: id => byId[id], createElement: tag => new El(tag) };
globalThis.location = { hash: '#t=x' };
let lines = 1, tick;
globalThis.setInterval = f => { tick = f; };
globalThis.fetch = async () => ({ ok: true, json: async () => ({ scopes: [{ path: '/s', terminals:
  [{ id: 1, name: 'u', text: Array.from({ length: lines }, (_, i) => 'line ' + i).join('\n') }] }] }) });
const show = async n => { lines = n; await tick(); await new Promise(r => setImmediate(r)); return byId.app.querySelectorAll('pre')[0]; };
"#;

const CHECK: &str = r#"
(async () => {
  await new Promise(r => setImmediate(r));
  let pre = await show(30);
  if (pre.scrollTop !== 20) throw new Error('stopped following the output at ' + pre.scrollTop);
  pre.scrollTop = 5;
  pre = await show(40);
  if (pre.scrollTop !== 5) throw new Error('left where the reader scrolled, for ' + pre.scrollTop);
})();
"#;

#[test]
fn a_hub_terminal_follows_its_output_until_scrolled_up() {
    let page = include_str!("../src/hub.html");
    let script = page.split("<script>").nth(1).unwrap();
    let script = script.split("</script>").next().unwrap();
    let file = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("hub-page.js");
    std::fs::write(&file, format!("{BROWSER}{script}{CHECK}")).unwrap();
    let out = match std::process::Command::new("node").arg(&file).output() {
        Ok(out) => out,
        Err(e) => return eprintln!("skipped: node: {e}"),
    };
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
