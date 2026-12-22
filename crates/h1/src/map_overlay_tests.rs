//! Overlay tests for `--plan`: houses at 0 units, no-plan unchanged, dry-run.

use std::collections::BTreeMap;

use battleplan::spec::Spec;

use crate::map::build_map;

const SRC: &str = r#"
battleplan 1
defaults { model_policy = "system-one" sandbox = "local" }
provider "p" { type = "pi" }
model "m" { provider = "p" id = "pi" capabilities = ["chat"] }
prototype "u" { kind = "h1" role = "worker" model = "m" open { command = ["true"] } }
pool "throwaway" { prototype = "u" min = 0 max = 2 quota = "local" constraints = { task = "test" } }
"#;

fn spec() -> Spec {
    battleplan::load::load_str("t.bp", SRC, &BTreeMap::new()).unwrap()
}

#[test]
fn zero_unit_houses_present_in_overlay() {
    let map = build_map(&[], &[], &[], Some(&spec()), "t".into());
    let json = serde_json::to_string(&map).unwrap();
    assert!(json.contains("pool:throwaway"));
    assert!(json.contains("production"));
    assert!(json.contains("\"activeUnits\":0"));
}

#[test]
fn no_plan_leaves_map_unchanged() {
    let map = build_map(&[], &[], &[], None, "t".into());
    let json = serde_json::to_string(&map).unwrap();
    assert!(!json.contains("pool:"));
    assert!(!json.contains("\"battleplan\""));
}

#[test]
fn dry_run_of_bp_plan_returns_plan_without_spawning() {
    let dir = std::env::temp_dir().join("h1-overlay-test");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("plan.bp");
    std::fs::write(&file, SRC).unwrap();
    let code = super::produce_bp::run_bp(&file, true, 3).unwrap();
    assert_eq!(code, 0);
    std::fs::remove_file(&file).ok();
}
