use crate::bus::Event;
use h1_vec::log::Log;
use serde_json::{from_slice, to_vec};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError as Rte, Sender};
use std::time::{Duration as Dur, Instant, UNIX_EPOCH as EPOCH};
use std::{fs, io, thread};
pub enum Msg {
    Event(Event),
    State(String),
    Sync(std::sync::mpsc::Sender<()>),
    Close,
}
pub struct Recovered {
    pub state: Option<String>,
    pub events: Vec<Event>,
    pub last: u64,
}
pub struct Outbox {
    tx: Sender<Msg>,
    thread: Option<thread::JoinHandle<()>>,
}
type Hidden = Box<dyn Fn() -> Vec<String> + Send>;
const SOON: &str = "working idle tokens connected dropped tools reading call_done";
fn now_ms() -> u64 {
    u64::try_from(EPOCH.elapsed().map_or(0, |d| d.as_millis())).unwrap_or(u64::MAX)
}
fn files(dir: &Path) -> Vec<(u64, PathBuf)> {
    let mut v = Vec::new();
    for e in fs::read_dir(dir).into_iter().flatten().flatten() {
        if let Ok(n) = e.file_name().into_string()
            && let Some(s) = n.strip_suffix(".h1e")
            && s.len() == 20
            && let Ok(x) = s.parse::<u64>()
        {
            v.push((x, e.path()));
        }
    }
    v.sort();
    v
}
fn parse(path: &Path) -> (Vec<Event>, Option<(String, Vec<u8>)>) {
    let (mut evs, mut state) = (Vec::new(), None);
    for e in Log::read(path).unwrap_or_default() {
        let mut b = &e.body[..];
        while b.len() >= 16 {
            let len = u32::from_le_bytes(b[..4].try_into().unwrap_or_default()) as usize;
            let Some(r) = b.get(..16 + len) else { break };
            match (r[4], r[5]) {
                (1, 0) => evs.extend(from_slice(&r[16..]).ok()),
                (2, 0) => state = String::from_utf8(r[16..].into()).ok().zip(Some(r.into())),
                _ => {}
            }
            b = &b[16 + len..];
        }
    }
    (evs, state)
}
fn scan(dir: &Path) -> (Recovered, Option<Vec<u8>>) {
    let all = files(dir);
    let (mut s, mut rec, mut chunks, mut got) = (None, None, Vec::new(), 0);
    let mut it = all.iter().rev();
    while s.is_none() || got < 4096 {
        let Some((_, p)) = it.next() else { break };
        let (evs, state) = parse(p);
        s = s.or_else(|| state.map(|(v, r)| (rec = Some(r), v).1));
        got += evs.len();
        chunks.push(evs);
    }
    let mut events: Vec<_> = chunks.into_iter().rev().flatten().collect();
    events.drain(..events.len().saturating_sub(4096));
    let fb = all.last().map_or(0, |(n, _)| n.saturating_sub(1));
    let last = events.iter().map(|e| e.seq).max().unwrap_or(fb);
    (
        Recovered {
            state: s,
            events,
            last,
        },
        rec,
    )
}
pub fn recover(dir: &Path) -> Recovered {
    scan(dir).0
}
pub fn read_after(dir: &Path, n: u64) -> Vec<Event> {
    let mut v = Vec::new();
    for (_, p) in files(dir) {
        v.extend(parse(&p).0.into_iter().filter(|e| e.seq > n));
    }
    v.sort_by_key(|e| e.seq);
    v
}
fn is_now(m: &Msg) -> bool {
    let Msg::Event(e) = m else { return true };
    !SOON.split_whitespace().any(|k| k == e.kind)
}
fn record(kind: u16, class: u16, at: u64, body: &[u8]) -> Option<Vec<u8>> {
    let n = u32::try_from(body.len()).ok()? as u128;
    let h = n | u128::from(kind) << 32 | u128::from(class) << 48 | u128::from(at) << 64;
    Some([h.to_le_bytes().as_slice(), body].concat())
}
struct W {
    dir: PathBuf,
    log: Log,
    file_first: u64,
    hidden: Hidden,
    latest_state: Option<Vec<u8>>,
    last_seq: u64,
    unsynced_since: Option<Instant>,
}
fn sync(w: &mut W) -> io::Result<()> {
    let done = w.log.sync();
    if done.is_ok() {
        w.unsynced_since = None;
    }
    done
}
fn flush(w: &mut W, g: &[Msg], sync_now: bool) -> io::Result<()> {
    let first = g.iter().find_map(|m| match m {
        Msg::Event(e) => Some(e.seq),
        _ => None,
    });
    let first = first.unwrap_or_else(|| w.last_seq.saturating_add(1));
    if !g.is_empty() {
        if w.log.len() >= 4 << 20 && first != w.file_first {
            sync(w)?;
            let (mut log, _) = Log::open(w.dir.join(format!("{first:020}.h1e")))?;
            if let Some(state) = &w.latest_state {
                log.append(first, 1, state)?;
            }
            log.sync()?;
            (w.log, w.file_first) = (log, first);
            let a = files(&w.dir);
            for (_, p) in a[..a.len().saturating_sub(16)]
                .iter()
                .filter(|(n, _)| *n != w.file_first)
            {
                fs::remove_file(p)?;
            }
        }
        let (secrets, mut body) = ((w.hidden)(), Vec::new());
        for msg in g {
            let rec = match msg {
                Msg::Event(e) => {
                    let mut e = e.clone();
                    for s in secrets.iter().filter(|s| !s.is_empty()) {
                        e.pane = e.pane.replace(s.as_str(), "<secret>");
                        e.detail = e.detail.replace(s.as_str(), "<secret>");
                    }
                    w.last_seq = w.last_seq.max(e.seq);
                    let c = 1 + u16::from(!is_now(msg));
                    record(1, c, e.at_ms, &to_vec(&e).unwrap_or_default())
                }
                Msg::State(s) => {
                    let r = record(2, 1, now_ms(), s.as_bytes());
                    if r.is_some() {
                        w.latest_state.clone_from(&r);
                    }
                    r
                }
                Msg::Close | Msg::Sync(_) => Some(Vec::new()),
            };
            body.extend(rec.ok_or_else(|| io::Error::other("record too large"))?);
        }
        w.log.append(first, g.len() as u32, &body)?;
        w.unsynced_since.get_or_insert_with(Instant::now);
    }
    if sync_now { sync(w) } else { Ok(()) }
}
fn work(w: &mut W, rx: Receiver<Msg>) -> io::Result<()> {
    let (mut p, mut since, mut closed) = (Vec::new(), None, false);
    loop {
        for m in std::iter::from_fn(|| rx.try_recv().ok())
            .take_while(|m| (closed = matches!(m, Msg::Close), !closed).1)
        {
            p.push(m);
        }
        if !p.is_empty() {
            since.get_or_insert_with(Instant::now);
        }
        if closed || p.iter().any(is_now) {
            let (mut rest, mut syncs) = (Vec::new(), Vec::new());
            for m in p.drain(..) {
                match m {
                    Msg::Sync(tx) => syncs.push(tx),
                    m => rest.push(m),
                }
            }
            p = rest;
            flush(w, &p, true)?;
            for tx in syncs {
                let _ = tx.send(());
            }
            if closed {
                return Ok(());
            }
            (p, since) = (Vec::new(), None);
            continue;
        }
        let now = Instant::now();
        let due = since.map(|t| t + Dur::from_millis(100));
        let sd = w.unsynced_since.map(|t| t + Dur::from_secs(1));
        let until = [due, sd].into_iter().flatten().min();
        if until.is_some_and(|t| now >= t) {
            flush(w, &p, sd.is_some_and(|t| now >= t))?;
            (p, since) = (Vec::new(), None);
            continue;
        }
        let u = until.unwrap_or(now + Dur::from_secs(31536000));
        match rx.recv_timeout(u.saturating_duration_since(now)) {
            Ok(Msg::Close) | Err(Rte::Disconnected) => closed = true,
            Err(Rte::Timeout) => {}
            Ok(m) => p.push(m),
        }
    }
}
impl Outbox {
    pub fn start(dir: &Path, hidden: Hidden) -> io::Result<(Outbox, Recovered)> {
        let mut b = fs::DirBuilder::new();
        b.recursive(true).mode(0o700).create(dir)?;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
        let (r, latest) = scan(dir);
        let cur = files(dir).last().map_or(r.last.saturating_add(1), |x| x.0);
        let (log, _) = Log::open(dir.join(format!("{cur:020}.h1e")))?;
        let (tx, rx) = mpsc::channel();
        let mut w = W {
            dir: dir.into(),
            log,
            file_first: cur,
            hidden,
            latest_state: latest,
            last_seq: r.last,
            unsynced_since: None,
        };
        let thread =
            thread::spawn(move || work(&mut w, rx).unwrap_or_else(|e| eprintln!("outbox: {e}")));
        Ok((
            Outbox {
                tx,
                thread: Some(thread),
            },
            r,
        ))
    }
    pub fn sender(&self) -> Sender<Msg> {
        self.tx.clone()
    }
    pub fn close(mut self) {
        let _ = self.tx.send(Msg::Close);
        let _ = self.thread.take().map(|t| t.join());
    }
}
