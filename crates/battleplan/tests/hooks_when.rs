//! `when` on a hook step is a static condition, evaluated per replica after `${index}` is stamped.

use battleplan::load::load_str;
use std::collections::BTreeMap;

const BASE: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "model" capabilities = ["chat"] }
system_one { fallback = "m" }
variable "tier" { type = "string" default = "lite" }
"#;

fn kinds(spec: &battleplan::spec::Spec, harness: &str, hook: &str) -> Vec<String> {
    spec.harness(harness)
        .unwrap()
        .hooks
        .iter()
        .find(|h| h.name == hook)
        .map(|h| h.steps.iter().map(|s| s.kind.clone()).collect())
        .unwrap_or_default()
}

#[test]
fn step_when_keeps_and_drops_per_replica_and_by_variable() {
    let source = format!(
        "{BASE}{}",
        r#"
harness "worker" {
  kind = "h1" role = "worker" count = 2
  open { command = ["cat"] }
  setup {
    alloc "port" { range = "46000-46999" env = "HTTP_PORT" when = "${index}" == "1" }
    run { command = ["true"] when = var.tier == "full" }
  }
  mount { send { text = "hi" } }
}
team "default" { root = "worker-1" members = ["worker-2"] }
"#
    );
    let spec = load_str("when.bp", &source, &BTreeMap::new())
        .unwrap_or_else(|e| panic!("{}", e.render(&source)));
    assert_eq!(kinds(&spec, "worker-1", "setup"), ["alloc"]);
    assert!(kinds(&spec, "worker-2", "setup").is_empty());
    assert_eq!(kinds(&spec, "worker-2", "mount"), ["send"]);
    let step = &spec.harness("worker-1").unwrap().hooks[0].steps[0];
    assert!(
        !step.attributes.iter().any(|(k, _)| k == "when"),
        "when is consumed at load time"
    );
}

#[test]
fn step_when_from_a_prototype_is_evaluated_for_each_consumer() {
    let source = format!(
        "{BASE}{}",
        r#"
prototype "base" {
  kind = "h1" role = "worker"
  open { command = ["cat"] }
  setup { run { command = ["true"] when = "${index}" != "1" } }
}
harness "worker" { prototype = "base" count = 2 }
team "default" { root = "worker-1" members = ["worker-2"] }
"#
    );
    let spec = load_str("proto.bp", &source, &BTreeMap::new())
        .unwrap_or_else(|e| panic!("{}", e.render(&source)));
    assert!(kinds(&spec, "worker-1", "setup").is_empty());
    assert_eq!(kinds(&spec, "worker-2", "setup"), ["run"]);
}

#[test]
fn invalid_step_condition_is_an_error() {
    let source = format!(
        "{BASE}{}",
        r#"
harness "worker" {
  kind = "h1" role = "worker"
  open { command = ["cat"] }
  setup { run { command = ["true"] when = 3 } }
}
team "default" { root = "worker" }
"#
    );
    let text = load_str("bad.bp", &source, &BTreeMap::new())
        .unwrap_err()
        .render(&source);
    assert!(text.contains("Invalid condition"), "{text}");
}
