//! Suite 4: `.bp` parsing and the production build.

use h1::env::Vars;
use h1::plan::{Input, Plan, build};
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
fn a_broken_plan_reports_everything_and_builds_nothing() {
    let problems = built(
        r#"
        house "c" { run = ["sh", "-c", "claude"] }
        production "a" { run = ["sleep"] after = ["b"] }
        production "b" { run = ["no-such-h1-program"] after = ["a"] retsart = 2 }
        production "u" { houses = ["ghost"] units = 0 queue = 0 }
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
        "`queue` must be",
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

#[test]
fn a_secret_reaches_only_what_lists_it() {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("grants");
    std::fs::create_dir_all(&dir).unwrap();
    let process = Vars::from([
        ("PATH".into(), "/usr/bin:/bin".into()),
        ("DEMO_TOKEN".into(), "made-up-one".into()),
        ("OTHER_KEY".into(), "made-up-two".into()),
    ]);
    let build = |bp: &str| {
        build(Input {
            file: &dir.join("t.bp"),
            text: bp,
            scope: &dir,
            process: &process,
            vars: &Vars::new(),
            probe: false,
        })
        .map(|(plan, _)| plan)
    };
    let plan = build(
        r#"
        house "h" { run = ["cat"] secrets = ["DEMO_TOKEN"] }
        production "web" { run = ["sleep", "1"] }
        "#,
    )
    .unwrap();
    assert!(!plan.env.contains_key("DEMO_TOKEN") && !plan.env.contains_key("OTHER_KEY"));
    assert_eq!(plan.granted.keys().collect::<Vec<_>>(), ["DEMO_TOKEN"]);
    assert_eq!(plan.withheld, ["OTHER_KEY"]);
    let house = plan.env_for(&plan.houses[0].secrets);
    assert_eq!(house["DEMO_TOKEN"], "made-up-one");
    assert!(
        !plan
            .env_for(&plan.productions[0].secrets)
            .contains_key("DEMO_TOKEN")
    );

    let problems = build(
        r#"
        house "a" { acp = ["cat"] }
        mcp "m" { run = ["cat"] secrets = ["PATH"] }
        production "web" { run = ["echo", "${env.OTHER_KEY}"] }
        production "u" { houses = ["a"] brief = "job" secrets = ["DEMO_TOKEN"] }
        "#,
    )
    .unwrap_err();
    for want in [
        "line 3: mcp \"m\": `PATH` is not a secret variable",
        "line 4: ${env.OTHER_KEY} is a secret",
        "share one process",
    ] {
        assert!(problems.iter().any(|p| p.contains(want)), "{problems:?}");
    }
    assert!(
        !problems.iter().any(|p| p.contains("made-up")),
        "{problems:?}"
    );
}
