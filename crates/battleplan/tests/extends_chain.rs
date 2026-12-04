use battleplan::load::load_str;
use std::collections::BTreeMap;

const HEADER: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
system_one { fallback = "m" }
"#;

#[test]
fn thousand_prototype_extends_links_load() {
    let mut source = String::from(HEADER);
    source.push_str(
        "prototype \"p0\" { kind = \"h1\" role = \"worker\" open { command = [\"cat\"] } }\n",
    );
    for i in 1..=1000 {
        source.push_str(&format!(
            "prototype \"p{i}\" {{ extends = \"p{}\" }}\n",
            i - 1
        ));
    }
    source.push_str(
        "harness \"worker\" { prototype = \"p1000\" }\nteam \"default\" { root = \"worker\" }\n",
    );
    let spec = load_str("extends.bp", &source, &BTreeMap::new()).unwrap_or_else(|errors| {
        let first = errors
            .0
            .first()
            .map(|d| d.detail.as_str())
            .unwrap_or("no diagnostic");
        panic!(
            "extends chain did not load ({} diagnostics): {first}",
            errors.0.len()
        )
    });
    let worker = spec.harness("worker").expect("worker is present");
    assert_eq!(worker.role, "worker");
    assert_eq!(worker.open.command[0].display(), "cat");
}

#[test]
fn thousand_parent_links_load() {
    let mut source = String::from(HEADER);
    source.push_str(
        "harness \"n0\" { kind = \"h1\" role = \"worker\" open { command = [\"cat\"] } }\n",
    );
    for i in 1..=1000 {
        source.push_str(&format!("harness \"n{i}\" {{ kind = \"h1\" role = \"worker\" parent = \"n{}\" open {{ command = [\"cat\"] }} }}\n", i - 1));
    }
    source.push_str("team \"default\" { root = \"n0\" }\n");
    let spec = load_str("parent.bp", &source, &BTreeMap::new())
        .unwrap_or_else(|errors| panic!("{}", errors.render(&source)));
    assert_eq!(spec.harnesses.len(), 1001);
    assert_eq!(
        spec.harness("n1000").unwrap().parent.as_deref(),
        Some("n999")
    );
}

#[test]
fn parent_cycle_diagnostic_names_the_path() {
    let source = format!(
        "{HEADER}{}",
        r#"
harness "alpha" { kind = "h1" role = "worker" parent = "beta" open { command = ["cat"] } }
harness "beta" { kind = "h1" role = "worker" parent = "gamma" open { command = ["cat"] } }
harness "gamma" { kind = "h1" role = "worker" parent = "alpha" open { command = ["cat"] } }
team "default" { root = "alpha" }
"#
    );
    let errors = load_str("cycle.bp", &source, &BTreeMap::new()).unwrap_err();
    let text = errors.render(&source);
    assert!(
        text.contains("alpha -> beta -> gamma -> alpha")
            || text.contains("beta -> gamma -> alpha -> beta")
            || text.contains("gamma -> alpha -> beta -> gamma"),
        "diagnostic must name the cycle path: {text}"
    );
}

#[test]
fn extends_child_overrides_parent_and_merges_open() {
    let source = format!(
        "{HEADER}{}",
        r#"
prototype "base" { kind = "h1" role = "worker" open { command = ["cat"] cwd = "/tmp" } }
prototype "lead" { extends = "base" role = "lead" open { command = ["sh"] } }
harness "boss" { prototype = "lead" }
team "default" { root = "boss" }
"#
    );
    let spec = load_str("merge.bp", &source, &BTreeMap::new())
        .unwrap_or_else(|errors| panic!("{}", errors.render(&source)));
    let boss = spec.harness("boss").unwrap();
    assert_eq!(boss.role, "lead");
    assert_eq!(boss.open.command[0].display(), "sh");
}

#[test]
fn extends_cycle_diagnostic_names_the_path() {
    let source = format!(
        "{HEADER}{}",
        r#"
prototype "a" { extends = "b" kind = "h1" role = "worker" open { command = ["cat"] } }
prototype "b" { extends = "a" }
harness "w" { prototype = "a" }
team "default" { root = "w" }
"#
    );
    let text = load_str("cycle.bp", &source, &BTreeMap::new())
        .unwrap_err()
        .render(&source);
    assert!(
        text.contains("a -> b -> a") || text.contains("b -> a -> b"),
        "diagnostic must name the extends cycle: {text}"
    );
}

#[test]
fn extends_unknown_prototype_names_the_target() {
    let source = format!(
        "{HEADER}{}",
        r#"
prototype "child" { extends = "missing" kind = "h1" role = "worker" open { command = ["cat"] } }
harness "w" { prototype = "child" }
team "default" { root = "w" }
"#
    );
    let text = load_str("unknown.bp", &source, &BTreeMap::new())
        .unwrap_err()
        .render(&source);
    assert!(
        text.contains("missing") && text.contains("unknown prototype"),
        "diagnostic must name the unknown extends target: {text}"
    );
}

#[test]
fn extends_child_setup_hook_replaces_parent_setup() {
    let source = format!(
        "{HEADER}{}",
        r#"
prototype "base" { kind = "h1" role = "worker" open { command = ["cat"] } setup { alloc "port" { range = "46000-46999" env = "HTTP_PORT" } } mount { send { text = "base-mount" } } }
prototype "child" { extends = "base" setup { run { command = ["child-setup"] } } }
harness "worker" { prototype = "child" }
team "default" { root = "worker" }
"#
    );
    let spec = load_str("hook-merge.bp", &source, &BTreeMap::new())
        .unwrap_or_else(|errors| panic!("{}", errors.render(&source)));
    let worker = spec.harness("worker").unwrap();
    let setup = worker.hooks.iter().find(|h| h.name == "setup").unwrap();
    assert_eq!(
        setup
            .steps
            .iter()
            .map(|s| s.kind.as_str())
            .collect::<Vec<_>>(),
        ["run"],
        "child setup must replace parent setup, not merge"
    );
    let mount = worker.hooks.iter().find(|h| h.name == "mount").unwrap();
    assert_eq!(
        mount
            .steps
            .iter()
            .map(|s| s.kind.as_str())
            .collect::<Vec<_>>(),
        ["send"]
    );
}

#[test]
fn hooks_inherited_through_extends_are_stamped_per_replica() {
    let source = format!(
        "{HEADER}{}",
        r#"
prototype "base" { kind = "h1" role = "worker" open { command = ["cat"] } mount { send { text = "you are ${index}" } } }
prototype "child" { extends = "base" }
harness "worker" { prototype = "child" count = 2 }
team "default" { root = "worker-1" members = ["worker-2"] }
"#
    );
    let spec = load_str("inherit.bp", &source, &BTreeMap::new())
        .unwrap_or_else(|errors| panic!("{}", errors.render(&source)));
    for index in 1..=2 {
        let mount = &spec.harness(&format!("worker-{index}")).unwrap().hooks[0];
        assert_eq!(mount.name, "mount");
        assert!(
            matches!(&mount.steps[0].attributes[0].1, battleplan::spec::HookValue::Text(t) if t.display() == format!("you are {index}")),
            "{mount:?}"
        );
    }
}
