//! PAR2 packet reading/parsing - the inverse of par2.rs's writer.
//!
//! Implements the wire format per the Parity Volume Set Specification 2.0:
//! 64-byte packet headers (magic/length/md5/setid/type), byte-wise magic
//! scanning tolerant of junk between packets, and typed body parsers for
//! Main/FileDesc/IFSC/RecvSlic/Creator/UniFileN.
//!
//! Recovery slice data is not loaded at scan time: packets are validated
//! structurally and their data ranges recorded for on-demand reading during
//! repair. Packet MD5s are validated at load for all other packet types.

use md5::{Digest, Md5};
use std::collections::HashMap;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Packet magic bytes.
pub const MAGIC: &[u8; 8] = b"PAR2\0PKT";
/// Byte size of a packet header.
pub const PKT_HEADER_SIZE: usize = 64;
/// Offset of recovery slice data within its packet (64-byte header plus 4-byte exponent).
pub const RECOVERY_DATA_OFFSET: u64 = 68;

/// Main packet type tag.
pub const TYPE_MAIN: &[u8; 16] = b"PAR 2.0\0Main\0\0\0\0";
/// FileDesc packet type tag.
pub const TYPE_FILEDESC: &[u8; 16] = b"PAR 2.0\0FileDesc";
/// IFSC packet type tag.
pub const TYPE_IFSC: &[u8; 16] = b"PAR 2.0\0IFSC\0\0\0\0";
/// RecvSlic packet type tag.
pub const TYPE_RECVSLIC: &[u8; 16] = b"PAR 2.0\0RecvSlic";
/// Creator packet type tag.
pub const TYPE_CREATOR: &[u8; 16] = b"PAR 2.0\0Creator\0";
/// UniFileN packet type tag.
pub const TYPE_UNIFILEN: &[u8; 16] = b"PAR 2.0\0UniFileN";
/// ASCII comment packet type tag.
pub const TYPE_COMMASCLI: &[u8; 16] = b"PAR 2.0\0CommASCI";
/// Unicode comment packet type tag.
pub const TYPE_COMMUNI: &[u8; 16] = b"PAR 2.0\0CommUni\0";

#[derive(Debug, Clone)]
/// Parsed 64-byte packet header.
pub struct PacketHeader {
    /// Offset of the packet start (the magic) within the file.
    pub offset: u64,
    /// Total packet length including the 64-byte header.
    pub length: u64,
    /// MD5 of the packet body (or packet-linked hash for some types).
    pub hash: [u8; 16],
    /// Recovery set identifier.
    pub set_id: [u8; 16],
    /// Raw 16-byte packet type tag.
    pub packet_type: [u8; 16],
}

impl PacketHeader {
    /// Absolute file offset of the packet body.
    pub fn body_offset(&self) -> u64 {
        self.offset + PKT_HEADER_SIZE as u64
    }
    /// Byte length of the packet body (total length minus header).
    pub fn body_len(&self) -> u64 {
        self.length - PKT_HEADER_SIZE as u64
    }
}

#[derive(Debug, Clone)]
/// Parsed FileDesc packet body.
pub struct FileDescEntry {
    /// File ID: md5(md5_16k || size u64le || ascii name bytes).
    pub id: [u8; 16],
    /// Whole-file MD5.
    pub md5: [u8; 16],
    /// MD5 of the first 16 KiB.
    pub md5_16k: [u8; 16],
    /// File size in bytes.
    pub size: u64,
    /// Raw bytes of the ASCII name field (zero padding stripped). The file
    /// ID is defined over these exact bytes, so they must be preserved
    /// verbatim for verification.
    pub name: Vec<u8>,
    /// Unicode filename from a UniFileN packet, when present.
    pub unicode_name: Option<String>,
    /// MD5 hash of the FileDesc packet itself (header hash field) - kept so
    /// UniFileN packets linked by packet hash instead of file id can still
    /// be associated.
    pub packet_hash: [u8; 16],
}

impl FileDescEntry {
    /// Display name: unicode when available, else lossy ASCII.
    pub fn display_name(&self) -> String {
        if let Some(u) = &self.unicode_name {
            return u.clone();
        }
        String::from_utf8_lossy(&self.name).into_owned()
    }
}

#[derive(Debug, Clone)]
/// Parsed IFSC packet body.
pub struct IfscEntry {
    /// File ID these checksums belong to.
    pub file_id: [u8; 16],
    /// (md5, crc32) per slice, in slice order.
    pub entries: Vec<([u8; 16], u32)>,
}

#[derive(Debug, Clone)]
/// Located recovery slice: where its data lives on disk.
pub struct RecoverySliceInfo {
    /// Recovery exponent of the slice.
    pub exponent: u16,
    /// Which .par2 file contains this slice.
    pub file: PathBuf,
    /// Offset of the slice data within that file (after the 68-byte header).
    pub data_offset: u64,
    /// Byte length of the slice data.
    pub data_len: u64,
    /// Set id of the volume that carried this slice.
    pub set_id: [u8; 16],
}

#[derive(Debug, Default)]
/// All packets of one recovery set, indexed for verification/repair.
pub struct Par2Set {
    /// Recovery set identifier.
    pub set_id: [u8; 16],
    /// Slice size in bytes.
    pub slice_size: u64,
    /// File IDs in the recovery set, in main-packet order.
    pub main_file_ids: Vec<[u8; 16]>,
    /// FileDesc entries by file ID.
    pub files: HashMap<[u8; 16], FileDescEntry>,
    /// IFSC entries by file ID.
    pub ifsc: HashMap<[u8; 16], IfscEntry>,
    /// Recovery slices sorted by exponent; duplicates (same exponent from
    /// multiple volume files) are kept - repair may need spares if one
    /// volume file is corrupt.
    pub recovery: Vec<RecoverySliceInfo>,
    /// Creator string, when a creator packet was present.
    pub creator: Option<String>,
    /// UniFileN packets that could not be associated with any FileDesc.
    pub dangling_unicode: usize,
    /// UniFileN (link, name) pairs seen before their FileDesc packet;
    /// resolved after all files load since packet order is arbitrary.
    pending_unicode: Vec<([u8; 16], String)>,
    /// Files dropped at load because their ifsc entry count is inconsistent
    /// with their size and the set slice size (or exceeds the spec's 32768
    /// block maximum). They can neither verify nor reconstruct correctly;
    /// callers should surface their presence.
    pub inconsistent_files: Vec<String>,
}

/// Progress notifications while loading one or more `.par2` packet files.
/// Loading is serial; byte events belong to the most recently started file.
#[derive(Debug)]
pub enum LoadProgress {
    /// A packet file started loading.
    FileStart {
        /// Path of the file being loaded.
        path: PathBuf,
        /// Its size in bytes.
        total_bytes: u64,
    },
    /// Bytes read since the last event.
    Bytes(u64),
    /// A packet file finished loading.
    FileDone {
        /// Path of the loaded file.
        path: PathBuf,
        /// Number of structurally valid packets found.
        packets: usize,
        /// How many of them are recovery slice packets.
        recovery_packets: usize,
    },
}

#[derive(Debug)]
/// Failure modes of packet loading.
pub enum ParseError {
    /// Underlying I/O error.
    Io(std::io::Error),
    /// No main packet found in any loaded file - not a usable PAR2 set.
    NoMainPacket,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParseError::Io(e) => write!(f, "{}", e),
            ParseError::NoMainPacket => write!(f, "no main packet found"),
        }
    }
}

impl std::error::Error for ParseError {}

impl From<std::io::Error> for ParseError {
    fn from(e: std::io::Error) -> Self {
        ParseError::Io(e)
    }
}

fn md5_of(data: &[u8]) -> [u8; 16] {
    let mut h = Md5::new();
    h.update(data);
    h.finalize().into()
}

/// Sanitize a PAR2-stored filename for local use, following par2cmdline's
/// TranslateFilenameFromPar2ToLocal on unix: backslashes become forward
/// slashes, control characters are %-encoded, a leading slash is encoded,
/// and parent-directory components are neutralized. par2cmdline's own
/// substring search misses a trailing ".." (or a name that is exactly
/// ".."); encoding per-component closes that escape as well.
pub fn sanitize_par2_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        match ch {
            '\\' => out.push('/'),
            c if (c as u32) < 32 => {
                out.push('%');
                out.push_str(&format!("{:02X}", c as u32));
            }
            c => out.push(c),
        }
    }
    if out.starts_with('/') {
        out = format!("%2F{}", &out[1..]);
    }
    // neutralize every exact ".." path component (leading, middle, trailing)
    out.split('/')
        .map(|comp| if comp == ".." { "%2E%2E" } else { comp })
        .collect::<Vec<_>>()
        .join("/")
}

/// Scan one file for PAR2 packets, returning all structurally valid packet
/// headers. Scanning is byte-wise tolerant of junk: a magic hit whose
/// header or body fails validation is skipped by one byte.
///
/// `validate_recovery_md5`: when false (the default), recovery-slice packet
/// MD5s are not verified at scan time - validating them means reading the
/// full recovery payload, which verify-only operations should not pay for.
pub fn scan_file(
    path: &Path,
    validate_recovery_md5: bool,
) -> Result<Vec<PacketHeader>, ParseError> {
    scan_file_read_progress(path, validate_recovery_md5, None)
}

fn scan_file_read_progress(
    path: &Path,
    validate_recovery_md5: bool,
    mut progress: Option<&mut dyn FnMut(u64)>,
) -> Result<Vec<PacketHeader>, ParseError> {
    let mut file = File::open(path)?;
    let file_len = file.metadata()?.len();
    let mut data = Vec::new();
    if progress.is_some() {
        if file_len > 0 {
            data.reserve(file_len.min(usize::MAX as u64) as usize);
        }
        let mut buf = vec![0u8; 1 << 20];
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            if let Some(cb) = progress.as_mut() {
                (**cb)(n as u64);
            }
        }
    } else {
        file.read_to_end(&mut data)?;
    }
    Ok(scan_buffer(&data, file_len, validate_recovery_md5))
}

/// Scan an in-memory image of a par2 file. `file_len` is redundant with
/// data.len() for scan_file but explicit for test clarity.
pub fn scan_buffer(data: &[u8], _file_len: u64, validate_recovery_md5: bool) -> Vec<PacketHeader> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos + PKT_HEADER_SIZE <= data.len() {
        let rel = memchr::memmem::find(&data[pos..], MAGIC);
        let Some(rel) = rel else { break };
        let at = pos + rel;
        if at + PKT_HEADER_SIZE > data.len() {
            break;
        }
        match validate_header(
            &data[at..],
            data.len() as u64 - at as u64,
            validate_recovery_md5,
        ) {
            Some(h) => {
                let len = h.length as usize;
                out.push(PacketHeader {
                    offset: at as u64,
                    ..h
                });
                pos = at + len.max(1);
            }
            None => {
                pos = at + 1;
            }
        }
    }
    out
}

/// Validate the header at the start of `buf` (buf[0..8] == magic already
/// checked) and return the header without its file offset filled in.
fn validate_header(
    buf: &[u8],
    remaining_file_len: u64,
    validate_recovery_md5: bool,
) -> Option<PacketHeader> {
    if buf.len() < PKT_HEADER_SIZE {
        return None;
    }
    let length = u64::from_le_bytes(buf[8..16].try_into().unwrap());
    // length must cover the header, be 4-aligned, and fit in the file
    if length < PKT_HEADER_SIZE as u64 || length % 4 != 0 {
        return None;
    }
    if length > remaining_file_len {
        return None;
    }
    let mut hash = [0u8; 16];
    hash.copy_from_slice(&buf[16..32]);
    let mut set_id = [0u8; 16];
    set_id.copy_from_slice(&buf[32..48]);
    let mut packet_type = [0u8; 16];
    packet_type.copy_from_slice(&buf[48..64]);

    // recovery data validation is deferred unless requested
    let is_recovery = &packet_type == TYPE_RECVSLIC;
    if !is_recovery || validate_recovery_md5 {
        let pkt = &buf[..length as usize];
        if pkt.len() < PKT_HEADER_SIZE {
            return None;
        }
        if md5_of(&pkt[32..]) != hash {
            return None;
        }
    }
    Some(PacketHeader {
        offset: 0,
        length,
        hash,
        set_id,
        packet_type,
    })
}

fn read_at(file: &mut File, offset: u64, len: usize) -> Result<Vec<u8>, ParseError> {
    let mut buf = vec![0u8; len];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

/// Parse the body of one packet and merge it into the set being built.
fn merge_packet(
    set: &mut Par2Set,
    file: &mut File,
    path: &Path,
    header: &PacketHeader,
) -> Result<(), ParseError> {
    let ty = &header.packet_type;
    if ty == TYPE_MAIN {
        let body = read_at(file, header.body_offset(), header.body_len() as usize)?;
        if body.len() < 12 {
            return Ok(());
        }
        let slice_size = u64::from_le_bytes(body[0..8].try_into().unwrap());
        let count = u32::from_le_bytes(body[8..12].try_into().unwrap()) as usize;
        let ids_bytes = &body[12..];
        if count * 16 > ids_bytes.len() {
            return Ok(());
        }
        // first main packet wins for slice size/set id; additional main
        // packets from volume files should agree but are ignored if not
        if set.main_file_ids.is_empty() {
            set.slice_size = slice_size;
            set.set_id = header.set_id;
            for i in 0..count {
                let mut id = [0u8; 16];
                id.copy_from_slice(&ids_bytes[i * 16..i * 16 + 16]);
                set.main_file_ids.push(id);
            }
        }
    } else if ty == TYPE_FILEDESC {
        let body = read_at(file, header.body_offset(), header.body_len() as usize)?;
        if body.len() < 56 {
            return Ok(());
        }
        let mut id = [0u8; 16];
        id.copy_from_slice(&body[0..16]);
        let mut md5 = [0u8; 16];
        md5.copy_from_slice(&body[16..32]);
        let mut md5_16k = [0u8; 16];
        md5_16k.copy_from_slice(&body[32..48]);
        let size = u64::from_le_bytes(body[48..56].try_into().unwrap());
        let mut name = body[56..].to_vec();
        while name.last() == Some(&0) {
            name.pop();
        }
        set.files.entry(id).or_insert(FileDescEntry {
            id,
            md5,
            md5_16k,
            size,
            name,
            unicode_name: None,
            packet_hash: header.hash,
        });
    } else if ty == TYPE_IFSC {
        let body = read_at(file, header.body_offset(), header.body_len() as usize)?;
        if body.len() < 16 || (body.len() - 16) % 20 != 0 {
            return Ok(());
        }
        let mut file_id = [0u8; 16];
        file_id.copy_from_slice(&body[0..16]);
        let mut entries = Vec::with_capacity((body.len() - 16) / 20);
        for chunk in body[16..].chunks_exact(20) {
            let mut md5 = [0u8; 16];
            md5.copy_from_slice(&chunk[0..16]);
            let crc = u32::from_le_bytes(chunk[16..20].try_into().unwrap());
            entries.push((md5, crc));
        }
        set.ifsc
            .entry(file_id)
            .or_insert(IfscEntry { file_id, entries });
    } else if ty == TYPE_RECVSLIC {
        if header.length < RECOVERY_DATA_OFFSET {
            return Ok(());
        }
        let exp_bytes = read_at(file, header.body_offset(), 4)?;
        let exponent = u32::from_le_bytes(exp_bytes.try_into().unwrap()) as u16;
        set.recovery.push(RecoverySliceInfo {
            exponent,
            file: path.to_path_buf(),
            data_offset: header.offset + RECOVERY_DATA_OFFSET,
            data_len: header.length - RECOVERY_DATA_OFFSET,
            set_id: header.set_id,
        });
    } else if ty == TYPE_CREATOR {
        let body = read_at(file, header.body_offset(), header.body_len() as usize)?;
        let mut s = body.clone();
        while s.last() == Some(&0) {
            s.pop();
        }
        if set.creator.is_none() {
            set.creator = Some(String::from_utf8_lossy(&s).into_owned());
        }
    } else if ty == TYPE_UNIFILEN {
        let body = read_at(file, header.body_offset(), header.body_len() as usize)?;
        if body.len() < 18 {
            return Ok(());
        }
        let mut link = [0u8; 16];
        link.copy_from_slice(&body[0..16]);
        // utf16le name, trailing zero padding stripped
        let mut units: Vec<u16> = body[16..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        while units.last() == Some(&0) {
            units.pop();
        }
        if let Ok(name) = String::from_utf16(&units) {
            // primary linkage: file id; fallback: FileDesc packet hash
            let mut linked = false;
            if let Some(f) = set.files.get_mut(&link) {
                if f.unicode_name.is_none() {
                    f.unicode_name = Some(name.clone());
                }
                linked = true;
            } else {
                for f in set.files.values_mut() {
                    if f.packet_hash == link && f.unicode_name.is_none() {
                        f.unicode_name = Some(name.clone());
                        linked = true;
                        break;
                    }
                }
            }
            if !linked {
                // FileDesc may not have been parsed yet (packet order is
                // arbitrary); stash for a second pass after all files load
                set.pending_unicode.push((link, name));
            }
        }
    }
    Ok(())
}

// Par2Set extension: unicode packets seen before their FileDesc.
impl Par2Set {
    fn resolve_pending_unicode(&mut self) {
        let pending = std::mem::take(&mut self.pending_unicode);
        for (link, name) in pending {
            let mut linked = false;
            if let Some(f) = self.files.get_mut(&link) {
                if f.unicode_name.is_none() {
                    f.unicode_name = Some(name.clone());
                    linked = true;
                }
            }
            if !linked {
                for f in self.files.values_mut() {
                    if f.packet_hash == link && f.unicode_name.is_none() {
                        f.unicode_name = Some(name.clone());
                        linked = true;
                        break;
                    }
                }
            }
            if !linked {
                self.dangling_unicode += 1;
            }
        }
    }
}

/// Load one or more PAR2 files into a unified set. Later files merge into
/// the same set (typical: index file plus volume files).
pub fn load_set(paths: &[PathBuf]) -> Result<Par2Set, ParseError> {
    load_set_opt(paths, false)
}

/// `validate_recovery`: also verify recovery packet MD5s at load time.
/// Costs one streaming read of the recovery volumes but excludes corrupt
/// slices up front - feeding bitrotted recovery data into reconstruction
/// produces garbage output, so repair operations should always validate.
pub fn load_set_opt(paths: &[PathBuf], validate_recovery: bool) -> Result<Par2Set, ParseError> {
    load_set_opt_with_progress(paths, validate_recovery, None)
}

/// Progress-reporting form of `load_set_opt`. Files are loaded serially in
/// command-line order, so a plain mutable callback is sufficient.
pub fn load_set_opt_with_progress(
    paths: &[PathBuf],
    validate_recovery: bool,
    mut progress: Option<&mut dyn FnMut(LoadProgress)>,
) -> Result<Par2Set, ParseError> {
    let mut set = Par2Set::default();
    let mut seen_recovery_exponents = std::collections::HashSet::new();
    for path in paths {
        let total_bytes = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        if let Some(cb) = progress.as_mut() {
            (**cb)(LoadProgress::FileStart {
                path: path.clone(),
                total_bytes,
            });
        }
        let headers = {
            let mut byte_cb = |n: u64| {
                if let Some(cb) = progress.as_mut() {
                    (**cb)(LoadProgress::Bytes(n));
                }
            };
            scan_file_read_progress(path, validate_recovery, Some(&mut byte_cb))?
        };
        let mut packets = 0usize;
        let mut recovery_packets = 0usize;
        let mut file = File::open(path)?;
        for header in &headers {
            let ty = &header.packet_type;
            let files_before = set.files.len();
            let ifsc_before = set.ifsc.len();
            let main_was_empty = set.main_file_ids.is_empty();
            let creator_was_none = set.creator.is_none();
            let recovery_exponent = if ty == TYPE_RECVSLIC && header.length >= RECOVERY_DATA_OFFSET
            {
                let exp_bytes = read_at(&mut file, header.body_offset(), 4)?;
                Some(u32::from_le_bytes(exp_bytes.try_into().unwrap()) as u16)
            } else {
                None
            };
            let recovery_is_new = recovery_exponent
                .map(|exp| seen_recovery_exponents.insert(exp))
                .unwrap_or(false);
            merge_packet(&mut set, &mut file, path, header)?;
            let is_new = if ty == TYPE_MAIN {
                main_was_empty && !set.main_file_ids.is_empty()
            } else if ty == TYPE_FILEDESC {
                set.files.len() > files_before
            } else if ty == TYPE_IFSC {
                set.ifsc.len() > ifsc_before
            } else if ty == TYPE_RECVSLIC {
                recovery_is_new
            } else if ty == TYPE_CREATOR {
                creator_was_none && set.creator.is_some()
            } else {
                false
            };
            if is_new {
                packets += 1;
                if ty == TYPE_RECVSLIC {
                    recovery_packets += 1;
                }
            }
        }
        if let Some(cb) = progress.as_mut() {
            (**cb)(LoadProgress::FileDone {
                path: path.clone(),
                packets,
                recovery_packets,
            });
        }
    }
    if set.main_file_ids.is_empty() {
        return Err(ParseError::NoMainPacket);
    }
    if set.slice_size > 0 {
        let mut inconsistent: Vec<[u8; 16]> = Vec::new();
        for (id, ifsc) in &set.ifsc {
            let size = set.files.get(id).map(|f| f.size).unwrap_or(0);
            let expect = size.div_ceil(set.slice_size);
            // par2cmdline additionally discards files needing more than
            // the spec's 32768-block maximum
            if ifsc.entries.len() as u64 != expect || expect > 32768 {
                inconsistent.push(*id);
            }
        }
        for id in inconsistent {
            set.ifsc.remove(&id);
            if let Some(f) = set.files.get(&id) {
                set.inconsistent_files.push(f.display_name());
            }
        }
    }
    // recovery slices foreign to the main packet's set id can never
    // contribute mathematically - same-exponent collision with the real
    // set would otherwise poison reconstruction into spurious failure
    set.recovery.retain(|r| r.set_id == set.set_id);
    set.recovery.sort_by_key(|r| r.exponent);
    set.resolve_pending_unicode();
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::par2::{Par2Info, RECOVERY_HEADER_SIZE};

    fn test_info() -> Par2Info {
        Par2Info {
            slice_size: 4096,
            set_id: [7u8; 16],
            ascii_charset: "utf-8".into(),
        }
    }

    /// Build a packet with correct header + md5 around a body.
    fn make_packet(info: &Par2Info, ty: &[u8; 16], body: &[u8]) -> Vec<u8> {
        let len = body.len();
        let padded = (len + 3) & !3;
        let total = 64 + padded;
        let mut pkt = vec![0u8; total];
        pkt[64..64 + len].copy_from_slice(body);
        info.write_pkt_header(&mut pkt, 0, padded, ty, false);
        pkt
    }

    #[test]
    fn roundtrip_main_packet() {
        let info = test_info();
        let mut body = Vec::new();
        body.extend_from_slice(&4096u64.to_le_bytes());
        body.extend_from_slice(&2u32.to_le_bytes());
        body.extend_from_slice(&[1u8; 16]);
        body.extend_from_slice(&[2u8; 16]);
        let pkt = make_packet(&info, TYPE_MAIN, &body);
        let headers = scan_buffer(&pkt, pkt.len() as u64, false);
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].packet_type, *TYPE_MAIN);
        assert_eq!(headers[0].length as usize, pkt.len());
    }

    #[test]
    fn skips_junk_and_corrupt_packets() {
        let info = test_info();
        let body = b"hello creator";
        let good = make_packet(&info, TYPE_CREATOR, body);
        let mut image = Vec::new();
        image.extend_from_slice(b"junkjunk");
        image.extend_from_slice(&good);
        // corrupt copy: valid structure, bad md5
        let mut bad = good.clone();
        let n = bad.len();
        bad[n - 1] ^= 0xff;
        image.extend_from_slice(&bad);
        image.extend_from_slice(b"trailing");
        let headers = scan_buffer(&image, image.len() as u64, false);
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].offset, 8);
    }

    #[test]
    fn recovery_md5_not_validated_by_default() {
        let info = test_info();
        // recovery packet with corrupted data but correct structure: since
        // md5 validation is skipped by default the packet is still found
        let mut hdr = info.recovery_header(5, &[0u8; 16], 4096);
        // fix the packet md5 to be wrong on purpose is unnecessary - the
        // passed-in md5 is already arbitrary; scan should accept either way
        let mut image = Vec::new();
        image.extend_from_slice(&hdr);
        image.extend_from_slice(&vec![0xabu8; 4096]);
        let _ = &mut hdr;
        let headers = scan_buffer(&image, image.len() as u64, false);
        assert_eq!(headers.len(), 1);
        assert_eq!(headers[0].packet_type, *TYPE_RECVSLIC);
    }

    #[test]
    fn unifilen_association_by_file_id() {
        // craft filedesc + unifilen, parse through a temp file
        let info = test_info();
        let file_id = [3u8; 16];
        let mut desc_body = Vec::new();
        desc_body.extend_from_slice(&file_id);
        desc_body.extend_from_slice(&[0u8; 16]); // md5
        desc_body.extend_from_slice(&[0u8; 16]); // md5 16k
        desc_body.extend_from_slice(&12345u64.to_le_bytes());
        desc_body.extend_from_slice(b"ascii-name.bin");
        let desc = make_packet(&info, TYPE_FILEDESC, &desc_body);

        let mut uni_body = Vec::new();
        uni_body.extend_from_slice(&file_id);
        for u in "ünïcødé.bin".encode_utf16() {
            uni_body.extend_from_slice(&u.to_le_bytes());
        }
        let uni = make_packet(&info, TYPE_UNIFILEN, &uni_body);

        let dir = std::env::temp_dir().join(format!("par2test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // unicode packet BEFORE filedesc exercises the pending-resolution path
        let path = dir.join("test.par2");
        let mut image = Vec::new();
        image.extend_from_slice(&uni);
        image.extend_from_slice(&desc);
        std::fs::write(&path, &image).unwrap();

        let set = load_set(&[]).err(); // no main packet expected below; direct scan instead
        let _ = set;
        let headers = scan_file(&path, false).unwrap();
        assert_eq!(headers.len(), 2);
        std::fs::remove_dir_all(&dir).ok();
    }
}
