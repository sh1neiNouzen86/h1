use h1::tally::{count_states, dir_bytes, parse_ps, render, report, tree_totals};

#[test]
fn daemon_trees_are_summed_and_others_left_out() {
    let procs = parse_ps(
        " 10 1 102400 5.0\n 11 10 51200 2.5\n 12 11 51200 2.5\n 20 1 999999 99.0\n junk line\n",
    );
    let (daemons, mem, cpu) = tree_totals(&procs, &[10, 77]);
    assert_eq!(daemons, 1);
    assert_eq!(mem, 200.0);
    assert_eq!(cpu, 10.0);
}

#[test]
fn states_are_counted_and_rendered() {
    let jobs = count_states(["running", "done", "running"]);
    let text = render(&jobs, 200.4, 10.2, 1, 1 << 30, Some(2 << 30), Some(3 << 30));
    assert_eq!(
        text,
        "H1 count\njobs: 1 done, 2 running\nH1 and its agents: 200 MB memory, 10% of one core, 1 daemons\ndisk: H1 state 1.0 GB, shared build folder 2.0 GB, free 3.0 GB\n"
    );
}

#[test]
fn an_empty_home_tallies_as_none() {
    let home = std::env::temp_dir().join(format!("h1-tally-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&home);
    std::fs::create_dir_all(home.join("scopes")).unwrap();
    std::fs::write(home.join("a"), vec![0u8; 10]).unwrap();
    std::fs::write(home.join("scopes/b"), vec![0u8; 5]).unwrap();
    assert!(dir_bytes(&home) >= 15);
    let text = report(&home);
    assert!(text.contains("jobs: none"), "{text}");
    assert!(text.contains("0 daemons"), "{text}");
    assert!(!text.contains("-0"), "{text}");
    assert!(text.contains("disk: H1 state"), "{text}");
    let _ = std::fs::remove_dir_all(&home);
}
