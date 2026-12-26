use crate::frame::{self, FRAME_HEADER};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub number: u64,
    pub count: u32,
    pub body: Vec<u8>,
}

pub struct Log {
    file: File,
    len: u64,
    failed: bool,
}

fn parse(bytes: &[u8]) -> (Vec<Entry>, u64) {
    let header = FRAME_HEADER as usize;
    let mut entries = Vec::new();
    let mut offset = 0usize;
    while bytes.len() - offset >= header {
        let Some((number, count, body_len, body_crc)) =
            frame::parse_log_header(&bytes[offset..offset + header])
        else {
            break;
        };
        let body_len = body_len as usize;
        if body_len > bytes.len() - offset - header {
            break;
        }
        let body = &bytes[offset + header..offset + header + body_len];
        if frame::crc32c(body) != body_crc {
            break;
        }
        entries.push(Entry {
            number,
            count,
            body: body.to_vec(),
        });
        offset += header + body_len;
    }
    (entries, offset as u64)
}

fn sync_parent(path: &Path) -> io::Result<()> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    File::open(parent)?.sync_all()
}

impl Log {
    pub fn open(path: impl AsRef<Path>) -> io::Result<(Log, Vec<Entry>)> {
        let path = path.as_ref();
        let existed = path.try_exists()?;
        let file = OpenOptions::new().append(true).create(true).open(path)?;
        if !existed {
            file.sync_data()?;
            sync_parent(path)?;
        }
        let bytes = fs::read(path)?;
        let (entries, good_len) = parse(&bytes);
        if good_len < bytes.len() as u64 {
            file.set_len(good_len)?;
            file.sync_all()?;
        }
        Ok((
            Log {
                file,
                len: good_len,
                failed: false,
            },
            entries,
        ))
    }

    pub fn read(path: impl AsRef<Path>) -> io::Result<Vec<Entry>> {
        Ok(parse(&fs::read(path.as_ref())?).0)
    }

    /// When a file holds bytes that no longer read back, such as a torn or
    /// overwritten record: how many bytes from its start still do.
    pub fn torn(path: impl AsRef<Path>) -> io::Result<Option<u64>> {
        let bytes = fs::read(path.as_ref())?;
        let good = parse(&bytes).1;
        Ok((good < bytes.len() as u64).then_some(good))
    }

    pub fn append(&mut self, number: u64, count: u32, body: &[u8]) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("log append failed earlier"));
        }
        if body.len() > u32::MAX as usize {
            self.failed = true;
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "log body too large",
            ));
        }
        let mut buf = Vec::with_capacity(FRAME_HEADER as usize + body.len());
        frame::encode_log(&mut buf, number, count, body);
        match self.file.write(&buf) {
            Ok(n) if n == buf.len() => {
                self.len += buf.len() as u64;
                Ok(())
            }
            Ok(_) => {
                self.failed = true;
                Err(io::Error::new(io::ErrorKind::WriteZero, "short log write"))
            }
            Err(error) => {
                self.failed = true;
                Err(error)
            }
        }
    }

    pub fn sync(&mut self) -> io::Result<()> {
        let result = self.file.sync_data();
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}
