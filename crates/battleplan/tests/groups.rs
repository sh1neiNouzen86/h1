//! `group` stamps one harness per member from a prototype; `${name}`, `${member}`, `${parent}` and
//! `${role}` are filled in after the prototype merge; `count` on a group stamps each member.

use battleplan::load::load_str;
use std::collections::BTreeMap;

const BASE: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "model" capabilities = ["chat"] }
system_one { fallback = "m" }
defaults { worktree_root = "/wt" }
prototype "worker" { kind = "h1" role = "worker" open { command = ["cat"] title = "${role} ${member} of ${parent}" } }
harness "lead" { kind = "h1" role = "commander" open { command = ["cat"] } }
"#;

fn load(extra: &str) -> Result<battleplan::spec::Spec, String> {
    let source = format!("{BASE}{extra}");
    load_str("g.bp", &source, &BTreeMap::new()).map_err(|e| e.render(&source))
}

#[test]
fn group_stamps_members_in_order_with_names_filled_in() {
    let spec = load(
        r#"
group "ws" {
  prototype = "worker" parent = "lead" prefix = "w-" members = ["a", "b"]
  open { cwd = "${defaults.worktree_root}/${name}" }
}
team "default" { root = "lead" }
"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let labels: Vec<&str> = spec.harnesses.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(labels, ["lead", "w-a", "w-b"]);
    let a = spec.harness("w-a").unwrap();
    assert_eq!(a.parent.as_deref(), Some("lead"));
    assert_eq!(a.open.cwd.as_ref().unwrap().display(), "/wt/w-a");
    assert_eq!(a.open.title.as_ref().unwrap().display(), "worker a of lead");
}

#[test]
fn count_on_a_group_stamps_every_member() {
    let spec = load(
        r#"
group "ws" { prototype = "worker" parent = "lead" members = ["a", "b"] count = 2 }
team "default" { root = "lead" }
"#,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let labels: Vec<&str> = spec.harnesses.iter().map(|h| h.name.as_str()).collect();
    assert_eq!(labels, ["lead", "a-1", "a-2", "b-1", "b-2"]);
    assert_eq!(
        spec.harness("b-2")
            .unwrap()
            .open
            .title
            .as_ref()
            .unwrap()
            .display(),
        "worker b of lead"
    );
}

#[test]
fn group_errors_are_reported() {
    for (extra, needle) in [
        (
            r#"group "ws" { prototype = "worker" members = ["a", "a"] }"#,
            "listed twice",
        ),
        (r#"group "ws" { members = ["a"] }"#, "needs \"prototype\""),
        (
            r#"group "ws" { prototype = "worker" prefix = "le" members = ["ad"] }"#,
            "lead",
        ),
        (
            r#"harness "solo" { kind = "h1" role = "worker" open { command = ["cat"] title = "${member}" } }"#,
            "${member}",
        ),
    ] {
        let text = load(&format!(
            "{extra}\nteam \"default\" {{ root = \"lead\" }}\n"
        ))
        .expect_err(extra);
        assert!(text.contains(needle), "{extra}: {text}");
    }
}
