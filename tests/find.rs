#![cfg(feature = "recall")]

//! `h1 find` from inside a unit: only when the plan opens it to units.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

/// An embedder that gives every text the same vector.
fn embedder() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/embed", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let (mut buf, mut chunk) = (Vec::new(), [0u8; 4096]);
            let body = loop {
                let n = stream.read(&mut chunk).unwrap_or(0);
                if n == 0 {
                    break None;
                }
                buf.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&buf);
                let Some((head, body)) = text.split_once("\r\n\r\n") else {
                    continue;
                };
                let len = head
                    .to_lowercase()
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:").map(str::to_owned))
                    .and_then(|v| v.trim().parse::<usize>().ok())
                    .unwrap_or(0);
                if body.len() >= len {
                    break Some(body.to_owned());
                }
            };
            let count = body
                .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).ok())
                .and_then(|v| v["input"].as_array().map(Vec::len))
                .unwrap_or(0);
            let data: Vec<_> = (0..count)
                .map(|i| serde_json::json!({"index": i, "embedding": [1.0, 0.0]}))
                .collect();
            let reply = serde_json::json!({ "data": data }).to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
        }
    });
    url
}

/// Run one unit that searches, and return what it saw and its brief.
fn searched(name: &str, extra: &str) -> (String, String) {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bp = format!(
        r#"embedder {{ url = "{}" model = "fake" dim = 2 {extra} }}
        house "h" {{ run = ["sh", "-c", "printf '%s' \"$1\" > brief; h1 find anything > found 2>&1; h1 done; sleep 60", "x"] }}
        production "w" {{ houses = ["h"] brief = "x" }}"#,
        embedder()
    );
    std::fs::write(dir.join("t.bp"), bp).unwrap();
    let h1 = |args: &[&str]| {
        let out = Command::new(env!("CARGO_BIN_EXE_h1"))
            .args(args)
            .current_dir(&dir)
            .env("H1_HOME", dir.join("home"))
            .env("H1_SCOPE", &dir)
            .env_remove("H1_UNIT")
            .env_remove("H1_UNIT_TOKEN")
            .env_remove("H1_UNIT_URL")
            .env("H1_MIN_FREE_MB", "0")
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    };
    let up = h1(&["up", "t.bp"]);
    let end = Instant::now() + Duration::from_secs(30);
    while !h1(&["status"])
        .lines()
        .any(|l| l.starts_with("w-1") && l.contains(" done "))
    {
        assert!(
            Instant::now() < end,
            "never done\n{up}\n{}",
            h1(&["status"])
        );
        std::thread::sleep(Duration::from_millis(200));
    }
    let found = std::fs::read_to_string(dir.join("found")).unwrap();
    let brief = std::fs::read_to_string(dir.join("brief")).unwrap();
    h1(&["down"]);
    (found, brief)
}

#[test]
fn a_unit_may_search_only_when_the_plan_says_so() {
    let (found, brief) = searched("find-closed", "");
    assert!(found.contains("not allowed from a unit"), "{found}");
    assert!(!brief.contains("h1 find"), "{brief}");

    let (found, brief) = searched("find-open", "units = true");
    assert!(found.contains("nothing found"), "{found}");
    assert!(brief.contains("`h1 find WORDS...`"), "{brief}");
}
