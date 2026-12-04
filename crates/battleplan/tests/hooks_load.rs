use battleplan::load::load_str;
use battleplan::spec::{HookValue, Part};
use std::collections::BTreeMap;

const BASE: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "model" capabilities = ["chat"] }
system_one { fallback = "m" }
vault "main" { provider = "env" }
"#;

#[test]
fn three_hooks_load_and_prototype_steps_inherit_and_stamp() {
    let source = format!(
        "{BASE}{}",
        r#"
prototype "base" {
  kind = "h1" role = "worker"
  open { command = ["cat"] }
  setup {
    alloc "port" { range = "46000-46999" env = "HTTP_PORT" }
    run { command = ["tool", "${index}"] env = { TOKEN = "${vault.main.TOKEN}" VALUE = "${env.VALUE}" } }
  }
  mount { send { text = "prototype" } }
  unmount { signal { emit = "bye-${index}" } release "port" { value = "${index}" } }
}
harness "worker" {
  prototype = "base" count = 2
  mount { send { text = "worker-${index}" } relation { target = "worker-${index}" } }
}
team "default" { root = "worker-1" members = ["worker-2"] }
"#
    );
    let spec = load_str("hooks.bp", &source, &BTreeMap::new())
        .unwrap_or_else(|errors| panic!("{}", errors.render(&source)));
    for index in 1..=2 {
        let h = spec.harness(&format!("worker-{index}")).unwrap();
        assert_eq!(h.hooks.len(), 3);
        let setup = h.hooks.iter().find(|h| h.name == "setup").unwrap();
        assert_eq!(
            setup
                .steps
                .iter()
                .map(|s| s.kind.as_str())
                .collect::<Vec<_>>(),
            ["alloc", "run"]
        );
        let run = &setup.steps[1];
        let env = run.attributes.iter().find(|(k, _)| k == "env").unwrap();
        let HookValue::Map(env) = &env.1 else {
            panic!("expected env map")
        };
        assert!(
            matches!(&env[0].1, HookValue::Text(t) if matches!(&t.0[..], [Part::Vault(v, k)] if v == "main" && k == "TOKEN"))
        );
        assert!(
            matches!(&env[1].1, HookValue::Text(t) if matches!(&t.0[..], [Part::Env(n)] if n == "VALUE"))
        );
        let mount = h.hooks.iter().find(|h| h.name == "mount").unwrap();
        assert_eq!(
            mount
                .steps
                .iter()
                .map(|s| s.kind.as_str())
                .collect::<Vec<_>>(),
            ["send", "relation"]
        );
        assert!(
            matches!(&mount.steps[0].attributes[0].1, HookValue::Text(t) if t.display() == format!("worker-{index}"))
        );
        let unmount = h.hooks.iter().find(|h| h.name == "unmount").unwrap();
        assert!(
            matches!(&unmount.steps[0].attributes[0].1, HookValue::Text(t) if t.display() == format!("bye-{index}"))
        );
    }
}

#[test]
fn unknown_hooks_or_steps_and_vault_argv_are_rejected() {
    for hook in [
        "unknown { send { text = \"x\" } }",
        "setup { unknown { text = \"x\" } }",
        "setup { run { command = [\"${vault.main.TOKEN}\"] } }",
        "setup { send { text = \"x\" when = true } }",
    ] {
        let source = format!(
            "{BASE}\nharness \"h\" {{ kind = \"h1\" role = \"worker\" open {{ command = [\"cat\"] }} {hook} }}\nteam \"default\" {{ root = \"h\" }}\n"
        );
        let result = load_str("bad.bp", &source, &BTreeMap::new());
        assert!(result.is_err(), "accepted invalid hook: {hook}");
    }
}
