//! Cold log store: zstd frames (level 3, checksummed, at most 8 MiB of
//! one log each), then a skippable frame: index JSON | SHA-256(index) |
//! u64 LE index length | marker. `zstd -d` yields the logs joined.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;
const CHUNK: u64 = 8 * 1024 * 1024;
const MAGIC: u32 = 0x184D_2A50;
const MARKER: &[u8; 8] = b"H1LOG\0\xff\xa5";
type R<T> = Result<T, String>;
#[derive(Debug, Serialize, Deserialize)]
pub struct Index {
    pub entries: Vec<Entry>,
    pub prefix_sha256: String,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub size: u64,
    pub mode: u32,
    pub mtime: i64,
    pub sha256: String,
    pub frames: Vec<Frame>,
}
#[derive(Debug, Serialize, Deserialize)]
pub struct Frame {
    pub offset: u64,
    pub length: u64,
}
fn io<T>(r: std::io::Result<T>) -> R<T> {
    r.map_err(|e| e.to_string())
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn sha(data: &[u8]) -> String {
    hex(&Sha256::digest(data))
}
fn collect(source: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> R<()> {
    for entry in io(fs::read_dir(dir))? {
        let entry = io(entry)?;
        let kind = io(entry.file_type())?;
        if kind.is_symlink() {
            continue;
        }
        let path = entry.path();
        if kind.is_dir() {
            collect(source, &path, out)?;
        } else if kind.is_file() {
            let rel = path.strip_prefix(source).map_err(|e| e.to_string())?;
            let mut parts = Vec::new();
            for part in rel.components() {
                parts.push(
                    part.as_os_str()
                        .to_str()
                        .ok_or_else(|| "non-UTF-8 log name".to_string())?,
                );
            }
            out.push((parts.join("/"), path));
        }
    }
    Ok(())
}
fn redact(data: &[u8], secrets: &[String]) -> Vec<u8> {
    let mut known: Vec<&String> = secrets.iter().filter(|s| !s.is_empty()).collect();
    known.sort_by_key(|s| std::cmp::Reverse(s.len()));
    known.dedup();
    let mut cur = data.to_vec();
    for secret in known {
        cur = mask_known(&cur, secret);
    }
    mask_shapes(&cur)
}
/// Mask one known value, including its JSON-escaped and percent-encoded
/// spellings and a spelling split over two lines. Short values match only
/// exactly: blanking a common short word everywhere helps nobody.
fn mask_known(data: &[u8], secret: &str) -> Vec<u8> {
    let chars: Vec<char> = secret.chars().collect();
    if chars.len() < 6 {
        let needle = secret.as_bytes();
        let mut out = Vec::with_capacity(data.len());
        let mut rest = data;
        while let Some(pos) = rest.windows(needle.len()).position(|w| w == needle) {
            out.extend_from_slice(&rest[..pos]);
            out.extend_from_slice(b"<secret>");
            rest = &rest[pos + needle.len()..];
        }
        out.extend_from_slice(rest);
        return out;
    }
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let mut failed = std::collections::HashSet::new();
        match match_secret(data, i, &chars, 0, &mut failed) {
            Some(end) if end > i => {
                out.extend_from_slice(b"<secret>");
                i = end;
            }
            _ => {
                out.push(data[i]);
                i += 1;
            }
        }
    }
    out
}
fn match_secret(
    data: &[u8],
    pos: usize,
    chars: &[char],
    at: usize,
    failed: &mut std::collections::HashSet<(usize, usize)>,
) -> Option<usize> {
    if at == chars.len() {
        return Some(pos);
    }
    if !failed.insert((pos, at)) {
        return None;
    }
    let mut starts = vec![pos];
    if at > 0 {
        let mut p = pos;
        if data.get(p) == Some(&b'\r') && data.get(p + 1) == Some(&b'\n') {
            p += 2;
        } else if matches!(data.get(p), Some(b'\n') | Some(b'\r')) {
            p += 1;
        }
        if p > pos {
            while matches!(data.get(p), Some(b' ') | Some(b'\t')) {
                p += 1;
            }
            starts.push(p);
        }
    }
    for start in starts {
        for end in char_spellings(data, start, chars[at]) {
            if let Some(done) = match_secret(data, end, chars, at + 1, failed) {
                return Some(done);
            }
        }
    }
    None
}
fn hex_val(b: u8) -> Option<u32> {
    match b {
        b'0'..=b'9' => Some((b - b'0') as u32),
        b'a'..=b'f' => Some((b - b'a' + 10) as u32),
        b'A'..=b'F' => Some((b - b'A' + 10) as u32),
        _ => None,
    }
}
fn unicode_escape(data: &[u8], pos: usize) -> Option<(u32, usize)> {
    if data.get(pos) != Some(&b'\\') || data.get(pos + 1) != Some(&b'u') {
        return None;
    }
    let mut value = 0u32;
    for i in 0..4 {
        value = value * 16 + hex_val(*data.get(pos + 2 + i)?)?;
    }
    Some((value, pos + 6))
}
/// Ends of the spellings of one character at `pos`: literal, JSON escape,
/// percent-encoded, and `+` for a space in a URL query.
fn char_spellings(data: &[u8], pos: usize, c: char) -> Vec<usize> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4];
    let literal = c.encode_utf8(&mut buf).as_bytes();
    if data[pos..].starts_with(literal) {
        out.push(pos + literal.len());
    }
    if c == ' ' && data.get(pos) == Some(&b'+') {
        out.push(pos + 1);
    }
    if data.get(pos) == Some(&b'\\') {
        let escaped = match data.get(pos + 1) {
            Some(b'n') => Some('\n'),
            Some(b'r') => Some('\r'),
            Some(b't') => Some('\t'),
            Some(b'b') => Some(char::from(8)),
            Some(b'f') => Some(char::from(12)),
            Some(b'"') => Some('"'),
            Some(b'\\') => Some('\\'),
            Some(b'/') => Some('/'),
            _ => None,
        };
        if escaped == Some(c) {
            out.push(pos + 2);
        }
        if let Some((value, end)) = unicode_escape(data, pos) {
            if value == c as u32 {
                out.push(end);
            } else if (0xD800..0xDC00).contains(&value)
                && let Some((low, end2)) = unicode_escape(data, end)
                && (0xDC00..0xE000).contains(&low)
                && 0x10000 + ((value - 0xD800) << 10) + (low - 0xDC00) == c as u32
            {
                out.push(end2);
            }
        }
    }
    let mut p = pos;
    let mut percent = true;
    for byte in literal {
        let hi = data.get(p + 1).copied().and_then(hex_val);
        let lo = data.get(p + 2).copied().and_then(hex_val);
        if data.get(p) != Some(&b'%') || hi.zip(lo).map(|(h, l)| (h * 16 + l) as u8) != Some(*byte)
        {
            percent = false;
            break;
        }
        p += 3;
    }
    if percent {
        out.push(p);
    }
    out.sort_unstable();
    out.dedup();
    out
}
/// Mask secret shapes nobody handed us: PEM private keys, secret-named
/// assignments, bearer/basic credentials, URL passwords, JWTs and common
/// token prefixes. This runs when a run is saved and again when printed,
/// so a pack made before a shape was known is still covered on screen.
fn mask_shapes(data: &[u8]) -> Vec<u8> {
    let out = mask_pem(data);
    let out = mask_assignments(&out);
    let out = mask_bearer(&out);
    let out = mask_url_passwords(&out);
    mask_tokens(&out)
}
fn find_from(data: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > data.len() {
        return None;
    }
    data[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}
fn find_ci_from(data: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > data.len() {
        return None;
    }
    data[from..]
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle))
        .map(|p| from + p)
}
fn mask_pem(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let Some(start) = find_from(data, b"-----BEGIN", i) else {
            break;
        };
        let head_end = find_from(data, b"-----", start + 10);
        let private = head_end.is_some_and(|end| {
            end - start <= 80 && find_from(&data[start..end], b"PRIVATE KEY", 0).is_some()
        });
        if !private {
            out.extend_from_slice(&data[i..start + 10]);
            i = start + 10;
            continue;
        }
        out.extend_from_slice(&data[i..start]);
        out.extend_from_slice(b"<secret>");
        let end = find_from(data, b"-----END", start)
            .and_then(|tail| find_from(data, b"PRIVATE KEY-----", tail).map(|p| p + 16));
        match end {
            Some(end) => i = end,
            None => {
                i = data.len();
                break;
            }
        }
    }
    out.extend_from_slice(&data[i..]);
    out
}
fn secret_name(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if [
        "_FILE", "_PATH", "_NAME", "_COUNT", "_LENGTH", "_URL", "_TYPE", "_ENABLED", "_MODE",
    ]
    .iter()
    .any(|suffix| upper.ends_with(suffix))
    {
        return false;
    }
    if crate::env::is_secret(name, "planted-value-123456") {
        return true;
    }
    let squashed: String = upper
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    [
        "APIKEY",
        "ACCESSTOKEN",
        "REFRESHTOKEN",
        "CLIENTSECRET",
        "PRIVATEKEY",
        "SECRETKEY",
        "AUTHTOKEN",
        "AUTHORIZATION",
        "PASSWORD",
        "PASSWD",
    ]
    .iter()
    .any(|part| squashed.contains(part))
        || upper
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|part| {
                matches!(
                    part,
                    "KEY" | "TOKEN" | "SECRET" | "PWD" | "AUTH" | "PAT" | "DSN"
                )
            })
}
/// `NAME=value`, `NAME: value` and JSON fields whose name says secret.
/// Cookie and Authorization values run to the end of the line.
fn mask_assignments(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if !(data[i].is_ascii_alphabetic() || data[i] == b'_') {
            out.push(data[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < data.len()
            && (data[i].is_ascii_alphanumeric() || matches!(data[i], b'_' | b'-' | b'.'))
        {
            i += 1;
        }
        let name = String::from_utf8_lossy(&data[start..i]).into_owned();
        let mut p = i;
        if matches!(data.get(p), Some(b'"') | Some(b'\'')) {
            p += 1;
        }
        while matches!(data.get(p), Some(b' ') | Some(b'\t')) {
            p += 1;
        }
        let separator = data.get(p).copied();
        if !secret_name(&name) || !matches!(separator, Some(b'=') | Some(b':')) {
            out.extend_from_slice(&data[start..i]);
            continue;
        }
        p += 1;
        if separator == Some(b':') && data[p..].starts_with(b"//") {
            out.extend_from_slice(&data[start..i]);
            continue;
        }
        while matches!(data.get(p), Some(b' ') | Some(b'\t')) {
            p += 1;
        }
        if matches!(data.get(p), Some(b'\n') | Some(b'\r')) {
            let mut q = p;
            while matches!(
                data.get(q),
                Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b'\r')
            ) {
                q += 1;
            }
            if matches!(data.get(q), Some(b'"') | Some(b'\'')) {
                p = q;
            }
        }
        let lower = name.to_ascii_lowercase();
        let whole_line = matches!(lower.as_str(), "cookie" | "set-cookie" | "authorization");
        let (value_start, value_end) = if whole_line {
            let end = find_from(data, b"\n", p).unwrap_or(data.len());
            (p, end)
        } else if matches!(data.get(p), Some(b'"') | Some(b'\'')) {
            let quote = data[p];
            let mut q = p + 1;
            while q < data.len() && data[q] != quote && data[q] != b'\n' {
                if quote == b'"' && data[q] == b'\\' {
                    q += 1;
                }
                q += 1;
            }
            (p + 1, q)
        } else {
            let mut q = p;
            while q < data.len()
                && !matches!(
                    data[q],
                    b' ' | b'\t' | b'\n' | b'\r' | b',' | b';' | b']' | b'}' | b')' | b'>'
                )
            {
                q += 1;
            }
            (p, q)
        };
        if value_end == value_start {
            out.extend_from_slice(&data[start..i]);
            continue;
        }
        // Already masked: printing masks again, and `<secret>` must not
        // grow a second `>` (the unquoted scan stops before it).
        let value = &data[value_start..value_end];
        // `"totalTokens":1587` is a count and `"auth":null` holds nothing. A
        // bare `<secret>` there leaves a session file that cannot be read back.
        let count =
            lower.contains("tokens") && value.iter().all(|b| b.is_ascii_digit() || *b == b'.');
        if value_start == p && (count || matches!(value, b"null" | b"true" | b"false")) {
            out.extend_from_slice(&data[start..i]);
            continue;
        }
        if value == b"<secret>" || (value == b"<secret" && data.get(value_end) == Some(&b'>')) {
            let end = if value == b"<secret>" {
                value_end
            } else {
                value_end + 1
            };
            out.extend_from_slice(&data[start..end]);
            i = end;
            continue;
        }
        out.extend_from_slice(&data[start..value_start]);
        out.extend_from_slice(b"<secret>");
        i = value_end;
    }
    out
}
fn token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'=')
}
/// `Bearer <token>` wherever it appears, wrapped onto the next line or not.
fn mask_bearer(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let Some(start) = find_ci_from(data, b"bearer", i) else {
            break;
        };
        let before_ok = start == 0 || !token_char(data[start - 1]);
        let mut p = start + 6;
        if data.get(p) == Some(&b':') {
            p += 1;
        }
        let spaces = p;
        while matches!(data.get(p), Some(b' ') | Some(b'\t')) {
            p += 1;
        }
        let mut end = p;
        while end < data.len() && token_char(data[end]) {
            end += 1;
        }
        if !before_ok || p == spaces || end - p < 4 {
            out.extend_from_slice(&data[i..start + 6]);
            i = start + 6;
            continue;
        }
        out.extend_from_slice(&data[i..p]);
        out.extend_from_slice(b"<secret>");
        i = end;
        loop {
            let mut q = i;
            if data.get(q) == Some(&b'\r') && data.get(q + 1) == Some(&b'\n') {
                q += 2;
            } else if data.get(q) == Some(&b'\n') {
                q += 1;
            } else {
                break;
            }
            let indent = q;
            while matches!(data.get(q), Some(b' ') | Some(b'\t')) {
                q += 1;
            }
            let mut next = q;
            while next < data.len() && token_char(data[next]) {
                next += 1;
            }
            if q == indent || next - q < 4 {
                break;
            }
            out.extend_from_slice(&data[i..q]);
            out.extend_from_slice(b"<secret>");
            i = next;
        }
    }
    out.extend_from_slice(&data[i..]);
    out
}
/// The password in `scheme://user:password@host`, percent-encoded or not.
fn mask_url_passwords(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        let Some(scheme) = find_from(data, b"://", i) else {
            break;
        };
        let authority = scheme + 3;
        let mut end = authority;
        while end < data.len()
            && !matches!(
                data[end],
                b'/' | b'?' | b'#' | b' ' | b'\t' | b'\n' | b'\r' | b'"' | b'\'' | b'<' | b'>'
            )
        {
            end += 1;
        }
        let at = data[authority..end].iter().rposition(|b| *b == b'@');
        let colon = at.and_then(|at| {
            data[authority..authority + at]
                .iter()
                .position(|b| *b == b':')
                .map(|c| authority + c)
        });
        match (at, colon) {
            (Some(at), Some(colon)) if colon + 1 < authority + at => {
                out.extend_from_slice(&data[i..colon + 1]);
                out.extend_from_slice(b"<secret>");
                i = authority + at;
            }
            _ => {
                out.extend_from_slice(&data[i..authority]);
                i = authority;
            }
        }
    }
    out.extend_from_slice(&data[i..]);
    out
}
fn jwt_shape(word: &[u8]) -> bool {
    let parts: Vec<&[u8]> = word.split(|b| *b == b'.').collect();
    parts.len() == 3
        && parts[0].starts_with(b"eyJ")
        && parts.iter().all(|part| {
            part.len() >= 8
                && part
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'='))
        })
}
fn token_prefix(word: &[u8]) -> Option<usize> {
    const PREFIXES: &[(&[u8], usize)] = &[
        (b"sk-", 12),
        (b"ghp_", 16),
        (b"gho_", 16),
        (b"ghu_", 16),
        (b"ghs_", 16),
        (b"ghr_", 16),
        (b"github_pat_", 20),
        (b"glpat-", 16),
        (b"xoxb-", 12),
        (b"xoxp-", 12),
        (b"xoxa-", 12),
        (b"xoxr-", 12),
        (b"xoxs-", 12),
        (b"xapp-", 16),
        (b"AIza", 20),
        (b"ya29.", 20),
        (b"npm_", 20),
        (b"pypi-", 20),
        (b"dop_v1_", 20),
        (b"hf_", 20),
        (b"shpat_", 20),
        (b"SG.", 20),
    ];
    for (prefix, shortest) in PREFIXES {
        if let Some(at) = find_from(word, prefix, 0)
            && word.len() - at >= *shortest
        {
            return Some(at);
        }
    }
    for prefix in [b"AKIA".as_slice(), b"ASIA".as_slice()] {
        if let Some(at) = find_from(word, prefix, 0) {
            let key = &word[at..];
            if key.len() >= 20
                && key[..20]
                    .iter()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            {
                return Some(at);
            }
        }
    }
    None
}
/// JWTs and common token prefixes, wherever they appear.
fn mask_tokens(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0;
    while i < data.len() {
        if !token_char(data[i]) {
            out.push(data[i]);
            i += 1;
            continue;
        }
        let start = i;
        while i < data.len() && token_char(data[i]) {
            i += 1;
        }
        let mut word = &data[start..i];
        let mut trailing = 0;
        while word.last() == Some(&b'.') {
            word = &word[..word.len() - 1];
            trailing += 1;
        }
        if jwt_shape(word) {
            out.extend_from_slice(b"<secret>");
        } else if let Some(at) = token_prefix(word) {
            out.extend_from_slice(&word[..at]);
            out.extend_from_slice(b"<secret>");
        } else if !word.windows(3).any(|w| w == b"://")
            && crate::env::is_secret("", &String::from_utf8_lossy(word))
        {
            out.extend_from_slice(b"<secret>");
        } else {
            out.extend_from_slice(word);
        }
        out.extend(std::iter::repeat_n(b'.', trailing));
    }
    out
}
//@@MASK@@
fn validate(index: &Index, prefix_len: u64) -> R<()> {
    let hex64 = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    if !hex64(&index.prefix_sha256) {
        return Err("bad prefix checksum".into());
    }
    let (mut offset, mut prev) = (0u64, None::<&str>);
    for e in &index.entries {
        let bad = e.name.is_empty()
            || e.name.starts_with('/')
            || e.name
                .split('/')
                .any(|p| p.is_empty() || p == "." || p == "..")
            || prev.is_some_and(|p| p >= e.name.as_str())
            || e.mode > 0o7777
            || !hex64(&e.sha256)
            || e.frames.len() as u64 != e.size.div_ceil(CHUNK);
        if bad {
            return Err("bad index entry".into());
        }
        prev = Some(&e.name);
        for f in &e.frames {
            if f.offset != offset
                || f.length == 0
                || f.offset
                    .checked_add(f.length)
                    .is_none_or(|end| end > prefix_len)
            {
                return Err("bad frame position".into());
            }
            offset += f.length;
        }
    }
    if offset != prefix_len {
        return Err("frames do not cover the file".into());
    }
    Ok(())
}
/// Check the skippable frame; return the index and prefix length.
/// Reads only the end of the file.
fn parse_tail(file: &Path) -> R<(Index, u64)> {
    let mut f = io(File::open(file))?;
    let len = io(f.metadata())?.len();
    if len < 56 {
        return Err("file too short".into());
    }
    let mut trailer = [0u8; 48];
    io(f.seek(SeekFrom::Start(len - 48)))?;
    io(f.read_exact(&mut trailer))?;
    if &trailer[40..] != MARKER {
        return Err("missing index marker".into());
    }
    let index_len = u64::from_le_bytes(trailer[32..40].try_into().unwrap());
    if index_len > len - 56 {
        return Err("index length out of range".into());
    }
    let prefix_len = len - 56 - index_len;
    let mut header = [0u8; 8];
    io(f.seek(SeekFrom::Start(prefix_len)))?;
    io(f.read_exact(&mut header))?;
    if u32::from_le_bytes(header[..4].try_into().unwrap()) != MAGIC
        || u64::from(u32::from_le_bytes(header[4..].try_into().unwrap())) != index_len + 48
    {
        return Err("bad skippable frame header".into());
    }
    let mut json =
        vec![0u8; usize::try_from(index_len).map_err(|_| "index too large".to_string())?];
    io(f.read_exact(&mut json))?;
    if Sha256::digest(&json).as_slice() != &trailer[..32] {
        return Err("index checksum mismatch".into());
    }
    let index: Index = serde_json::from_slice(&json).map_err(|e| e.to_string())?;
    validate(&index, prefix_len)?;
    Ok((index, prefix_len))
}
fn decode_frame(f: &mut File, entry: &Entry, i: usize) -> R<Vec<u8>> {
    let frame = &entry.frames[i];
    let mut raw =
        vec![0u8; usize::try_from(frame.length).map_err(|_| "frame too large".to_string())?];
    io(f.seek(SeekFrom::Start(frame.offset)))?;
    io(f.read_exact(&mut raw))?;
    let data = io(zstd::stream::decode_all(&raw[..]))?;
    if data.len() as u64 != (entry.size - i as u64 * CHUNK).min(CHUNK) {
        return Err("bad frame size".into());
    }
    Ok(data)
}
fn find<'a>(index: &'a Index, name: &str) -> R<&'a Entry> {
    index
        .entries
        .iter()
        .find(|e| e.name == name)
        .ok_or_else(|| format!("no log named {}", mask(name)))
}
fn read_entry(file: &Path, entry: &Entry) -> R<Vec<u8>> {
    let mut f = io(File::open(file))?;
    let mut data = Vec::new();
    for i in 0..entry.frames.len() {
        data.extend_from_slice(&decode_frame(&mut f, entry, i)?);
    }
    if sha(&data) != entry.sha256 {
        return Err(format!("checksum mismatch for {}", mask(&entry.name)));
    }
    Ok(data)
}
pub fn pack(source: &Path, out: &Path, secrets: &[String]) -> R<Index> {
    if fs::symlink_metadata(out).is_ok() {
        return Err(format!(
            "{} already exists",
            mask(&out.display().to_string())
        ));
    }
    if !io(fs::metadata(source))?.is_dir() {
        return Err("source is not a folder".into());
    }
    let mut files = Vec::new();
    collect(source, source, &mut files)?;
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let parent = out
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    if parent != Path::new(".") && !parent.exists() {
        io(fs::create_dir_all(&parent))?;
        io(fs::set_permissions(
            &parent,
            fs::Permissions::from_mode(0o700),
        ))?;
    }
    let name = out
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "bad output name".to_string())?;
    let mut created = None;
    for n in 0..100 {
        let cand = parent.join(format!(".{name}.tmp-{}-{n}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&cand)
        {
            Ok(handle) => {
                created = Some((cand, handle));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    let (temp, mut handle) = created.ok_or_else(|| "cannot create temporary file".to_string())?;
    let result = pack_into(&files, secrets, &temp, &mut handle);
    drop(handle);
    let index = match result {
        Ok(index) => index,
        Err(e) => {
            let _ = fs::remove_file(&temp);
            return Err(e);
        }
    };
    if fs::symlink_metadata(out).is_ok() {
        let _ = fs::remove_file(&temp);
        return Err(format!(
            "{} already exists",
            mask(&out.display().to_string())
        ));
    }
    io(fs::rename(&temp, out))?;
    io(io(File::open(&parent))?.sync_all())?;
    Ok(index)
}
fn pack_into(
    files: &[(String, PathBuf)],
    secrets: &[String],
    temp: &Path,
    handle: &mut File,
) -> R<Index> {
    io(fs::set_permissions(temp, fs::Permissions::from_mode(0o600)))?;
    let (mut entries, mut offset, mut hasher) = (Vec::new(), 0u64, Sha256::new());
    for (name, path) in files {
        let meta = io(fs::metadata(path))?;
        let data = redact(&io(fs::read(path))?, secrets);
        let mut frames = Vec::new();
        for chunk in data.chunks(CHUNK as usize) {
            let mut enc = io(zstd::stream::Encoder::new(Vec::new(), 3))?;
            io(enc.include_checksum(true))?;
            io(enc.write_all(chunk))?;
            let frame = io(enc.finish())?;
            io(handle.write_all(&frame))?;
            hasher.update(&frame);
            frames.push(Frame {
                offset,
                length: frame.len() as u64,
            });
            offset += frame.len() as u64;
        }
        let mtime = match io(meta.modified())?.duration_since(UNIX_EPOCH) {
            Ok(d) => i64::try_from(d.as_secs()).unwrap_or(i64::MAX),
            Err(e) => -i64::try_from(e.duration().as_secs()).unwrap_or(i64::MAX),
        };
        entries.push(Entry {
            // The index is stored in the clear, so names are masked too.
            name: String::from_utf8_lossy(&redact(name.as_bytes(), secrets)).into_owned(),
            size: data.len() as u64,
            mode: meta.mode() & 0o7777,
            mtime,
            sha256: sha(&data),
            frames,
        });
    }
    let index = Index {
        entries,
        prefix_sha256: hex(&hasher.finalize()),
    };
    let json = serde_json::to_vec(&index).map_err(|e| e.to_string())?;
    let content_len = u32::try_from(json.len() + 48).map_err(|_| "index too large".to_string())?;
    io(handle.write_all(&MAGIC.to_le_bytes()))?;
    io(handle.write_all(&content_len.to_le_bytes()))?;
    io(handle.write_all(&json))?;
    io(handle.write_all(&Sha256::digest(&json)))?;
    io(handle.write_all(&(json.len() as u64).to_le_bytes()))?;
    io(handle.write_all(MARKER))?;
    io(handle.sync_all())?;
    for ((name, path), entry) in files.iter().zip(&index.entries) {
        if read(temp, &entry.name)? != redact(&io(fs::read(path))?, secrets) {
            return Err(format!("read-back mismatch for {}", mask(name)));
        }
    }
    Ok(index)
}
pub fn index(file: &Path) -> R<Index> {
    Ok(parse_tail(file)?.0)
}
pub fn read(file: &Path, name: &str) -> R<Vec<u8>> {
    read_entry(file, find(&index(file)?, name)?)
}
pub fn tail(file: &Path, name: &str, lines: usize) -> R<Vec<u8>> {
    let index = index(file)?;
    let entry = find(&index, name)?;
    if lines == 0 || entry.size == 0 {
        return Ok(Vec::new());
    }
    let mut f = io(File::open(file))?;
    let (mut chunks, mut newlines, mut need) = (Vec::new(), 0usize, None);
    for i in (0..entry.frames.len()).rev() {
        let data = decode_frame(&mut f, entry, i)?;
        let need =
            *need.get_or_insert(lines.saturating_add(usize::from(data.last() == Some(&b'\n'))));
        newlines += data.iter().filter(|&&b| b == b'\n').count();
        chunks.push(data);
        if newlines >= need {
            break;
        }
    }
    let data: Vec<u8> = chunks.iter().rev().flatten().copied().collect();
    let need = need.unwrap_or(0);
    if newlines < need {
        return Ok(data);
    }
    let skip = newlines - need;
    let start = data
        .iter()
        .enumerate()
        .filter(|&(_, &b)| b == b'\n')
        .nth(skip)
        .map(|(pos, _)| pos + 1)
        .unwrap_or(0);
    Ok(data[start..].to_vec())
}
pub fn verify(file: &Path) -> R<()> {
    let (index, prefix_len) = parse_tail(file)?;
    let mut f = io(File::open(file))?;
    let (mut hasher, mut left, mut buf) = (Sha256::new(), prefix_len, [0u8; 65536]);
    while left > 0 {
        let n = io(f.read(&mut buf[..left.min(65536) as usize]))?;
        if n == 0 {
            return Err("short file".into());
        }
        hasher.update(&buf[..n]);
        left -= n as u64;
    }
    if hex(&hasher.finalize()) != index.prefix_sha256 {
        return Err("prefix checksum mismatch".into());
    }
    for entry in &index.entries {
        read_entry(file, entry)?;
    }
    Ok(())
}

pub struct RunInfo {
    pub date: String,
    pub run: String,
    pub logs: usize,
    pub original: u64,
    pub packed: u64,
}

fn store() -> PathBuf {
    crate::scope::home().join("logs")
}

fn check_run(run: &str) -> R<PathBuf> {
    if run.is_empty() || run == "." || run.contains('/') || run.contains("..") {
        return Err(format!("bad run name: {}", mask(run)));
    }
    Ok(store().join(format!("{run}.h1log.zst")))
}

fn existing_run(run: &str) -> R<PathBuf> {
    let path = check_run(run)?;
    match fs::metadata(&path) {
        Ok(meta) if meta.is_file() => Ok(path),
        _ => Err(format!("no such run: {}", mask(run))),
    }
}

fn run_files() -> R<Vec<(String, PathBuf, std::time::SystemTime)>> {
    let dir = store();
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut runs = Vec::new();
    for entry in io(fs::read_dir(&dir))? {
        let entry = io(entry)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(run) = name.strip_suffix(".h1log.zst") else {
            continue;
        };
        if run.is_empty() {
            continue;
        }
        let path = entry.path();
        let meta = io(fs::metadata(&path))?;
        if meta.is_file() {
            runs.push((run.to_owned(), path, io(meta.modified())?));
        }
    }
    runs.sort_by(|a, b| a.2.cmp(&b.2).then_with(|| a.0.cmp(&b.0)));
    Ok(runs)
}

fn date_of(time: std::time::SystemTime) -> String {
    let secs = match time.duration_since(UNIX_EPOCH) {
        Ok(d) => d.as_secs() as i64,
        Err(e) => -(e.duration().as_secs() as i64),
    };
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

pub fn list() -> R<Vec<RunInfo>> {
    let mut out = Vec::new();
    for (run, path, mtime) in run_files()? {
        let index = index(&path).map_err(|e| format!("{}: {e}", mask(&run)))?;
        out.push(RunInfo {
            date: date_of(mtime),
            run: mask(&run),
            logs: index.entries.len(),
            original: index.entries.iter().map(|e| e.size).sum(),
            packed: io(fs::metadata(&path))?.len(),
        });
    }
    Ok(out)
}

fn refuse_unit() -> R<()> {
    if std::env::var_os("H1_UNIT").is_some() {
        return Err("not allowed from a unit".into());
    }
    Ok(())
}

fn env_secrets() -> Vec<String> {
    let mut secrets: Vec<String> = std::env::vars_os()
        .filter_map(|(name, value)| {
            let name = name.into_string().ok()?;
            let value = value.into_string().ok()?;
            (value.chars().count() >= 6 && crate::env::is_secret(&name, &value)).then_some(value)
        })
        .collect();
    secrets.sort();
    secrets.dedup();
    secrets
}

/// Mask printed text with the same rules used when a run is saved, so a
/// pack made before a shape was known is still covered on screen.
fn mask(text: &str) -> String {
    String::from_utf8_lossy(&redact(text.as_bytes(), &env_secrets())).into_owned()
}

fn chosen(run: Option<&str>) -> R<Vec<(String, PathBuf)>> {
    match run {
        Some(run) => Ok(vec![(run.to_owned(), existing_run(run)?)]),
        None => Ok(run_files()?
            .into_iter()
            .map(|(run, path, _)| (run, path))
            .collect()),
    }
}

pub fn search(text: &str, run: Option<&str>) -> R<Vec<String>> {
    let mut out = Vec::new();
    for (run, path) in chosen(run)? {
        let index = index(&path).map_err(|e| format!("{}: {e}", mask(&run)))?;
        for entry in &index.entries {
            let data = read_entry(&path, entry)
                .map_err(|e| format!("{} {}: {e}", mask(&run), mask(&entry.name)))?;
            for (n, line) in String::from_utf8_lossy(&data).lines().enumerate() {
                if line.contains(text) {
                    out.push(format!(
                        "{}  {}  {}: {}",
                        mask(&run),
                        mask(&entry.name),
                        n + 1,
                        mask(line)
                    ));
                }
            }
        }
    }
    Ok(out)
}

pub fn show(run: &str, log: Option<&str>, tail_lines: Option<usize>, raw: bool) -> R<Vec<u8>> {
    if raw {
        refuse_unit()?;
    }
    let path = existing_run(run)?;
    let Some(log) = log else {
        let index = index(&path).map_err(|e| format!("{}: {e}", mask(run)))?;
        let mut out = String::new();
        for entry in &index.entries {
            out.push_str(&format!("{}  {}\n", mask(&entry.name), entry.size));
        }
        return Ok(out.into_bytes());
    };
    let data = match tail_lines {
        Some(0) => Vec::new(),
        Some(lines) => tail(&path, log, lines)?,
        None => read(&path, log)?,
    };
    if raw {
        Ok(data)
    } else {
        Ok(mask(&String::from_utf8_lossy(&data)).into_bytes())
    }
}

pub fn restore(run: &str, log: Option<&str>, to: &Path) -> R<Vec<String>> {
    refuse_unit()?;
    let path = existing_run(run)?;
    let index = index(&path).map_err(|e| format!("{}: {e}", mask(run)))?;
    let selected: Vec<&Entry> = match log {
        Some(log) => vec![find(&index, log)?],
        None => index.entries.iter().collect(),
    };
    io(fs::create_dir_all(to))?;
    let root = io(fs::canonicalize(to))?;
    let mut dests = Vec::new();
    for entry in selected {
        let rel = Path::new(&entry.name);
        let safe = !rel.as_os_str().is_empty()
            && rel
                .components()
                .all(|c| matches!(c, std::path::Component::Normal(_)));
        if !safe {
            return Err(format!("refusing unsafe name: {}", mask(&entry.name)));
        }
        let dest = to.join(rel);
        if fs::symlink_metadata(&dest).is_ok() {
            return Err(format!(
                "{} already exists",
                mask(&dest.display().to_string())
            ));
        }
        dests.push((entry, dest));
    }
    let mut out = Vec::new();
    for (entry, dest) in dests {
        let parent = dest.parent().unwrap_or(to);
        io(fs::create_dir_all(parent))?;
        if !io(fs::canonicalize(parent))?.starts_with(&root) {
            return Err(format!("refusing unsafe name: {}", mask(&entry.name)));
        }
        let data = read_entry(&path, entry)?;
        let mode = entry.mode & 0o777;
        let mut file = io(OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&dest))?;
        io(file.write_all(&data))?;
        io(file.set_permissions(fs::Permissions::from_mode(mode)))?;
        let when = if entry.mtime >= 0 {
            UNIX_EPOCH + std::time::Duration::from_secs(entry.mtime as u64)
        } else {
            UNIX_EPOCH - std::time::Duration::from_secs(entry.mtime.unsigned_abs())
        };
        io(file.set_times(fs::FileTimes::new().set_modified(when)))?;
        out.push(mask(&entry.name));
    }
    Ok(out)
}

/// Indexes of the runs `want` accepts, oldest first. Nothing unpacked.
pub fn indexes(want: impl Fn(&str) -> bool) -> R<Vec<(String, Index)>> {
    refuse_unit()?;
    let mut out = Vec::new();
    for (run, path, _) in run_files()? {
        if !want(&run) {
            continue;
        }
        let index = index(&path).map_err(|e| format!("{run}: {e}"))?;
        out.push((run, index));
    }
    Ok(out)
}

/// The first bytes of one log in a run, decoding only the frames needed.
pub fn head_run(run: &str, name: &str, limit: usize) -> R<Vec<u8>> {
    refuse_unit()?;
    let path = existing_run(run)?;
    let index = index(&path).map_err(|e| format!("{run}: {e}"))?;
    let entry = find(&index, name)?;
    let mut f = io(File::open(&path))?;
    let mut data = Vec::new();
    for i in 0..entry.frames.len() {
        if data.len() >= limit {
            break;
        }
        data.extend_from_slice(&decode_frame(&mut f, entry, i)?);
    }
    data.truncate(limit);
    Ok(data)
}

pub enum Restored {
    Written,
    Same,
    Different,
}

/// Restore one exact log under `to`. A file already there with the same
/// bytes counts as restored; a different one is left alone.
pub fn restore_one(run: &str, name: &str, to: &Path) -> R<Restored> {
    refuse_unit()?;
    let path = existing_run(run)?;
    let index = index(&path).map_err(|e| format!("{run}: {e}"))?;
    let entry = find(&index, name)?;
    let rel = Path::new(&entry.name);
    let safe = !rel.as_os_str().is_empty()
        && rel
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)));
    if !safe {
        return Err(format!("refusing unsafe name: {}", entry.name));
    }
    io(fs::create_dir_all(to))?;
    let root = io(fs::canonicalize(to))?;
    let dest = to.join(rel);
    let parent = dest.parent().unwrap_or(to);
    io(fs::create_dir_all(parent))?;
    if !io(fs::canonicalize(parent))?.starts_with(&root) {
        return Err(format!("refusing unsafe name: {}", entry.name));
    }
    let data = read_entry(&path, entry)?;
    if fs::symlink_metadata(&dest).is_ok() {
        let same = fs::metadata(&dest).is_ok_and(|m| m.is_file()) && io(fs::read(&dest))? == data;
        return Ok(if same {
            Restored::Same
        } else {
            Restored::Different
        });
    }
    let mode = entry.mode & 0o777;
    let mut file = io(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&dest))?;
    io(file.write_all(&data))?;
    io(file.set_permissions(fs::Permissions::from_mode(mode)))?;
    let when = if entry.mtime >= 0 {
        UNIX_EPOCH + std::time::Duration::from_secs(entry.mtime as u64)
    } else {
        UNIX_EPOCH - std::time::Duration::from_secs(entry.mtime.unsigned_abs())
    };
    io(file.set_times(fs::FileTimes::new().set_modified(when)))?;
    Ok(Restored::Written)
}

pub fn verify_runs(run: Option<&str>) -> R<Vec<String>> {
    let mut out = Vec::new();
    for (run, path) in chosen(run)? {
        verify(&path).map_err(|e| format!("{}: {e}", mask(&run)))?;
        out.push(format!("{}: ok", mask(&run)));
    }
    Ok(out)
}

pub fn remove(runs: &[String]) -> R<Vec<String>> {
    refuse_unit()?;
    let mut names: Vec<String> = Vec::new();
    for run in runs {
        if !names.contains(run) {
            names.push(run.clone());
        }
    }
    let mut paths = Vec::new();
    for run in &names {
        paths.push(existing_run(run)?);
    }
    for path in &paths {
        io(fs::remove_file(path))?;
    }
    Ok(names.iter().map(|n| mask(n)).collect())
}

fn parse_age(value: &str) -> R<std::time::Duration> {
    let value = value.trim();
    let bad = || format!("bad age: {value} (want like 30d)");
    let unit = value.chars().last().ok_or_else(bad)?;
    let number: u64 = value[..value.len() - unit.len_utf8()]
        .parse()
        .map_err(|_| bad())?;
    let secs = match unit.to_ascii_lowercase() {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        'w' => 604_800,
        _ => return Err(bad()),
    };
    number
        .checked_mul(secs)
        .map(std::time::Duration::from_secs)
        .ok_or_else(bad)
}

fn older(mtime: std::time::SystemTime, age: std::time::Duration) -> bool {
    std::time::SystemTime::now()
        .checked_sub(age)
        .is_some_and(|cutoff| mtime < cutoff)
}

pub fn prune(older_than: &str, apply: bool) -> R<Vec<String>> {
    refuse_unit()?;
    let age = parse_age(older_than)?;
    let mut out = Vec::new();
    for (run, path, mtime) in run_files()? {
        if older(mtime, age) {
            if apply {
                io(fs::remove_file(&path))?;
            }
            out.push(mask(&run));
        }
    }
    Ok(out)
}

pub fn keep(value: &str) -> R<String> {
    refuse_unit()?;
    let value = value.trim();
    if value != "off" {
        parse_age(value)?;
    }
    io(fs::create_dir_all(store()))?;
    io(fs::write(store().join("keep"), format!("{value}\n")))?;
    Ok(format!("keep {value}"))
}

fn apply_keep() -> R<()> {
    let saved = match fs::read_to_string(store().join("keep")) {
        Ok(saved) => saved,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    };
    let saved = saved.trim();
    if saved.is_empty() || saved == "off" {
        return Ok(());
    }
    let age = parse_age(saved)?;
    for (_, path, mtime) in run_files()? {
        if older(mtime, age) {
            io(fs::remove_file(&path))?;
        }
    }
    Ok(())
}

fn ensure_private(dir: &Path) -> R<()> {
    io(fs::create_dir_all(dir))?;
    io(fs::set_permissions(dir, fs::Permissions::from_mode(0o700)))
}

fn mask_file(path: &Path, secrets: &[String], at: usize) -> R<()> {
    let data = io(fs::read(path))?;
    let masked = redact(&data, secrets);
    if masked == data {
        return Ok(());
    }
    let mode = io(fs::metadata(path))?.mode() & 0o7777;
    let parent = path
        .parent()
        .ok_or_else(|| "log file has no folder".to_string())?;
    let mut created = None;
    for n in 0..100 {
        let cand = parent.join(format!(".mask-{}-{at}-{n}", std::process::id()));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&cand)
        {
            Ok(handle) => {
                created = Some((cand, handle));
                break;
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    let (temp, mut handle) = created.ok_or_else(|| "cannot create temporary file".to_string())?;
    let result = io(handle.write_all(&masked))
        .and_then(|()| io(handle.set_permissions(fs::Permissions::from_mode(mode))))
        .and_then(|()| io(handle.sync_all()));
    drop(handle);
    let result = result.and_then(|()| io(fs::rename(&temp, path)));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Mask a finished run's files where they sit, then move the folder to
/// pending, where pack_pending picks it up. A pending folder is always
/// already masked.
pub fn retire(units_dir: &Path, scope_name: &str, secrets: &[String]) -> R<()> {
    if scope_name.is_empty() || scope_name == "." || scope_name == ".." || scope_name.contains('/')
    {
        return Err(format!("bad scope name: {}", mask(scope_name)));
    }
    match fs::read_dir(units_dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
        Ok(mut entries) => {
            if entries.next().is_none() {
                return Ok(());
            }
        }
    }
    let mut files = Vec::new();
    collect(units_dir, units_dir, &mut files)?;
    for (at, (_, path)) in files.iter().enumerate() {
        mask_file(path, secrets, at)?;
    }
    let pending = store().join("pending");
    ensure_private(&store())?;
    ensure_private(&pending)?;
    let secs = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    for n in 0.. {
        let name = if n == 0 {
            format!("{scope_name}-{secs}")
        } else {
            format!("{scope_name}-{secs}-{n}")
        };
        let target = pending.join(name);
        if fs::symlink_metadata(&target).is_err() {
            return io(fs::rename(units_dir, &target));
        }
    }
    unreachable!()
}

fn stale_pid(name: &str) -> Option<u32> {
    let rest = name.strip_prefix('.')?;
    let (_, tail) = rest.rsplit_once(".h1log.zst.tmp-")?;
    let mut parts = tail.split('-');
    let pid = parts.next()?.parse().ok()?;
    parts.next()?.parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some(pid)
}

/// Pack every pending run into the store. Runs on the caller's thread,
/// never the daemon core loop; a second caller returns at once.
pub fn pack_pending() {
    let pending = store().join("pending");
    if let Err(e) = ensure_private(&store()).and_then(|()| ensure_private(&pending)) {
        eprintln!("h1 logs: {e}");
        return;
    }
    let lock = match OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(pending.join(".lock"))
    {
        Ok(file) => file,
        Err(e) => {
            eprintln!("h1 logs: {e}");
            return;
        }
    };
    match lock.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return,
        Err(e) => {
            eprintln!("h1 logs: {e}");
            return;
        }
    }
    if let Ok(entries) = fs::read_dir(store()) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(stale_pid) else {
                continue;
            };
            if !Path::new(&format!("/proc/{pid}")).exists()
                && let Err(e) = fs::remove_file(entry.path())
            {
                eprintln!(
                    "h1 logs: removing {}: {e}",
                    mask(&entry.path().display().to_string())
                );
            }
        }
    }
    let mut runs: Vec<(String, PathBuf)> = match fs::read_dir(&pending) {
        Ok(entries) => entries
            .flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                Some((name, entry.path()))
            })
            .collect(),
        Err(e) => {
            eprintln!("h1 logs: {e}");
            return;
        }
    };
    runs.sort();
    for (run, folder) in runs {
        let out = match check_run(&run) {
            Ok(path) => path,
            Err(e) => {
                eprintln!("h1 logs: {e}");
                continue;
            }
        };
        if out.is_file() && verify(&out).is_ok() {
            if let Err(e) = fs::remove_dir_all(&folder) {
                eprintln!(
                    "h1 logs: removing {}: {e}",
                    mask(&folder.display().to_string())
                );
            }
            continue;
        }
        match pack(&folder, &out, &[]) {
            Ok(_) => {
                if let Err(e) = fs::remove_dir_all(&folder) {
                    eprintln!(
                        "h1 logs: removing {}: {e}",
                        mask(&folder.display().to_string())
                    );
                }
                if let Err(e) = apply_keep() {
                    eprintln!("h1 logs: {e}");
                }
            }
            Err(e) => eprintln!("h1 logs: packing {}: {e}", mask(&run)),
        }
    }
    drop(lock);
}

pub fn import(dir: &Path) -> R<String> {
    if !io(fs::metadata(dir))?.is_dir() {
        return Err(format!(
            "{} is not a folder",
            mask(&dir.display().to_string())
        ));
    }
    let name = match dir.file_name().and_then(|n| n.to_str()) {
        Some(name) if name != "." && name != ".." => name.to_owned(),
        _ => io(fs::canonicalize(dir))?
            .file_name()
            .and_then(|n| n.to_str().map(str::to_owned))
            .ok_or_else(|| format!("bad folder name: {}", mask(&dir.display().to_string())))?,
    };
    let out = check_run(&name)?;
    pack(dir, &out, &env_secrets())?;
    apply_keep()?;
    Ok(mask(&name))
}
