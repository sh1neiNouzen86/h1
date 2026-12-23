use crate::frame::{self, Damage, Disk, Header, Kind, Load};
use crate::search::{Segment, Tails};
use crate::{Error, Options, codec::Codec, state::State};
use std::fs::{self, File, OpenOptions};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::{io, sync::Arc};
pub(crate) struct FileTails(pub(crate) File);
impl Tails for FileTails {
    fn read(&self, offset: u64, out: &mut [u8]) -> io::Result<()> {
        self.0.read_exact_at(out, offset)
    }
}
pub(crate) struct Active {
    pub file: File,
    pub number: u32,
    pub len: u64,
    pub seg: usize,
}
pub(crate) struct Opened {
    pub codec: Codec,
    pub state: State,
    pub active: Active,
    pub disk: Disk,
    pub _lock: File,
    pub damage: Vec<Damage>,
    pub commit: u64,
    pub seed: u64,
}
pub(crate) fn create_segment(
    dir: &Path,
    number: u32,
    codec: &Codec,
    seed: u64,
    disk: &mut Disk,
    state: &mut State,
) -> io::Result<Active> {
    let (dim, bits, d) = (codec.dim, codec.bits, codec.d);
    let header = Header {
        dim,
        bits,
        seed,
        number,
        generation: 0,
        replaces: Vec::new(),
        centroid: vec![0.0; d],
        len: frame::header_len(dim, 0),
    };
    let mut buf = Vec::new();
    frame::encode_header(&mut buf, &header);
    let path = dir.join(frame::segment_name(number, 0));
    let file = disk.create_new(&path)?;
    disk.append(&file, &buf)?;
    disk.sync_data(&file)?;
    disk.sync_dir(dir)?;
    let tails = Arc::new(FileTails(File::open(&path)?)) as Arc<dyn Tails>;
    let centroid = codec.zero_centroid();
    let seg = state.add_segment(Segment {
        centroid,
        tails,
        number,
        generation: 0,
    });
    let len = header.len;
    Ok(Active {
        file,
        number,
        len,
        seg,
    })
}
pub(crate) fn open(dir: &Path, o: &Options) -> Result<Opened, Error> {
    let mut disk = Disk::new(o.fault.clone());
    disk.create_dir_all(dir)?;
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(false);
    let lock = opts.open(dir.join("lock"))?;
    lock.try_lock().map_err(|_| Error::Locked)?;
    let mut files: Vec<(u32, u32, PathBuf)> = Vec::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        match e.file_name().to_str() {
            Some(s) if s.ends_with(".tmp") => disk.remove(&e.path())?,
            Some(s) => files.extend(frame::parse_segment_name(s).map(|p| (p.0, p.1, e.path()))),
            None => {}
        }
    }
    files.sort();
    let mut kept = Vec::new();
    for i in 0..files.len() {
        match files.get(i + 1) {
            Some(next) if next.0 == files[i].0 => disk.remove(&files[i].2)?,
            _ => kept.push(files[i].clone()),
        }
    }
    let highest = kept.last().map(|f| f.0);
    let mut loaded = Vec::new();
    for (i, (number, _, path)) in kept.iter().enumerate() {
        match frame::load(path, i + 1 == kept.len(), o.dim, o.bits)? {
            Load::Mismatch(m) => return Err(Error::Mismatch(m)),
            Load::Loaded(l) => loaded.push((*number, path.clone(), l, None)),
        }
    }
    let headers = loaded.iter().filter_map(|f| f.2.header.as_ref());
    let seed = headers.map(|h| h.seed).next().unwrap_or(o.seed);
    let codec = Codec::new(o.dim, o.bits, seed);
    let (d, x) = (codec.d, codec.bits.extra_len(codec.d));
    let mut state = State::default();
    let mut commit = 0;
    let mut damage = Vec::new();
    use Kind::{Delete, Log, Rows, Tags};
    let rh = frame::decode_rows_head;
    let th = frame::decode_tags_head;
    let dh = frame::decode_delete_head;
    for (_, path, l, seg_slot) in &mut loaded {
        damage.append(&mut l.damage);
        let Some(header) = &l.header else { continue };
        let tails = Arc::new(FileTails(File::open(path)?)) as Arc<dyn Tails>;
        let centroid = codec.centroid(header.centroid.clone());
        let seg = state.add_segment(Segment {
            centroid,
            tails,
            number: header.number,
            generation: header.generation,
        });
        *seg_slot = Some(seg);
        for f in &l.frames {
            commit = commit.max(f.commit);
            let (n, h, t) = (f.rows as usize, &f.head, f.tail_offset);
            match f.kind {
                Rows => {
                    let rows = rh(h, n, d).unwrap_or_default();
                    for (i, r) in rows.iter().enumerate() {
                        state.add_row(seg, r, t + i as u64 * x as u64, d, x);
                    }
                }
                Tags => {
                    for e in th(h, n).unwrap_or_default() {
                        state.set_tags(e.key, e.tags);
                    }
                }
                Delete => {
                    for k in dh(h, n).unwrap_or_default() {
                        state.delete(k);
                    }
                }
                Log => {}
            }
        }
    }
    let mut active = None;
    if let Some((number, path, l, seg)) = loaded.last() {
        if let Some(header) = &l.header {
            let file = disk.open_append(path)?;
            if fs::metadata(path)?.len() > l.good_len {
                disk.truncate(&file, l.good_len)?;
                disk.sync_data(&file)?;
            }
            if header.centroid.iter().all(|x| *x == 0.0)
                && let Some(seg) = seg
            {
                let (number, len, seg) = (*number, l.good_len, *seg);
                active = Some(Active {
                    file,
                    number,
                    len,
                    seg,
                });
            }
        } else if fs::metadata(path)?.len() < frame::header_len(o.dim, 0) {
            disk.remove(path)?;
        }
    }
    let number = highest.map_or(1, |n| n + 1);
    let active = match active {
        Some(a) => a,
        None => create_segment(dir, number, &codec, seed, &mut disk, &mut state)?,
    };
    Ok(Opened {
        codec,
        state,
        active,
        disk,
        _lock: lock,
        damage,
        commit,
        seed,
    })
}
