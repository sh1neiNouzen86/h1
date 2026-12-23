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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Bits;
    use crate::frame::header_len;

    #[test]
    fn build_offsets_and_survivors() {
        let d = 64;
        let header = Header {
            dim: d,
            bits: Bits::Five,
            seed: 1,
            number: 1,
            generation: 0,
            replaces: Vec::new(),
            centroid: vec![0.0; d],
            len: header_len(d, 0),
        };
        let tags = [
            TagHead {
                key: 1,
                tags: [1, 2, 3, 4],
            },
            TagHead {
                key: 2,
                tags: [5, 6, 7, 8],
            },
        ];
        let deletes = [99];
        let extra_len = Bits::Five.extra_len(d);
        let rows: Vec<(HeadRow, Vec<u8>)> = (0..1500u64)
            .map(|i| {
                let mut extra = vec![0u8; extra_len];
                extra[0] = i as u8;
                if extra_len > 1 {
                    extra[1] = (i >> 8) as u8;
                }
                (
                    HeadRow {
                        key: i,
                        hash: i,
                        at: crate::Ref::default(),
                        time: 0,
                        tags: [0; 4],
                        f1: 0.0,
                        e1: 0.0,
                        f5: 0.0,
                        cx: 0.0,
                        bits: vec![i],
                    },
                    extra,
                )
            })
            .collect();
        let (buf, offsets) = build_file(&header, &tags, &deletes, &rows, 7, d);
        assert_eq!(offsets.len(), rows.len());
        for (row, offset) in rows.iter().zip(&offsets) {
            let start = *offset as usize;
            assert_eq!(&buf[start..start + row.1.len()], &row.1[..]);
        }
        let mut head = Vec::new();
        encode_tags(
            &mut head,
            &[
                TagHead {
                    key: 1,
                    tags: [1; 4],
                },
                TagHead {
                    key: 2,
                    tags: [2; 4],
                },
                TagHead {
                    key: 3,
                    tags: [3; 4],
                },
            ],
            1,
            true,
        );
        let first = Frame {
            kind: Kind::Tags,
            rows: 3,
            commit: 1,
            last: true,
            offset: 0,
            head: head[64..112].to_vec(),
            tail_offset: 0,
            tail_len: 0,
        };
        let mut head = Vec::new();
        encode_delete(&mut head, &[1], 2, true);
        let second = Frame {
            kind: Kind::Delete,
            rows: 1,
            commit: 2,
            last: true,
            offset: 0,
            head: head[64..72].to_vec(),
            tail_offset: 0,
            tail_len: 0,
        };
        let mut head = Vec::new();
        encode_tags(
            &mut head,
            &[TagHead {
                key: 2,
                tags: [9; 4],
            }],
            3,
            true,
        );
        let third = Frame {
            kind: Kind::Tags,
            rows: 1,
            commit: 3,
            last: true,
            offset: 0,
            head: head[64..80].to_vec(),
            tail_offset: 0,
            tail_len: 0,
        };
        let older: HashSet<u64> = [1, 2].into_iter().collect();
        let (tags, deletes) = survivors(&[first, second, third], &older);
        assert_eq!(tags.len(), 1);
        assert_eq!(tags[0].key, 2);
        assert_eq!(tags[0].tags, [9; 4]);
        assert_eq!(deletes, vec![1]);
    }
}
