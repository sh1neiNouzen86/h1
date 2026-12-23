//! What is left of each service's limits. One tracker process per H1 home owns
//! the numbers and commands talk to it over a local socket. Nothing is worked
//! out from money, nothing signs up anywhere, and unknown stays unknown.

use crate::env;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The largest request the tracker reads.
pub const MAX_REQUEST: u64 = 64 * 1024;
const MAX_RECORDS: usize = 500;
const MAX_TEXT: usize = 200;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Record {
    pub service: String,
    #[serde(default)]
    pub account: String,
    pub measure: String,
    #[serde(default)]
    pub used: Option<u64>,
    #[serde(default)]
    pub limit: Option<u64>,
    /// Seconds since 1970.
    #[serde(default)]
    pub resets_at: Option<u64>,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub seen_at: u64,
}

impl Record {
    /// The record as of `now`: after a reset the old count says nothing.
    pub fn at(mut self, now: u64) -> Record {
        if self.resets_at.is_some_and(|reset| reset <= now) {
            self.used = None;
            self.resets_at = None;
        }
        self
    }

    pub fn ratio(&self) -> Option<f64> {
        match (self.used, self.limit) {
            (Some(used), Some(limit)) if limit > 0 => Some(used as f64 / limit as f64),
            _ => None,
        }
    }
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Seconds since 1970 of an ISO 8601 time such as `2026-12-23T11:49:49Z`.
pub fn seconds(iso: &str) -> Option<u64> {
    let (date, time) = iso.trim().split_once('T')?;
    let mut parts = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (year, month, day) = (parts.next()??, parts.next()??, parts.next()??);
    let (time, offset) = match time.strip_suffix('Z') {
        Some(time) => (time, 0),
        None => {
            let (time, zone) = time.split_at(time.rfind(['+', '-'])?);
            let (hours, minutes) = zone.get(1..)?.split_once(':')?;
            let east =
                hours.parse::<u8>().ok()? as i64 * 3600 + minutes.parse::<u8>().ok()? as i64 * 60;
            (time, if zone.starts_with('-') { -east } else { east })
        }
    };
    let mut parts = time.splitn(3, ':');
    let hour = parts.next()?.parse::<u8>().ok()? as i64;
    let minute = parts.next()?.parse::<u8>().ok()? as i64;
    let second = parts.next()?.split('.').next()?.parse::<u8>().ok()? as i64;
    if !(1970..=9999).contains(&year) || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    // Days since 1970 with the year starting in March (Howard Hinnant).
    let year = if month <= 2 { year - 1 } else { year };
    let in_era = year % 400;
    let in_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let days = year / 400 * 146_097 + in_era * 365 + in_era / 4 - in_era / 100 + in_year - 719_468;
    u64::try_from(days * 86_400 + hour * 3600 + minute * 60 + second - offset).ok()
}

/// One record as `h1 usage report` takes it. `resets_at` may also be ISO 8601.
pub fn parse_report(mut value: Value, now: u64) -> Result<Record, String> {
    if let Some(text) = value["resets_at"].as_str() {
        let at = seconds(text).ok_or("resets_at is not an ISO 8601 time")?;
        value["resets_at"] = json!(at);
    }
    let mut record: Record = serde_json::from_value(value).map_err(|e| e.to_string())?;
    let texts = [
        &record.service,
        &record.account,
        &record.measure,
        &record.source,
    ];
    if record.service.is_empty() || record.measure.is_empty() {
        return Err("a record needs a service and a measure".into());
    }
    if texts.iter().any(|t| t.len() > MAX_TEXT) {
        return Err(format!("names are at most {MAX_TEXT} bytes"));
    }
    if record.source.is_empty() {
        record.source = "report".into();
    }
    record.seen_at = now;
    Ok(record)
}

/// `agy usage`: group, measure, percent left and reset time, tab separated.
/// A line that can't be read is skipped.
pub fn parse_agy(text: &str, now: u64) -> Vec<Record> {
    text.lines()
        .filter_map(|line| {
            let mut fields = line.split('\t');
            let (group, measure, left) = (fields.next()?, fields.next()?, fields.next()?);
            let left = left.trim().strip_suffix('%')?.parse::<f64>().ok()?;
            if !(0.0..=100.0).contains(&left) {
                return None;
            }
            Some(Record {
                service: group.to_owned(),
                account: "antigravity".into(),
                measure: measure.trim_end_matches(" Remaining").to_owned(),
                used: Some(100 - left.round() as u64),
                limit: Some(100),
                resets_at: fields.next().and_then(seconds),
                source: "agy usage".into(),
                seen_at: now,
            })
        })
        .collect()
}

/// `gh api rate_limit`, the official count of what GitHub still allows.
fn parse_gh(text: &str, now: u64) -> Vec<Record> {
    let value: Value = serde_json::from_str(text).unwrap_or_default();
    ["core", "graphql", "search", "code_search"]
        .iter()
        .filter_map(|name| {
            let one = &value["resources"][name];
            Some(Record {
                service: "github".into(),
                account: "gh".into(),
                measure: format!("{name} requests"),
                used: Some(one["used"].as_u64()?),
                limit: Some(one["limit"].as_u64()?),
                resets_at: one["reset"].as_u64(),
                source: "gh api rate_limit".into(),
                seen_at: now,
            })
        })
        .collect()
}

type Parse = fn(&str, u64) -> Vec<Record>;

/// Program, arguments, seconds between asks, and how to read the answer.
const SOURCES: [(&str, &[&str], u64, Parse); 2] = [
    ("gh", &["api", "rate_limit"], 60, parse_gh),
    ("agy", &["usage"], 300, parse_agy),
];

#[derive(Default, Serialize, Deserialize)]
struct Book {
    records: Vec<Record>,
    /// When each source was last asked, so a restart does not ask again.
    polled: BTreeMap<String, u64>,
}

impl Book {
    fn put(&mut self, record: Record) -> Result<(), String> {
        let at = self.records.iter().position(|r| {
            r.service == record.service
                && r.account == record.account
                && r.measure == record.measure
        });
        match at {
            Some(at) => self.records[at] = record,
            None if self.records.len() < MAX_RECORDS => self.records.push(record),
            None => return Err(format!("the tracker holds {MAX_RECORDS} records at most")),
        }
        Ok(())
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

struct Tracker {
    book: Mutex<Book>,
    /// Held while asking, so callers wait for one answer instead of asking too.
    asking: Mutex<()>,
    saved: PathBuf,
    socket: PathBuf,
    /// Requests being answered now, and when the last one ended.
    seen: Mutex<(usize, Instant)>,
}

impl Tracker {
    fn save(&self, book: &Book) -> Result<(), String> {
        let new = self.saved.with_extension("new");
        let text = serde_json::to_vec(book).map_err(|e| e.to_string())?;
        fs::write(&new, text)
            .and_then(|()| fs::rename(&new, &self.saved))
            .map_err(|e| format!("{}: {e}", self.saved.display()))
    }

    fn ask_sources(&self) {
        let _one = lock(&self.asking);
        let vars: env::Vars = std::env::vars().collect();
        let path = vars.get("PATH").cloned().unwrap_or_default();
        for (program, args, every, parse) in SOURCES {
            let asked = now();
            {
                let mut book = lock(&self.book);
                if book
                    .polled
                    .get(program)
                    .is_some_and(|at| asked < at + every)
                {
                    continue;
                }
                book.polled.insert(program.into(), asked);
                let _ = self.save(&book);
            }
            let Some(said) = env::which(program, &path)
                .and_then(|p| env::capture(&p, args, &vars, Duration::from_secs(20)))
            else {
                continue;
            };
            let mut book = lock(&self.book);
            for record in parse(&said, asked) {
                let _ = book.put(record);
            }
            let _ = self.save(&book);
        }
    }

    fn handle(&self, request: &[u8]) -> Result<Value, String> {
        let mut request: Value =
            serde_json::from_slice(request).map_err(|e| format!("bad request: {e}"))?;
        match request["op"].as_str() {
            Some("list") => {
                self.ask_sources();
                let now = now();
                let mut records: Vec<Record> = lock(&self.book)
                    .records
                    .iter()
                    .map(|r| r.clone().at(now))
                    .collect();
                records.sort_by(|a, b| {
                    (&a.service, &a.account, &a.measure).cmp(&(&b.service, &b.account, &b.measure))
                });
                Ok(json!({ "records": records }))
            }
            Some("report") => {
                let record = parse_report(request["record"].take(), now())?;
                let mut book = lock(&self.book);
                book.put(record)?;
                self.save(&book)?;
                Ok(json!({}))
            }
            Some("stop") => Ok(json!({ "stopping": true })),
            _ => Err("unknown request".into()),
        }
    }

    fn answer(&self, mut stream: UnixStream) {
        let limit = Some(Duration::from_secs(5));
        if stream.set_read_timeout(limit).is_err() || stream.set_write_timeout(limit).is_err() {
            return;
        }
        let mut line = Vec::new();
        let mut reader = BufReader::new((&stream).take(MAX_REQUEST + 1));
        if reader.read_until(b'\n', &mut line).is_err() {
            return;
        }
        let reply = if line.len() as u64 > MAX_REQUEST {
            Err("the request is too large".into())
        } else {
            self.handle(&line)
        };
        let reply = reply.unwrap_or_else(|e| json!({ "error": e }));
        let _ = writeln!(stream, "{reply}");
        if reply["stopping"] == true {
            let _ = fs::remove_file(&self.socket);
            std::process::exit(0);
        }
    }
}

fn lock_file(home: &Path) -> Result<File, String> {
    fs::create_dir_all(home)
        .and_then(|()| {
            File::options()
                .create(true)
                .truncate(false)
                .write(true)
                .open(home.join("tracker.lock"))
        })
        .map_err(|e| format!("{}: {e}", home.display()))
}

/// Serve this home's numbers until told to stop. Returns at once if another
/// tracker already does.
pub fn serve(home: &Path) -> Result<(), String> {
    let held = lock_file(home)?;
    if held.try_lock().is_err() {
        return Ok(());
    }
    let socket = home.join("tracker.sock");
    // Only the holder of the lock may clear away what a dead tracker left.
    let _ = fs::remove_file(&socket);
    let failed = |e| format!("{}: {e}", socket.display());
    let listener = UnixListener::bind(&socket).map_err(failed)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o600)).map_err(failed)?;
    let saved = home.join("tracker.json");
    let book = match fs::read(&saved) {
        Ok(text) => serde_json::from_slice(&text).unwrap_or_else(|_| {
            // Keep what can't be read, for a person to look at.
            let _ = fs::rename(&saved, saved.with_extension("bad"));
            Book::default()
        }),
        Err(_) => Book::default(),
    };
    let tracker = Arc::new(Tracker {
        book: Mutex::new(book),
        asking: Mutex::new(()),
        saved,
        socket: socket.clone(),
        seen: Mutex::new((0, Instant::now())),
    });
    if let Some(limit) = crate::scope::idle_limit() {
        let tracker = tracker.clone();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let seen = lock(&tracker.seen);
                if seen.0 == 0 && seen.1.elapsed() >= limit {
                    // Gone from the path first: the next command starts another.
                    let _ = fs::remove_file(&tracker.socket);
                    std::process::exit(0);
                }
            }
        });
    }
    for stream in listener.incoming().flatten() {
        lock(&tracker.seen).0 += 1;
        let tracker = tracker.clone();
        std::thread::spawn(move || {
            tracker.answer(stream);
            let mut seen = lock(&tracker.seen);
            *seen = (seen.0 - 1, Instant::now());
        });
    }
    Ok(())
}

fn exchange(mut stream: UnixStream, request: &Value) -> Result<Value, String> {
    let failed = |e: std::io::Error| format!("tracker: {e}");
    stream
        .set_read_timeout(Some(Duration::from_secs(60)))
        .map_err(failed)?;
    // A refused request may be answered before it is all written.
    let sent = writeln!(stream, "{request}");
    let mut line = String::new();
    BufReader::new(&stream)
        .read_line(&mut line)
        .map_err(failed)?;
    if line.is_empty() {
        sent.map_err(failed)?;
        return Err("tracker: it closed the connection".into());
    }
    let reply: Value = serde_json::from_str(&line).map_err(|e| format!("tracker: {e}"))?;
    match reply["error"].as_str() {
        Some(error) => Err(error.to_owned()),
        None => Ok(reply),
    }
}

fn start(home: &Path) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut command = Command::new(exe);
    command
        .args(["tracker", "serve"])
        .env("H1_HOME", home)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(env::is_leak) {
            command.env_remove(name);
        }
    }
    // SAFETY: setsid only, so it outlives the terminal that first asked.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    command
        .spawn()
        .map(drop)
        .map_err(|e| format!("cannot start the tracker: {e}"))
}

/// Send one request to this home's tracker, starting it first if needed.
pub fn ask(home: &Path, request: &Value) -> Result<Value, String> {
    let socket = home.join("tracker.sock");
    let end = Instant::now() + Duration::from_secs(8);
    let mut started: Option<Instant> = None;
    loop {
        match UnixStream::connect(&socket) {
            Ok(stream) => match exchange(stream, request) {
                // It went idle just as we arrived: the next one answers.
                Err(_) if !socket.exists() && Instant::now() <= end => {}
                done => return done,
            },
            Err(e) if Instant::now() > end => {
                return Err(format!("tracker: {}: {e}", socket.display()));
            }
            Err(_) => {}
        }
        // Again after a second: the one just stopping may still hold the lock.
        if started.is_none_or(|at| at.elapsed() > Duration::from_secs(1)) {
            start(home)?;
            started = Some(Instant::now());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Stop this home's tracker and wait until it is gone. False if none ran.
pub fn stop(home: &Path) -> Result<bool, String> {
    let Ok(stream) = UnixStream::connect(home.join("tracker.sock")) else {
        return Ok(false);
    };
    exchange(stream, &json!({ "op": "stop" }))?;
    let lock = lock_file(home)?;
    let end = Instant::now() + Duration::from_secs(5);
    while lock.try_lock().is_err() {
        if Instant::now() > end {
            return Err("the tracker did not stop".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    Ok(true)
}

/// Another machine's records, over ssh.
pub fn remote(host: &str) -> Result<Vec<Record>, String> {
    if host.is_empty() || host.starts_with('-') {
        return Err(format!("`{host}` is not a host name"));
    }
    let ran = Command::new("ssh")
        .args(["--", host, "h1", "usage", "--json"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("ssh: {e}"))?;
    if !ran.status.success() {
        let said = String::from_utf8_lossy(&ran.stderr);
        return Err(format!("ssh {host}: {}", plain(said.trim())));
    }
    serde_json::from_slice(&ran.stdout).map_err(|e| format!("ssh {host}: {e}"))
}

/// Text from elsewhere, safe to print on a terminal.
fn plain(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).collect()
}

fn span(seconds: u64) -> String {
    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m", seconds / 60),
        3600..86_400 => format!("{}h{:02}m", seconds / 3600, seconds % 3600 / 60),
        _ => format!("{}d{:02}h", seconds / 86_400, seconds % 86_400 / 3600),
    }
}

pub fn table(records: &[Record], now: u64) -> String {
    let known = |n: Option<u64>| n.map_or("?".into(), |n| n.to_string());
    let or_unknown = |text: &str| match plain(text) {
        t if t.is_empty() => "?".into(),
        t => t,
    };
    let head = [
        "SERVICE",
        "ACCOUNT",
        "MEASURE",
        "USED/LIMIT",
        "RATIO",
        "RESETS",
        "SOURCE",
        "AGE",
    ];
    let mut rows = vec![head.map(String::from)];
    for r in records {
        rows.push([
            or_unknown(&r.service),
            or_unknown(&r.account),
            or_unknown(&r.measure),
            format!("{}/{}", known(r.used), known(r.limit)),
            r.ratio()
                .map_or("?".into(), |x| format!("{:.0}%", x * 100.0)),
            r.resets_at.map_or("?".into(), |at| {
                format!("in {}", span(at.saturating_sub(now)))
            }),
            or_unknown(&r.source),
            span(now.saturating_sub(r.seen_at)),
        ]);
    }
    let mut widths = [0; 8];
    for row in &rows {
        for (width, cell) in widths.iter_mut().zip(row) {
            *width = (*width).max(cell.chars().count());
        }
    }
    rows.iter()
        .map(|row| {
            let line: Vec<String> = row
                .iter()
                .zip(widths)
                .map(|(cell, width)| format!("{cell:<width$}"))
                .collect();
            format!("{}\n", line.join("  ").trim_end())
        })
        .collect()
}
