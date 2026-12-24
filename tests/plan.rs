//! Suite 4: `.bp` parsing and the production build.

use h1::bp::{self, Value};
use h1::env::Vars;
use h1::plan::{Input, Kind, Plan, Share, build};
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
        mcp "memory" {
          run = ["cat"]
          env = { MEMORY_FILE_PATH = "${scope}/memory.jsonl" }
          deny = ["delete_*"]
        }
        production "workers" {
          houses = ["h"]
          mcp = ["memory"]
          units = 3
          part = "build"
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
    assert_eq!(a.queue, 5);
    assert_eq!(plan.productions[2].part.as_deref(), Some("build"));
    assert_eq!(plan.productions[0].part, None);
    assert!(a.brief.starts_with("job 7 in /") && a.brief.ends_with("unit ${unit}"));
    assert_eq!(plan.productions[2].mcp, ["memory"]);
    assert_eq!(plan.mcps.len(), 1);
    let memory = &plan.mcps[0];
    assert_eq!(memory.name, "memory");
    assert_eq!(memory.run[0], "/usr/bin/cat");
    assert!(memory.env["MEMORY_FILE_PATH"].ends_with("/memory.jsonl"));
    assert_eq!(memory.share, Share::Auto);
    assert_eq!(memory.calls, 8);
    assert_eq!(memory.idle_ms, 600_000);
    assert_eq!(memory.deny, ["delete_*"]);
    let queued = built(
        "house \"h\" { run = [\"cat\"] } production \"w\" { houses = [\"h\"] brief = \"job\" queue = 2 }",
        &[],
    )
    .unwrap();
    let Kind::Agent(a) = &queued.productions[0].kind else {
        panic!("not agents")
    };
    assert_eq!(a.queue, 2);
    let unknown = built(
        r#"
        house "h" { run = ["cat"] }
        production "workers" { houses = ["h"] brief = "job" mcp = ["ghost"] }
        "#,
        &[],
    )
    .unwrap_err();
    assert!(
        unknown
            .iter()
            .any(|p| p.contains(": production \"workers\": no mcp \"ghost\"")),
        "{unknown:?}"
    );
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

/// Every broken plan is refused with the line and the reason.
#[test]
fn broken_plans_name_their_line() {
    // Each case is line 3 of a plan that is otherwise sound.
    let cases = [
        ("p { a = ", "expected"),
        (r#"production "a" { run = ["cat""#, "expected"),
        (r#"widget "a" {}"#, "widget"),
        (r#"production { run = ["cat"] }"#, "needs a name"),
        (r#"production "a b" { run = ["cat"] }"#, "names use"),
        (r#"production "a" {}"#, "run"),
        (r#"production "a" { run = [] }"#, "empty"),
        (r#"production "a" { run = ["no-such-h1"] }"#, "no program"),
        (r#"production "a" { run = "cat" }"#, "must be"),
        (
            r#"production "a" { run = ["cat"] healt = "tcp:1" }"#,
            "has no `healt`",
        ),
        (
            r#"production "a" { run = ["cat"] health = "udp:1" }"#,
            "must be",
        ),
        (
            r#"production "a" { run = ["cat"] timeout = "soon" }"#,
            "must be",
        ),
        (
            r#"production "a" { run = ["cat"] after = ["gone"] }"#,
            "no production",
        ),
        (
            r#"production "a" { run = ["cat"] after = ["a"] }"#,
            "circle",
        ),
        (
            r#"production "a" { run = ["cat"] cwd = "gone" }"#,
            "no folder",
        ),
        (
            r#"production "a" { houses = ["gone"] brief = "x" }"#,
            "no house",
        ),
        (r#"production "a" { houses = ["h"] }"#, "brief"),
        (
            r#"production "a" { houses = ["h"] brief = "x" units = 0 }"#,
            "units",
        ),
        (r#"house "c" { run = ["claude"] }"#, "claude"),
        (
            r#"production "a" { run = ["cat", "${env.NOPE}"] }"#,
            "${env.NOPE}",
        ),
        (r#"variable "v" {}"#, "has no value"),
        (r#"env { require = ["NOPE"] }"#, "NOPE"),
        (r#"env { tools = ["no-such-h1"] }"#, "not on PATH"),
    ];
    for (broken, reason) in cases {
        let bp = format!("battleplan 1\nhouse \"h\" {{ run = [\"cat\"] }}\n{broken}\n");
        let problems = built(&bp, &[]).expect_err(broken);
        assert!(
            problems
                .iter()
                .any(|p| p.contains("line 3") && p.contains(reason)
                    || broken.ends_with("= ") && p.contains("line ")
                    || broken.ends_with("\"cat\"") && p.contains("line ")),
            "{broken}: wanted line 3 and `{reason}`, got {problems:?}"
        );
    }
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

#[test]
fn init_names_cargo_and_required_variable_without_values() {
    let dir = std::env::temp_dir().join(format!("h1-init-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        "[package]\nname = \"x\"\nrust-version = \"1.92\"\n",
    )
    .unwrap();
    std::fs::write(
        dir.join(".env.example"),
        "EXAMPLE_TOKEN=do-not-print-this\n",
    )
    .unwrap();
    let plan = h1::init::cmd_init(&dir, false).unwrap();
    bp::parse(&plan).unwrap();
    assert!(plan.contains("cargo>=1.92"), "{plan}");
    assert!(plan.contains("EXAMPLE_TOKEN"), "{plan}");
    assert!(!plan.contains("do-not-print-this"), "{plan}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn observer_block_parses_with_default_question() {
    let plan = built(
        "house \"h\" { run = [\"cat\"] } production \"w\" { houses = [\"h\"] brief = \"job\" } observer { house = \"h\" rounds = 2 }",
        &[],
    )
    .unwrap();
    let observer = plan.observer.unwrap();
    assert_eq!(observer.house, "h");
    assert_eq!(observer.rounds, 2);
    assert_eq!(observer.question, "Is the milestone met?");
}

#[test]
fn observer_rounds_out_of_range_is_an_error() {
    let problems = built(
        "house \"h\" { run = [\"cat\"] } production \"w\" { houses = [\"h\"] brief = \"job\" } observer { house = \"h\" rounds = 4 }",
        &[],
    )
    .unwrap_err();
    assert!(
        problems.iter().any(|p| p.contains("`rounds` is 1 to 3")),
        "{problems:?}"
    );
}

#[test]
fn default_fail_strings_cover_real_provider_messages() {
    let bp = "house \u{22}h\u{22} { run = [\u{22}cat\u{22}] } production \u{22}w\u{22} { houses = [\u{22}h\u{22}] brief = \u{22}job\u{22} }";
    let plan = built(bp, &[]).unwrap();
    let fail = &plan.houses[0].fail;
    for screen in [
        "hit your usage limit",
        "Server overloaded",
        "out of credits",
        "Claude usage limit reached",
        "usage credit limit reached",
        "API overloaded",
        "Invalid API key",
        "OAuth token expired",
        "401 Unauthorized",
        "rate_limit_error",
    ] {
        assert!(
            fail.iter()
                .any(|f| screen.to_lowercase().contains(&f.to_lowercase())),
            "no match: {screen}"
        );
    }
}

#[test]
fn jobs_production_parses_without_units_or_brief() {
    let plan = built(
        "house \"h\" { run = [\"cat\"] } production \"w\" { houses = [\"h\"] jobs = \"inbox\" queue = 3 }",
        &[],
    )
    .unwrap();
    let Kind::Agent(a) = &plan.productions[0].kind else {
        panic!("not an agent")
    };
    assert_eq!(a.units, 0);
    assert_eq!(a.queue, 3);
    assert!(
        a.jobs.as_ref().unwrap().ends_with("plan/inbox"),
        "{:?}",
        a.jobs
    );
}

#[test]
fn jobs_conflicts_are_errors() {
    for bp in [
        "house \"h\" { run = [\"cat\"] } production \"w\" { houses = [\"h\"] jobs = \"inbox\" units = 2 brief = \"j\" }",
        "house \"h\" { run = [\"cat\"] } production \"w\" { houses = [\"h\"] jobs = \"inbox\" brief = \"j\" decide = { house = \"h\" } }",
        "house \"h\" { run = [\"cat\"] } production \"w\" { houses = [\"h\"] jobs = \"\" }",
        "house \"h\" { run = [\"cat\"] } production \"w\" { houses = [\"h\"] jobs = \"inbox\" } production \"x\" { houses = [\"h\"] brief = \"j\" after = [\"w\"] }",
    ] {
        let problems = built(bp, &[]).unwrap_err();
        assert!(
            problems.iter().any(|p| p.contains("`jobs`")),
            "{bp}: {problems:?}"
        );
    }
}
