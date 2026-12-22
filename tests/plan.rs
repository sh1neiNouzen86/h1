//! Suite 4: `.bp` parsing and the production build.

use h1::bp::{self, Value};
use h1::env::Vars;
use h1::plan::{Input, Kind, Plan, build};
use std::path::PathBuf;

fn built(bp: &str, vars: &[(&str, &str)]) -> Result<Plan, Vec<String>> {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("plan");
    std::fs::create_dir_all(&dir).unwrap();
    let process = Vars::from([("PATH".into(), "/usr/bin:/bin".into())]);
    let vars = vars
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    build(Input {
        file: &dir.join("t.bp"),
        text: bp,
        scope: &dir,
        process: &process,
        vars: &vars,
        probe: false,
    })
    .map(|(plan, _)| plan)
}

#[test]
fn parses_values_and_reports_the_line() {
    let blocks = bp::parse(
        "battleplan 1 # header\nx \"n\" { a = [1, 2,] // c\n b = { k = `raw\nline` \"q k\" = [{ z = true }] } }",
    )
    .unwrap();
    assert_eq!(blocks[0].name.as_deref(), Some("n"));
    assert_eq!(
        blocks[0].attrs[0].value,
        Value::List(vec![Value::Num(1), Value::Num(2)])
    );
    let Value::Map(map) = &blocks[0].attrs[1].value else {
        panic!("not a map")
    };
    assert_eq!(map[0], ("k".into(), Value::Str("raw\nline".into())));

    assert_eq!(bp::parse("x {\n a = 1\n a = 2 }").unwrap_err().line, 3);
    assert_eq!(bp::parse("x {\n a = \"open").unwrap_err().line, 2);
    let deep = format!("x {{ a = {} }}", "[".repeat(100_000));
    assert!(bp::parse(&deep).unwrap_err().message.contains("deep"));
}

#[test]
fn builds_services_first_in_dependency_order() {
    let plan = built(
        r#"
        battleplan 1
        variable "n" { default = "2" }
        house "h" { run = ["cat"] slots = 2 }
        production "workers" {
          houses = ["h"]
          units = 3
          brief = "job ${var.n} in ${scope}, unit ${unit}"
          done = "file:out-${index}"
          stall = "2m"
          after = ["web"]
        }
        production "web" { run = ["sleep", "1"] after = ["db"] health = "tcp:80" }
        production "db" { run = ["sleep", "1"] }
        "#,
        &[("n", "7")],
    )
    .unwrap();
    let names: Vec<&str> = plan.productions.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["db", "web", "workers"]);
    assert_eq!(
        plan.houses[0].run[0], "/usr/bin/cat",
        "programs are resolved"
    );
    let Kind::Agent(a) = &plan.productions[2].kind else {
        panic!("not agents")
    };
    assert_eq!(a.stall_s, 120);
    assert!(a.brief.starts_with("job 7 in /") && a.brief.ends_with("unit ${unit}"));
}

#[test]
fn a_broken_plan_reports_everything_and_builds_nothing() {
    let problems = built(
        r#"
        house "c" { run = ["sh", "-c", "claude"] }
        production "a" { run = ["sleep"] after = ["b"] }
        production "b" { run = ["no-such-h1-program"] after = ["a"] retsart = 2 }
        production "u" { houses = ["ghost"] units = 0 }
        production "x" { brief = "neither" }
        "#,
        &[],
    )
    .unwrap_err()
    .join("\n");
    for want in [
        "`claude` is denied",
        "circle",
        "no program `no-such-h1-program`",
        "has no `retsart`",
        "no house \"ghost\"",
        "need a `brief`",
        "`units` must be",
        "not both",
    ] {
        assert!(problems.contains(want), "missing {want:?} in:\n{problems}");
    }
    let denied = built(
        r#"house "m" { run = ["cat", "--model", "claude-haiku"] }"#,
        &[],
    );
    assert!(denied.is_err(), "a Claude model got through");
}
