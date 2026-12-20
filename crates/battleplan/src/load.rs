//! The whole front end in one call.

use std::collections::BTreeMap;
use std::path::Path;

use crate::diag::Diagnostics;
use crate::spec::Spec;

/// parse -> resolve -> schema. Diagnostics carry the file name given here.
pub fn load_str(
    name: &str,
    src: &str,
    overrides: &BTreeMap<String, String>,
) -> Result<Spec, Diagnostics> {
    let file = crate::parser::parse(name, src)?;
    let scope = crate::scope::Scope::build(&file);
    let resolved = crate::resolve::resolve(file, overrides, &scope)?;
    // `count` is a plain number once `var.*` is folded in: stamp the replicas, then take the scope
    // of what was actually stamped.
    let expanded = crate::expand::expand(resolved)?;
    let scope = crate::scope::Scope::build(&expanded);
    crate::schema::build(&expanded, &scope)
}

/// Reads `path` and runs [`load_str`]. The error message is the rendered, Terraform-style text.
pub fn load_file(path: &Path, overrides: &BTreeMap<String, String>) -> anyhow::Result<Spec> {
    let src = std::fs::read_to_string(path)
        .map_err(|e| anyhow::anyhow!("failed to read {}: {e}", path.display()))?;
    load_str(&path.display().to_string(), &src, overrides)
        .map_err(|diags| anyhow::anyhow!(diags.render(&src)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{ApiType, ModelRef};

    fn no_overrides() -> BTreeMap<String, String> {
        BTreeMap::new()
    }

    #[test]
    fn load_str_diagnostics_and_canonical() {
        // was: load_str_returns_parse_diagnostics_first
        {
            let d = load_str("x.bp", "battleplan 2\n", &no_overrides()).unwrap_err();
            assert!(!d.0.is_empty());
            assert_eq!(d.0[0].file, "x.bp");
        }
        // was: load_str_canonical_succeeds_once_schema_lands
        {
            let src = include_str!("../tests/fixtures/canonical.bp");
            let spec = load_str("canonical.bp", src, &no_overrides()).expect("canonical must load");
            assert_eq!(spec.version, 1);
            assert_eq!(spec.file, "canonical.bp");
            assert_eq!(spec.variables.len(), 1);
            assert_eq!(spec.variables[0].name, "work_dir");
            assert_eq!(spec.variables[0].var_type, "string");
            assert_eq!(spec.variables[0].value, serde_json::json!("./work"));
            assert_eq!(spec.defaults.model_policy.as_deref(), Some("system-one"));
            assert_eq!(spec.defaults.sandbox.as_deref(), Some("local"));
            assert_eq!(spec.providers.len(), 1);
            assert_eq!(spec.providers[0].name, "anthropic");
            assert_eq!(spec.providers[0].provider_type, "anthropic");
            assert_eq!(
                spec.providers[0].api_key_env.as_deref(),
                Some("ANTHROPIC_API_KEY")
            );
            assert_eq!(spec.providers[0].base_url, None);
            assert_eq!(spec.models.len(), 1);
            assert_eq!(spec.models[0].name, "sonnet");
            assert_eq!(spec.models[0].provider, "anthropic");
            assert_eq!(spec.models[0].id, "sonnet");
            assert_eq!(spec.models[0].capabilities, vec!["chat", "tools", "vision"]);
            let s1 = spec.system_one.as_ref().expect("system_one present");
            assert_eq!(s1.fallback, "sonnet");
            assert_eq!(s1.student.as_deref(), Some("data/student_model.json"));
            assert!(spec.image.is_none());
            assert_eq!(spec.apis.len(), 1);
            assert_eq!(spec.apis[0].name, "fs");
            assert_eq!(spec.apis[0].api_type, ApiType::Mcp);
            assert_eq!(
                spec.apis[0]
                    .command
                    .iter()
                    .map(|t| t.display())
                    .collect::<Vec<_>>(),
                vec![
                    "npx",
                    "-y",
                    "@modelcontextprotocol/server-filesystem",
                    "./work"
                ]
            );
            assert_eq!(spec.harnesses.len(), 2);
            let commander = spec.harness("commander").expect("commander harness");
            assert_eq!(commander.kind, "h1");
            assert_eq!(commander.role, "commander");
            assert_eq!(commander.parent, None);
            assert_eq!(commander.model, ModelRef::SystemOne);
            assert_eq!(commander.tools, vec!["fs"]);
            assert_eq!(
                commander
                    .open
                    .command
                    .iter()
                    .map(|t| t.display())
                    .collect::<Vec<_>>(),
                vec!["pi", "--no-session"]
            );
            assert_eq!(commander.open.cols, Some(140));
            assert_eq!(commander.open.rows, Some(40));
            let builder = spec.harness("builder").expect("builder harness");
            assert_eq!(builder.role, "builder");
            assert_eq!(builder.parent.as_deref(), Some("commander"));
            assert_eq!(builder.model, ModelRef::SystemOne);
            assert_eq!(builder.tools, vec!["fs"]);
            assert_eq!(
                builder.open.cwd.as_ref().map(|t| t.display()).as_deref(),
                Some("./work")
            );
            assert_eq!(spec.teams.len(), 1);
            assert_eq!(spec.teams[0].name, "default");
            assert_eq!(spec.teams[0].root, "commander");
            assert_eq!(spec.teams[0].members, vec!["builder"]);
            assert!(spec.teams[0].graph);
            assert!(spec.workflows.is_empty());
            assert!(spec.outputs.is_empty());
        }
    }

    fn err_diags(src: &str) -> crate::diag::Diagnostics {
        load_str("x.bp", src, &no_overrides()).unwrap_err()
    }

    #[test]
    fn negative_and_missing_file_errors() {
        // was: negative_unknown_block_kind
        {
            let d = err_diags("battleplan 1\nbogus \"x\" {\n}\n");
            assert!(
                d.0.iter().any(|x| x.summary == "Unknown block kind"),
                "{d:?}"
            );
        }
        // was: load_file_missing_file_names_the_path
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("nope.bp");
            let err = load_file(&path, &no_overrides()).unwrap_err();
            assert!(err.to_string().contains("nope.bp"), "error: {err}");
        }
    }

    const POOLED: &str = r#"battleplan 1
provider "p" { type = "anthropic" }
model "m" { provider = "p" id = "claude-haiku-5-5" capabilities = ["chat"] }
prototype "w" {
  kind = "h1"
  role = "worker"
  model = "m"
  open { command = ["pi"] detached = true }
}
harness "boss" { kind = "h1" role = "commander" model = "m" open { command = ["sh"] } }
pool "workers" { prototype = "w" parent = "boss" min = 2 max = 4 }
decision "ask" { pool = "workers" model = "m" input = { brief = "string" } }
harness "scout" { prototype = "w" can_ask = ["ask"] open { title = "scout" } }
team "t" { root = "boss" }
"#;

    #[test]
    fn prototype_expansion_and_merging() {
        // was: pool_expands_into_team_members_from_the_prototype
        {
            let spec = load_str("p.bp", POOLED, &no_overrides()).expect("loads");
            let w2 = spec.harness("workers-2").expect("member 2");
            assert_eq!(w2.parent.as_deref(), Some("boss"));
            assert_eq!(w2.role, "worker");
            assert_eq!(
                spec.team("t").unwrap().members,
                vec!["workers-1", "workers-2"]
            );
            assert_eq!(spec.pools[0].max, Some(4));
        }
        // was: harness_open_merges_with_prototype_open
        {
            let spec = load_str("p.bp", POOLED, &no_overrides()).expect("loads");
            let open = &spec.harness("scout").unwrap().open;
            assert_eq!(open.command.len(), 1);
            assert!(open.detached);
            assert!(open.title.is_some());
            assert_eq!(spec.asks, vec![("scout".to_string(), "ask".to_string())]);
        }
    }

    #[test]
    fn defaults_reference_resolves_with_vars_folded_in() {
        let src = "battleplan 1\nvariable \"lab\" { type = \"string\" default = \"/x\" }\ndefaults { status_dir = \"${var.lab}/status\" }\nprovider \"p\" { type = \"anthropic\" }\nmodel \"m\" { provider = \"p\" id = \"i\" capabilities = [\"chat\"] }\nharness \"h\" { kind = \"h1\" role = \"r\" model = \"m\" open { command = [\"tail\", \"${defaults.status_dir}/a.log\"] } }\nteam \"t\" { root = \"h\" }\n";
        let spec = load_str("d.bp", src, &no_overrides()).expect("loads");
        let arg = &spec.harness("h").unwrap().open.command[1];
        assert!(format!("{arg:?}").contains("/x/status/a.log"));
        let bad = src.replace("defaults.status_dir", "defaults.nope");
        assert!(load_str("d.bp", &bad, &no_overrides()).is_err());
    }

    #[test]
    fn service_full_fields_and_defaults() {
        let src = "battleplan 1\nservice \"api\" {\n command = [\"python3\", \"-m\", \"http.server\"]\n cwd = \"/srv/api\"\n env = { PORT = \"8080\", MODE = \"dev\" }\n singleton = true\n restart = \"on-failure\"\n max_restarts = 3\n backoff_ms = 500\n health = \"http://127.0.0.1:8080/health\"\n health_interval_ms = 5000\n}\nservice \"db\" { command = \"postgres\" }\n";
        let spec = load_str("s.bp", src, &no_overrides()).expect("services load");
        assert_eq!(spec.services.len(), 2);
        let api = &spec.services[0];
        assert_eq!(api.name, "api");
        assert_eq!(api.command, vec!["python3", "-m", "http.server"]);
        assert_eq!(api.cwd.as_deref(), Some("/srv/api"));
        assert_eq!(
            api.env,
            vec![
                ("PORT".to_string(), "8080".to_string()),
                ("MODE".to_string(), "dev".to_string())
            ]
        );
        assert!(api.singleton);
        assert_eq!(api.restart, "on-failure");
        assert_eq!(api.max_restarts, Some(3));
        assert_eq!(api.backoff_ms, Some(500));
        assert_eq!(api.health.as_deref(), Some("http://127.0.0.1:8080/health"));
        assert_eq!(api.health_interval_ms, Some(5000));
        let db = &spec.services[1];
        assert_eq!(db.name, "db");
        assert_eq!(db.command, vec!["postgres"]);
        assert_eq!(db.cwd, None);
        assert!(db.env.is_empty());
        assert!(!db.singleton);
        assert_eq!(db.restart, "never");
        assert_eq!(db.max_restarts, None);
        assert_eq!(db.backoff_ms, None);
        assert_eq!(db.health, None);
        assert_eq!(db.health_interval_ms, None);
    }

    #[test]
    fn upgrade_is_alias_of_service() {
        let src = "battleplan 1\nupgrade \"techlab\" { command = \"postgres\" singleton = true }\nservice \"db\" { command = \"postgres\" }\n";
        let spec = load_str("u.bp", src, &no_overrides()).expect("upgrade alias loads");
        assert_eq!(spec.services.len(), 2);
        assert_eq!(spec.services[0].name, "techlab");
        assert_eq!(spec.services[0].command, vec!["postgres"]);
        assert!(spec.services[0].singleton);
        assert_eq!(spec.services[1].name, "db");
        let bad = "battleplan 1\nupgrade { command = \"postgres\" }\n";
        assert!(load_str("u.bp", bad, &no_overrides()).is_err());
    }
}
