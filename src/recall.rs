//! Recall: passages of finished units' work, searchable by meaning.
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

fn s<T: std::fmt::Display>(e: T) -> String {
    e.to_string()
}
fn d<T: std::fmt::Debug>(e: T) -> String {
    format!("{e:?}")
}
fn hash8(bytes: &[u8]) -> u64 {
    let digest = Sha256::digest(bytes);
    u64::from_be_bytes(digest[..8].try_into().expect("eight bytes"))
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Embedder {
    pub url: String,
    pub model: String,
    pub dim: usize,
    /// Units may search too, not only whoever runs the plan.
    #[serde(default)]
    pub units: bool,
}
#[derive(Debug, serde::Serialize)]
pub struct Found {
    pub unit: String,
    pub score: f32,
    pub text: String,
}

pub fn transcript(unit_dir: &Path) -> Option<String> {
    // Same newest-session rule as the rest of the app (mtime, not
    // file name): a resumed older session is the live transcript.
    let newest = crate::session::newest(&unit_dir.join("session"))?;
    let text = fs::read_to_string(newest).ok()?;
    let mut parts = Vec::new();
    let values = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok());
    for value in values {
        if value["message"]["role"] != "assistant" {
            continue;
        }
        let Some(items) = value["message"]["content"].as_array() else {
            continue;
        };
        for item in items {
            let name = item["name"].as_str().unwrap_or_default();
            let call = format!("{name} {}", item["arguments"]);
            let text = item["text"].as_str().unwrap_or_default();
            if item["type"] == "text" && !text.is_empty() {
                parts.push(text.to_owned());
            } else if item["type"] == "toolCall" {
                parts.push(call.chars().take(2000).collect());
            }
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

pub fn passages(text: &str) -> Vec<(usize, usize)> {
    let (mut out, mut start) = (Vec::new(), 0);
    while start < text.len() {
        let mut end = (start + 1600).min(text.len());
        if end < text.len() {
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            if let Some(i) = text[start..end].rfind('\n').filter(|&i| i > 800) {
                end = start + i + 1;
            }
        }
        if !text[start..end].trim().is_empty() {
            out.push((start, end - start));
        }
        start = end;
    }
    out
}

pub fn embed(e: &Embedder, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
    let rest = e.url.strip_prefix("http://").ok_or("not http://")?;
    let (authority, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let suffix = if authority.contains(':') { "" } else { ":80" };
    let addr = format!("{authority}{suffix}");
    let body = serde_json::json!({"model": e.model, "input": texts}).to_string();
    let req = format!(
        "POST /{tail} HTTP/1.1\r\nHost: {authority}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(&addr).map_err(|err| format!("connect {addr}: {err}"))?;
    let timeout = Some(Duration::from_secs(60));
    stream.set_read_timeout(timeout).map_err(s)?;
    stream.set_write_timeout(timeout).map_err(s)?;
    stream.write_all(req.as_bytes()).map_err(s)?;
    let mut raw = Vec::new();
    stream.read_to_end(&mut raw).map_err(s)?;
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n");
    let split = split.ok_or("no header end")?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let head = head.to_lowercase();
    let first = head.lines().next().unwrap_or_default();
    let status = first.split_whitespace().nth(1).unwrap_or_default();
    let mut payload = &raw[split + 4..];
    if status != "200" {
        let note: String = String::from_utf8_lossy(payload).chars().take(200).collect();
        return Err(format!("embedder {status}: {note}"));
    }
    let decoded;
    if head.contains("chunked") {
        decoded = unchunk(payload)?;
        payload = &decoded;
    } else if let Some((_, rest)) = head.split_once("content-length:") {
        let len = rest.split_whitespace().next().unwrap_or_default();
        let len: usize = len.parse().map_err(s)?;
        payload = payload.get(..len).ok_or("response is short")?;
    }
    let value: serde_json::Value = serde_json::from_slice(payload).map_err(s)?;
    let data = value["data"].as_array().ok_or("answer has no data")?;
    if data.len() != texts.len() {
        return Err("wrong vector count".into());
    }
    let mut out = vec![None; texts.len()];
    for item in data {
        let index = item["index"].as_u64().ok_or("bad index")? as usize;
        let vector = serde_json::from_value::<Vec<f32>>(item["embedding"].clone());
        let vector = vector.map_err(s)?;
        if vector.len() != e.dim || index >= out.len() || out[index].is_some() {
            return Err("bad embedding in answer".into());
        }
        out[index] = Some(vector);
    }
    let out: Option<Vec<_>> = out.into_iter().collect();
    out.ok_or_else(|| "index missing".into())
}

fn unchunk(mut rest: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    loop {
        let eol = rest.windows(2).position(|w| w == b"\r\n");
        let eol = eol.ok_or("no chunk size")?;
        let size_text = String::from_utf8_lossy(&rest[..eol]);
        let size = size_text.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size, 16).map_err(|_| "bad chunk size")?;
        rest = &rest[eol + 2..];
        if size == 0 {
            return Ok(out);
        }
        out.extend_from_slice(rest.get(..size).ok_or("chunked response is short")?);
        rest = rest.get(size + 2..).ok_or("chunked response is short")?;
    }
}

pub struct Recall {
    store: h1_vec::Store,
    git_dir: PathBuf,
    blobs_file: PathBuf,
    blobs: Mutex<Vec<String>>,
    embedder: Embedder,
}

impl Recall {
    pub fn open(dir: &Path, embedder: Embedder) -> Result<Recall, String> {
        fs::create_dir_all(dir).map_err(s)?;
        let git_dir = dir.join("items.git");
        if !git_dir.exists() {
            let mut cmd = Command::new("git");
            cmd.args(["init", "-q", "--bare"]).arg(&git_dir);
            run(&mut cmd, None)?;
            let mut cmd = Command::new("git");
            cmd.arg("--git-dir")
                .arg(&git_dir)
                .args(["config", "gc.pruneExpire", "never"]);
            run(&mut cmd, None)?;
        }
        let blobs_file = dir.join("blobs");
        let text = fs::read_to_string(&blobs_file).unwrap_or_default();
        let mut blobs = Vec::new();
        for line in text.lines() {
            if !line.trim().is_empty() {
                blobs.push(line.trim().to_owned());
            }
        }
        let options = h1_vec::Options::new(embedder.dim);
        let store = h1_vec::Store::open(dir.join("vec"), options).map_err(d)?;
        Ok(Recall {
            store,
            git_dir,
            blobs_file,
            blobs: Mutex::new(blobs),
            embedder,
        })
    }

    /// Whether the plan lets its units search.
    pub fn open_to_units(&self) -> bool {
        self.embedder.units
    }

    pub fn index(&self, unit: &str, text: &str, secrets: &[String]) -> Result<usize, String> {
        if unit.contains(['\n', '\r']) {
            return Err("unit label has a newline".into());
        }
        let mut clean = text.to_owned();
        for secret in secrets.iter().filter(|secret| !secret.is_empty()) {
            clean = clean.replace(secret.as_str(), "<secret>");
        }
        let blob = format!("unit {unit}\n{clean}");
        let args = ["hash-object", "-w", "--stdin", "--no-filters"];
        let out = self.git(&args, Some(blob.as_bytes()))?;
        let id = String::from_utf8_lossy(&out).trim().to_owned();
        let blob_pos = self.remember_blob(id)?;
        let head = blob.len() - clean.len();
        let parts = passages(&clean);
        let count = parts.len();
        let mut todo = Vec::new();
        for (n, (start, len)) in parts.into_iter().enumerate() {
            let key = hash8(format!("{unit}\0{n}").as_bytes());
            let hash = hash8(&clean.as_bytes()[start..start + len]);
            let known = self.store.get(key).map_err(d)?;
            if known.is_none_or(|row| row.hash != hash) {
                todo.push((key, hash, head + start, len));
            }
        }
        // Embed everything before writing any row: an embedder error
        // halfway must not leave a partial index for a later flush
        // to publish.
        let mut vectors = Vec::with_capacity(todo.len());
        for batch in todo.chunks(16) {
            let texts: Vec<_> = batch
                .iter()
                .map(|&(_, _, at, len)| &blob[at..at + len])
                .collect();
            vectors.extend(embed(&self.embedder, &texts)?);
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let time = now.map_or(0, |dur| dur.as_secs() as u32);
        let rows: Vec<_> = todo
            .iter()
            .zip(&vectors)
            .map(|(&(key, hash, at, len), v)| h1_vec::Row {
                key,
                hash,
                at: h1_vec::Ref {
                    blob: blob_pos as u32,
                    offset: at as u32,
                    len: len as u32,
                },
                time,
                tags: [0; 4],
                vector: Cow::Borrowed(v),
            })
            .collect();
        let embedded = rows.len();
        if !rows.is_empty() {
            self.store.put(&rows).map_err(d)?;
        }
        let mut stale = Vec::new();
        let mut n = count;
        loop {
            let key = hash8(format!("{unit}\0{n}").as_bytes());
            if self.store.get(key).map_err(d)?.is_none() {
                break;
            }
            stale.push(key);
            n += 1;
        }
        if !stale.is_empty() {
            self.store.delete(&stale).map_err(d)?;
        }
        self.store.flush().map_err(d)?;
        Ok(embedded)
    }

    fn remember_blob(&self, id: String) -> Result<usize, String> {
        let mut blobs = self.blobs.lock().map_err(|_| "blobs lock poisoned")?;
        if let Some(pos) = blobs.iter().position(|blob| *blob == id) {
            return Ok(pos);
        }
        let mut options = fs::OpenOptions::new();
        options.create(true).append(true);
        let mut file = options.open(&self.blobs_file).map_err(s)?;
        writeln!(file, "{id}").map_err(s)?;
        blobs.push(id);
        Ok(blobs.len() - 1)
    }

    pub fn find(&self, query: &str, k: usize) -> Result<Vec<Found>, String> {
        let mut vectors = embed(&self.embedder, &[query])?;
        let vector = vectors.pop().ok_or("no query vector")?;
        let filter = h1_vec::Filter::default();
        let hits = self.store.search(&vector, &filter, k).map_err(d)?;
        let mut out = Vec::new();
        for hit in hits {
            let blobs = self.blobs.lock().map_err(|_| "blobs lock poisoned")?;
            let id = blobs.get(hit.at.blob as usize).cloned();
            let id = id.ok_or_else(|| format!("no blob {}", hit.at.blob))?;
            drop(blobs);
            let blob = self.git(&["cat-file", "blob", &id], None)?;
            let (at, len) = (hit.at.offset as usize, hit.at.len as usize);
            let end = at.checked_add(len).ok_or("passage outside blob")?;
            let slice = blob.get(at..end).ok_or("passage outside blob")?;
            let first = blob.split(|&b| b == b'\n').next().unwrap_or_default();
            let line = std::str::from_utf8(first).unwrap_or_default();
            let rest = line.strip_prefix("unit ").unwrap_or_default();
            let unit = rest.trim_end();
            if unit.is_empty() {
                return Err("blob has no unit".into());
            }
            out.push(Found {
                unit: unit.to_owned(),
                score: hit.score,
                text: String::from_utf8(slice.to_vec()).map_err(s)?,
            });
        }
        Ok(out)
    }

    fn git(&self, args: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
        let mut cmd = Command::new("git");
        cmd.arg("--git-dir").arg(&self.git_dir).args(args);
        run(&mut cmd, stdin)
    }
}

fn run(command: &mut Command, stdin: Option<&[u8]>) -> Result<Vec<u8>, String> {
    command.env_remove("GIT_DIR");
    command.env_remove("GIT_WORK_TREE");
    command.env_remove("GIT_INDEX_FILE");
    command.stdin(Stdio::piped());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|err| format!("git: {err}"))?;
    if let Some(bytes) = stdin {
        let mut input = child.stdin.take().ok_or("git stdin missing")?;
        input.write_all(bytes).map_err(s)?;
    }
    let out = child.wait_with_output().map_err(s)?;
    if !out.status.success() {
        return Err(format!(
            "git: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(out.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passages_never_cut_a_character() {
        let text = "\u{20ac}".repeat(1000);
        let parts = passages(&text);
        assert!(!parts.is_empty());
        for (start, len) in parts {
            assert!(text.is_char_boundary(start));
            assert!(text.is_char_boundary(start + len));
            assert!(!text[start..start + len].is_empty());
        }
    }

    fn open_recall(name: &str, fail_at: Option<usize>) -> (Recall, PathBuf) {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = std::sync::Arc::new(AtomicUsize::new(0));
        let counter = seen.clone();
        std::thread::spawn(move || {
            while let Ok((mut stream, _)) = listener.accept() {
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let split = loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    if let Some(at) = buf.windows(4).position(|w| w == [13, 10, 13, 10]) {
                        let head = String::from_utf8_lossy(&buf[..at]).to_lowercase();
                        let len = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(0);
                        if buf.len() >= at + 4 + len {
                            break Some(at);
                        }
                    }
                };
                let Some(at) = split else { continue };
                let value: serde_json::Value =
                    serde_json::from_slice(&buf[at + 4..]).unwrap_or_default();
                let count = value["input"].as_array().map_or(0, |a| a.len());
                let request = counter.fetch_add(1, Ordering::SeqCst);
                let crlf = String::from_utf8(vec![13, 10]).unwrap();
                let (status, body) = if fail_at == Some(request) {
                    ("500 Internal Server Error", "{}".to_owned())
                } else {
                    let data: Vec<_> = (0..count)
                        .map(|i| {
                            let mut vector = vec![0.0; 64];
                            vector[0] = 1.0;
                            serde_json::json!({"index": i, "embedding": vector})
                        })
                        .collect();
                    ("200 OK", serde_json::json!({"data": data}).to_string())
                };
                let reply = format!(
                    "HTTP/1.1 {status}{crlf}Content-Type: application/json{crlf}Content-Length: {}{crlf}Connection: close{crlf}{crlf}{body}",
                    body.len()
                );
                let _ = stream.write_all(reply.as_bytes());
            }
        });
        let dir =
            std::env::temp_dir().join(format!("h1-recall-test-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let embedder = Embedder {
            url: format!("http://{addr}/embed"),
            model: "fake".into(),
            dim: 64,
            units: false,
        };
        (Recall::open(&dir, embedder).unwrap(), dir)
    }

    #[test]
    fn reindexing_a_shorter_text_drops_stale_passages() {
        let (recall, dir) = open_recall("stale", None);
        let long = format!(
            "{} STALE-MARKER {}",
            "alpha ".repeat(300),
            "omega ".repeat(300)
        );
        recall.index("unit.1@abc", &long, &[]).unwrap();
        recall.index("unit.1@abc", "short fresh text", &[]).unwrap();
        let found = recall.find("anything", 10).unwrap();
        assert_eq!(found.len(), 1, "stale passages still findable: {found:?}");
        assert!(found[0].text.contains("fresh"));
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn find_returns_the_whole_label() {
        let (recall, dir) = open_recall("label", None);
        recall.index("my unit.1@abc", "some text", &[]).unwrap();
        let found = recall.find("anything", 10).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].unit, "my unit.1@abc");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn an_embedder_error_halfway_indexes_nothing() {
        let (recall, dir) = open_recall("halfway", Some(1));
        let long = "alpha ".repeat(6000);
        assert!(recall.index("unit.1@abc", &long, &[]).is_err());
        recall.index("other.1@def", "small", &[]).unwrap();
        let found = recall.find("anything", 40).unwrap();
        assert!(
            found.iter().all(|hit| hit.unit != "unit.1@abc"),
            "partial index searchable: {}",
            found.len()
        );
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn transcript_picks_the_newest_session_by_mtime() {
        let dir = std::env::temp_dir().join(format!("h1-recall-test-{}-mtime", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let session = dir.join("session");
        fs::create_dir_all(&session).unwrap();
        let line = |text: &str| {
            serde_json::json!({"message": {"role": "assistant", "content": [{"type": "text", "text": text}]}}).to_string()
        };
        fs::write(session.join("zzz.jsonl"), line("stale")).unwrap();
        std::thread::sleep(Duration::from_millis(50));
        fs::write(session.join("aaa.jsonl"), line("fresh")).unwrap();
        assert_eq!(transcript(&dir).as_deref(), Some("fresh"));
        let _ = fs::remove_dir_all(dir);
    }
}
