use std::collections::{HashMap, HashSet};

use crate::frame::{
    Frame, HeadRow, Header, Kind, RowHead, TagHead, decode_delete_head, decode_tags_head,
    encode_delete, encode_header, encode_rows, encode_tags,
};

enum Last {
    Tags(TagHead),
    Delete,
}

pub(crate) fn survivors(frames: &[Frame], older: &HashSet<u64>) -> (Vec<TagHead>, Vec<u64>) {
    let mut last: HashMap<u64, (usize, Last)> = HashMap::new();
    let mut seq = 0usize;
    for frame in frames {
        match &frame.kind {
            Kind::Tags => {
                if let Some(entries) = decode_tags_head(&frame.head, frame.rows as usize) {
                    for entry in entries {
                        let key = entry.key;
                        last.insert(key, (seq, Last::Tags(entry)));
                        seq += 1;
                    }
                }
            }
            Kind::Delete => {
                if let Some(keys) = decode_delete_head(&frame.head, frame.rows as usize) {
                    for key in keys {
                        last.insert(key, (seq, Last::Delete));
                        seq += 1;
                    }
                }
            }
            _ => {}
        }
    }
    let mut kept: Vec<(usize, u64, Last)> = last
        .into_iter()
        .filter(|(key, _)| older.contains(key))
        .map(|(key, (seq, entry))| (seq, key, entry))
        .collect();
    kept.sort_by_key(|(seq, _, _)| *seq);
    let mut tags = Vec::new();
    let mut deletes = Vec::new();
    for (_, key, entry) in kept {
        match entry {
            Last::Tags(tag) => tags.push(tag),
            Last::Delete => deletes.push(key),
        }
    }
    (tags, deletes)
}

pub(crate) fn build_file(
    header: &Header,
    tags: &[TagHead],
    deletes: &[u64],
    rows: &[(HeadRow, Vec<u8>)],
    commit: u64,
    d: usize,
) -> (Vec<u8>, Vec<u64>) {
    let mut buf = Vec::new();
    encode_header(&mut buf, header);
    if !tags.is_empty() {
        encode_tags(&mut buf, tags, commit, true);
    }
    if !deletes.is_empty() {
        encode_delete(&mut buf, deletes, commit, true);
    }
    let extra_len = header.bits.extra_len(d);
    let mut offsets = Vec::with_capacity(rows.len());
    for chunk in rows.chunks(1024) {
        let head_len = 64 + chunk.len() * (56 + d / 8);
        let extra_start = buf.len() + head_len;
        for i in 0..chunk.len() {
            offsets.push((extra_start + i * extra_len) as u64);
        }
        let heads: Vec<RowHead> = chunk
            .iter()
            .map(|(row, extra)| RowHead {
                key: row.key,
                hash: row.hash,
                at: row.at,
                time: row.time,
                tags: row.tags,
                f1: row.f1,
                e1: row.e1,
                f5: row.f5,
                cx: row.cx,
                bits: &row.bits,
                extra,
            })
            .collect();
        encode_rows(&mut buf, &heads, d, header.bits, commit, true);
    }
    (buf, offsets)
}
