//! The `.fpak` container (runtime-io-and-packaging.md: container format): what packaged builds
//! load cooked content from.
//!
//! ```text
//! offset 0     header (128 bytes): magic, version, priority, alignment, TOC location + BLAKE3,
//!              and the BLAKE3 of those 64 bytes (any damaged header field is detected)
//! aligned      chunks, each at a multiple of `alignment` (4 KiB): zstd, GDeflate or stored
//! aligned      table of contents: fixed 96-byte entries sorted by GUID (binary search)
//! ```
//!
//! - Every entry records the chunk's offset, stored and uncompressed sizes, compression and the
//!   BLAKE3 hash of its uncompressed bytes; reads verify it. The header holds the TOC's hash.
//! - The content manifest (names, kinds, startup map) is a chunk too (GUID nil, kind
//!   [`MANIFEST_KIND`]).
//! - **Mount priority:** [`PakSource`] mounts every pak of a directory; for an asset in several,
//!   the highest priority wins, so a patch pak (only changed assets, higher priority) overrides
//!   the base without rewriting it.
//! - Everything read from disk is validated before use: a corrupt or truncated file is an error,
//!   never a panic or an out-of-bounds read.
//!
//! The writer is `fe_cook::pak` (tool builds); [`encode_header`] and [`encode_entry`] are the
//! single definition of the layout both sides use.

use std::fs::File;
use std::path::{Path, PathBuf};

use fe_asset::Guid;
use fe_asset::manifest::{AssetKind, ContentManifest};

use std::sync::Arc;

use crate::sched::{IoFile, IoPriority, IoScheduler, ReadRequest};
use crate::source::LoadDone;
use crate::{AssetSource, Cooked, IoError};

/// File extension of containers.
pub const EXTENSION: &str = "fpak";
pub const MAGIC: [u8; 8] = *b"FEPAK\0\0\0";
pub const VERSION: u32 = 1;
pub const HEADER_SIZE: usize = 128;
pub const ENTRY_SIZE: usize = 96;
/// Chunk alignment (unbuffered I/O and DirectStorage, M3.7).
pub const ALIGNMENT: u64 = 4096;
/// Kind code of the manifest chunk (GUID nil).
pub const MANIFEST_KIND: u8 = 255;
/// Largest uncompressed chunk accepted (guards allocations against corrupt sizes).
pub const MAX_CHUNK: u64 = 1 << 32;

/// How a chunk is stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    Stored,
    Zstd,
    /// GPU-bound data: DirectStorage decompresses it on the GPU; [`crate::gdeflate`] on the
    /// CPU otherwise.
    GDeflate,
}

impl Compression {
    pub const fn code(self) -> u8 {
        match self {
            Compression::Stored => 0,
            Compression::Zstd => 1,
            Compression::GDeflate => 2,
        }
    }

    pub const fn from_code(code: u8) -> Option<Compression> {
        match code {
            0 => Some(Compression::Stored),
            1 => Some(Compression::Zstd),
            2 => Some(Compression::GDeflate),
            _ => None,
        }
    }
}

/// The kind code of an asset kind in entries.
pub const fn kind_code(kind: AssetKind) -> u8 {
    match kind {
        AssetKind::Map => 1,
        AssetKind::Shader => 2,
        AssetKind::Font => 3,
        AssetKind::Mesh => 4,
        AssetKind::Material => 5,
        AssetKind::Texture => 6,
        AssetKind::Scene => 7,
    }
}

const fn kind_from_code(code: u8) -> Option<AssetKind> {
    match code {
        1 => Some(AssetKind::Map),
        2 => Some(AssetKind::Shader),
        3 => Some(AssetKind::Font),
        4 => Some(AssetKind::Mesh),
        5 => Some(AssetKind::Material),
        6 => Some(AssetKind::Texture),
        7 => Some(AssetKind::Scene),
        _ => None,
    }
}

/// The fixed-size header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Higher wins when paks hold the same asset (patches above their base).
    pub priority: u32,
    pub alignment: u32,
    pub entry_count: u32,
    pub toc_offset: u64,
    pub toc_hash: [u8; 32],
}

/// One table-of-contents entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    pub guid: Guid,
    /// [`kind_code`] or [`MANIFEST_KIND`].
    pub kind: u8,
    pub compression: Compression,
    pub offset: u64,
    /// Bytes in the file.
    pub stored_size: u64,
    /// Bytes after decompression.
    pub size: u64,
    /// BLAKE3 of the uncompressed bytes.
    pub hash: [u8; 32],
}

fn put_u32(out: &mut [u8], at: usize, v: u32) {
    out[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn put_u64(out: &mut [u8], at: usize, v: u64) {
    out[at..at + 8].copy_from_slice(&v.to_le_bytes());
}

fn get_u32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

fn get_u64(b: &[u8], at: usize) -> u64 {
    let mut v = [0u8; 8];
    v.copy_from_slice(&b[at..at + 8]);
    u64::from_le_bytes(v)
}

/// The header's bytes (reserved bytes zero).
pub fn encode_header(h: &Header) -> [u8; HEADER_SIZE] {
    let mut out = [0u8; HEADER_SIZE];
    out[..8].copy_from_slice(&MAGIC);
    put_u32(&mut out, 8, VERSION);
    put_u32(&mut out, 12, h.priority);
    put_u32(&mut out, 16, h.alignment);
    put_u32(&mut out, 20, h.entry_count);
    put_u64(&mut out, 24, h.toc_offset);
    out[32..64].copy_from_slice(&h.toc_hash);
    let checksum = *blake3::hash(&out[..64]).as_bytes();
    out[64..96].copy_from_slice(&checksum);
    out
}

/// An entry's bytes (reserved bytes zero).
pub fn encode_entry(e: &Entry) -> [u8; ENTRY_SIZE] {
    let mut out = [0u8; ENTRY_SIZE];
    out[..16].copy_from_slice(e.guid.as_bytes());
    out[16] = e.kind;
    out[17] = e.compression.code();
    put_u64(&mut out, 24, e.offset);
    put_u64(&mut out, 32, e.stored_size);
    put_u64(&mut out, 40, e.size);
    out[48..80].copy_from_slice(&e.hash);
    out
}

fn corrupt(path: &Path, what: impl std::fmt::Display) -> IoError {
    IoError::Cooked {
        origin: path.display().to_string(),
        error: format!("corrupt container: {what}"),
    }
}

fn decode_header(path: &Path, b: &[u8]) -> Result<Header, IoError> {
    if b.len() < HEADER_SIZE || b[..8] != MAGIC {
        return Err(corrupt(path, "not an .fpak file"));
    }
    if blake3::hash(&b[..64]).as_bytes() != &b[64..96] {
        return Err(corrupt(path, "header checksum mismatch"));
    }
    let version = get_u32(b, 8);
    if version != VERSION {
        return Err(IoError::Cooked {
            origin: path.display().to_string(),
            error: format!("container version {version}, runtime reads {VERSION} (repackage)"),
        });
    }
    let mut toc_hash = [0u8; 32];
    toc_hash.copy_from_slice(&b[32..64]);
    Ok(Header {
        priority: get_u32(b, 12),
        alignment: get_u32(b, 16),
        entry_count: get_u32(b, 20),
        toc_offset: get_u64(b, 24),
        toc_hash,
    })
}

fn decode_entry(path: &Path, b: &[u8]) -> Result<Entry, IoError> {
    let mut guid = [0u8; 16];
    guid.copy_from_slice(&b[..16]);
    let mut hash = [0u8; 32];
    hash.copy_from_slice(&b[48..80]);
    let compression = Compression::from_code(b[17])
        .ok_or_else(|| corrupt(path, format!("unknown compression {}", b[17])))?;
    Ok(Entry {
        guid: Guid::from_bytes(guid),
        kind: b[16],
        compression,
        offset: get_u64(b, 24),
        stored_size: get_u64(b, 32),
        size: get_u64(b, 40),
        hash,
    })
}

/// Reads `len` bytes at `offset` without moving a shared cursor (safe from many threads).
fn read_at(file: &File, offset: u64, len: usize) -> std::io::Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    let mut done = 0;
    while done < len {
        #[cfg(windows)]
        let n =
            std::os::windows::fs::FileExt::seek_read(file, &mut buf[done..], offset + done as u64)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(file, &mut buf[done..], offset + done as u64)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        done += n;
    }
    Ok(buf)
}

/// One open container.
#[derive(Debug)]
pub struct PakFile {
    path: PathBuf,
    file: File,
    header: Header,
    /// Sorted by GUID.
    entries: Vec<Entry>,
    manifest: ContentManifest,
    /// The same file opened by an I/O scheduler (asynchronous reads).
    io: Option<Arc<IoFile>>,
}

impl PakFile {
    /// Opens and validates a container: header, TOC hash, entry bounds and order, manifest.
    pub fn open(path: &Path) -> Result<PakFile, IoError> {
        let read_error = |e: std::io::Error| IoError::Read {
            origin: path.display().to_string(),
            error: e.to_string(),
        };
        let file = File::open(path).map_err(read_error)?;
        let len = file.metadata().map_err(read_error)?.len();
        let head = read_at(&file, 0, HEADER_SIZE.min(len as usize)).map_err(read_error)?;
        let header = decode_header(path, &head)?;
        let toc_len = u64::from(header.entry_count) * ENTRY_SIZE as u64;
        if header.alignment == 0
            || header.toc_offset < HEADER_SIZE as u64
            || header
                .toc_offset
                .checked_add(toc_len)
                .is_none_or(|end| end > len)
        {
            return Err(corrupt(path, "table of contents out of bounds"));
        }
        let toc = read_at(&file, header.toc_offset, toc_len as usize).map_err(read_error)?;
        if *blake3::hash(&toc).as_bytes() != header.toc_hash {
            return Err(corrupt(path, "table of contents hash mismatch"));
        }
        let mut entries = Vec::with_capacity(header.entry_count as usize);
        for raw in toc.as_chunks::<ENTRY_SIZE>().0 {
            let e = decode_entry(path, raw)?;
            let in_bounds = e
                .offset
                .checked_add(e.stored_size)
                .is_some_and(|end| e.offset >= HEADER_SIZE as u64 && end <= header.toc_offset);
            if !in_bounds || e.size > MAX_CHUNK || e.stored_size > MAX_CHUNK {
                return Err(corrupt(path, format!("chunk {} out of bounds", e.guid)));
            }
            if e.compression == Compression::Stored && e.stored_size != e.size {
                return Err(corrupt(
                    path,
                    format!("stored chunk {} has two sizes", e.guid),
                ));
            }
            if e.kind != MANIFEST_KIND && kind_from_code(e.kind).is_none() {
                return Err(corrupt(
                    path,
                    format!("chunk {} has unknown kind {}", e.guid, e.kind),
                ));
            }
            if let Some(prev) = entries.last()
                && e.guid.as_bytes() <= Entry::guid_bytes(prev)
            {
                return Err(corrupt(path, "entries are not sorted by GUID"));
            }
            entries.push(e);
        }
        let mut pak = PakFile {
            path: path.to_path_buf(),
            file,
            header,
            entries,
            manifest: empty_manifest(),
            io: None,
        };
        let manifest_entry = *pak
            .find(Guid::NIL)
            .filter(|e| e.kind == MANIFEST_KIND)
            .ok_or_else(|| corrupt(path, "no manifest chunk"))?;
        let text = pak.read_entry(&manifest_entry)?;
        let text = String::from_utf8(text).map_err(|_| corrupt(path, "manifest is not UTF-8"))?;
        pak.manifest = ContentManifest::parse(&text).map_err(|e| IoError::Cooked {
            origin: path.display().to_string(),
            error: format!("invalid manifest: {e}"),
        })?;
        Ok(pak)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn header(&self) -> &Header {
        &self.header
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn manifest(&self) -> &ContentManifest {
        &self.manifest
    }

    /// The entry of `guid`, if this container holds it.
    pub fn find(&self, guid: Guid) -> Option<&Entry> {
        self.entries
            .binary_search_by(|e| Entry::guid_bytes(e).cmp(guid.as_bytes()))
            .ok()
            .map(|i| &self.entries[i])
    }

    /// Reads, decompresses and verifies one chunk.
    pub fn read_entry(&self, e: &Entry) -> Result<Vec<u8>, IoError> {
        let origin = format!("{}:{}", self.path.display(), e.guid);
        let stored =
            read_at(&self.file, e.offset, e.stored_size as usize).map_err(|err| IoError::Read {
                origin: origin.clone(),
                error: err.to_string(),
            })?;
        finish_chunk(&origin, e, stored, false)
    }
}

/// Decompresses (unless `decompressed`: DirectStorage already did) and verifies a chunk.
fn finish_chunk(
    origin: &str,
    e: &Entry,
    stored: Vec<u8>,
    decompressed: bool,
) -> Result<Vec<u8>, IoError> {
    let origin = || origin.to_owned();
    let bytes =
        match e.compression {
            _ if decompressed => stored,
            Compression::Stored => stored,
            Compression::Zstd => {
                zstd::bulk::decompress(&stored, e.size as usize).map_err(|err| IoError::Cooked {
                    origin: origin(),
                    error: format!("corrupt container: zstd: {err}"),
                })?
            }
            Compression::GDeflate => crate::gdeflate::decompress(&stored, e.size as usize)
                .map_err(|err| IoError::Cooked {
                    origin: origin(),
                    error: format!("corrupt container: {err}"),
                })?,
        };
    if bytes.len() as u64 != e.size || *blake3::hash(&bytes).as_bytes() != e.hash {
        return Err(IoError::Cooked {
            origin: origin(),
            error: "corrupt container: chunk hash mismatch".into(),
        });
    }
    fe_core::stat_add!("io.bytes_read", e.stored_size as i64);
    Ok(bytes)
}

impl Entry {
    fn guid_bytes(&self) -> &[u8; 16] {
        self.guid.as_bytes()
    }
}

fn empty_manifest() -> ContentManifest {
    ContentManifest {
        format_version: fe_asset::manifest::FORMAT_VERSION,
        project: String::new(),
        project_guid: Guid::NIL,
        platform: String::new(),
        config: String::new(),
        startup_map: String::new(),
        assets: Vec::new(),
    }
}

/// Every container of a content directory, mounted by priority: an asset comes from the
/// highest-priority pak that holds it. The manifest is the union of theirs (a higher priority
/// replaces an entry with the same GUID; the startup map comes from the highest).
#[derive(Debug)]
pub struct PakSource {
    /// Highest priority first.
    paks: Vec<PakFile>,
    manifest: ContentManifest,
    scheduler: Option<Arc<IoScheduler>>,
}

impl PakSource {
    /// Routes every container read through `scheduler` (priorities, deadlines, cancellation;
    /// DirectStorage decompresses GDeflate chunks).
    pub fn use_scheduler(&mut self, scheduler: Arc<IoScheduler>) -> Result<(), IoError> {
        for pak in &mut self.paks {
            pak.io = Some(scheduler.open(&pak.path)?);
        }
        self.scheduler = Some(scheduler);
        Ok(())
    }

    /// The scheduler container reads go through, if any.
    pub fn scheduler(&self) -> Option<&Arc<IoScheduler>> {
        self.scheduler.as_ref()
    }

    fn locate(&self, guid: Guid, kind: AssetKind) -> Result<(&PakFile, Entry), IoError> {
        for pak in &self.paks {
            if let Some(entry) = pak.find(guid) {
                if entry.kind != kind_code(kind) {
                    return Err(corrupt(
                        pak.path(),
                        format!("chunk {guid} has another kind"),
                    ));
                }
                return Ok((pak, *entry));
            }
        }
        Err(IoError::NotFound(guid.to_string()))
    }
    /// Mounts every `.fpak` in `dir`. Two containers of the same priority are an error (their
    /// order would be arbitrary).
    pub fn mount_dir(dir: &Path) -> Result<PakSource, IoError> {
        let read_error = |e: std::io::Error| IoError::Read {
            origin: dir.display().to_string(),
            error: e.to_string(),
        };
        let mut paths: Vec<PathBuf> = std::fs::read_dir(dir)
            .map_err(read_error)?
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == EXTENSION))
            .collect();
        paths.sort();
        if paths.is_empty() {
            return Err(IoError::NotFound(format!(
                "no .{EXTENSION} in {}",
                dir.display()
            )));
        }
        let paks = paths
            .iter()
            .map(|p| PakFile::open(p))
            .collect::<Result<Vec<_>, _>>()?;
        PakSource::mount(paks)
    }

    /// Mounts open containers.
    pub fn mount(mut paks: Vec<PakFile>) -> Result<PakSource, IoError> {
        paks.sort_by_key(|p| std::cmp::Reverse(p.header.priority));
        for pair in paks.windows(2) {
            if pair[0].header.priority == pair[1].header.priority {
                return Err(IoError::Source(format!(
                    "{} and {} have the same mount priority {}",
                    pair[0].path.display(),
                    pair[1].path.display(),
                    pair[0].header.priority
                )));
            }
        }
        let mut manifest = paks
            .first()
            .map(|p| p.manifest.clone())
            .ok_or_else(|| IoError::NotFound("no containers to mount".into()))?;
        // Union, lowest priority first so higher ones replace entries.
        let mut assets: Vec<fe_asset::manifest::ManifestEntry> = Vec::new();
        for pak in paks.iter().rev() {
            for entry in &pak.manifest.assets {
                match assets.iter_mut().find(|a| a.guid == entry.guid) {
                    Some(existing) => *existing = entry.clone(),
                    None => assets.push(entry.clone()),
                }
            }
        }
        assets.sort_by(|a, b| a.name.cmp(&b.name));
        manifest.assets = assets;
        Ok(PakSource {
            paks,
            manifest,
            scheduler: None,
        })
    }

    pub fn manifest(&self) -> &ContentManifest {
        &self.manifest
    }

    /// Mounted containers, highest priority first.
    pub fn paks(&self) -> &[PakFile] {
        &self.paks
    }

    fn read(&self, guid: Guid, kind: AssetKind, origin: String) -> Result<Cooked, IoError> {
        let (pak, entry) = self.locate(guid, kind)?;
        Ok(Cooked {
            kind,
            bytes: pak.read_entry(&entry)?,
            origin: format!("{}:{origin}", pak.path().display()),
        })
    }

    /// Reads the asset `name` of `kind` (startup assets are found by name).
    pub fn read_named(&self, kind: AssetKind, name: &str) -> Result<Cooked, IoError> {
        let entry = self
            .manifest
            .find(kind, name)
            .ok_or_else(|| IoError::NotFound(name.to_owned()))?;
        self.read(entry.guid, kind, name.to_owned())
    }
}

impl AssetSource for PakSource {
    fn in_place(&self, guid: Guid) -> Option<crate::source::InPlace> {
        let kind = self.manifest.find_guid(guid)?.kind;
        let (pak, entry) = self.locate(guid, kind).ok()?;
        (entry.compression == Compression::Stored).then(|| crate::source::InPlace {
            path: pak.path().to_path_buf(),
            offset: entry.offset,
            len: entry.stored_size,
        })
    }

    fn load(&self, guid: Guid) -> Result<Cooked, IoError> {
        let entry = self
            .manifest
            .find_guid(guid)
            .ok_or_else(|| IoError::NotFound(guid.to_string()))?;
        self.read(guid, entry.kind, entry.name.clone())
    }

    fn load_async(&self, guid: Guid, priority: IoPriority, done: LoadDone) {
        let found = self
            .manifest
            .find_guid(guid)
            .ok_or_else(|| IoError::NotFound(guid.to_string()))
            .and_then(|m| {
                let (kind, name) = (m.kind, m.name.clone());
                self.locate(guid, kind)
                    .map(|(pak, entry)| (pak, entry, kind, name))
            });
        let (pak, entry, kind, name) = match found {
            Ok(found) => found,
            Err(e) => return done(Box::new(move || Err(e))),
        };
        let (Some(scheduler), Some(file)) = (&self.scheduler, &pak.io) else {
            let result = self.load(guid);
            return done(Box::new(move || result));
        };
        let mut request =
            ReadRequest::new(Arc::clone(file), entry.offset, entry.stored_size, priority);
        if entry.compression == Compression::GDeflate {
            request.gdeflate_size = Some(entry.size);
        }
        let origin = format!("{}:{name}", pak.path().display());
        scheduler.read(request, move |result| {
            done(Box::new(move || {
                let data = result?;
                let bytes = finish_chunk(&origin, &entry, data.bytes, data.decompressed)?;
                Ok(Cooked {
                    kind,
                    bytes,
                    origin,
                })
            }));
        });
    }
}
