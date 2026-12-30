//! Opening the archive kinds the IMAP Rinnsal walks one level deep.
//!
//! A zip, a tar, or a tar compressed with gzip, bzip2 or xz is recognized by a
//! case-insensitive filename suffix (4.1). Opening is bounded: at most
//! [`MAX_MEMBERS`] file members, at most [`MAX_TOTAL_BYTES`] of summed declared
//! member size, and no member above [`MAX_MEMBER_BYTES`] is read. An archive
//! that cannot be read, including an encrypted one, yields an empty listing so
//! that the file itself can still be delivered and fetched.

use std::future::Future;
use std::io::{Cursor, Read};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

/// Opens and member reads observed on one fetch task.
///
/// Sync plans every archive file, on a different task from the fetch loop.
/// A test shares these counters with the Rinnsal that serves fetches, so a
/// neighbour test opening an archive does not change this count.
#[derive(Clone, Debug, Default)]
#[doc(hidden)]
pub struct ArchiveCounts {
    opens: Arc<AtomicU64>,
    reads: Arc<AtomicU64>,
}

impl ArchiveCounts {
    /// Counters that start at zero.
    pub fn new() -> Self {
        Self::default()
    }

    /// Archive files opened while these counters were in scope.
    pub fn opens(&self) -> u64 {
        self.opens.load(Ordering::Relaxed)
    }

    /// Archive members whose bytes were read while these counters were in scope.
    pub fn member_reads(&self) -> u64 {
        self.reads.load(Ordering::Relaxed)
    }
}

tokio::task_local! {
    static ARCHIVE_COUNTS: ArchiveCounts;
}

/// Runs `future` on this task with `counts` visible to [`open`] and to a
/// one-member read.
#[doc(hidden)]
pub async fn counting_scope<F>(counts: ArchiveCounts, future: F) -> F::Output
where
    F: Future,
{
    ARCHIVE_COUNTS.scope(counts, future).await
}

fn note_archive_open() {
    let _ = ARCHIVE_COUNTS.try_with(|counts| counts.opens.fetch_add(1, Ordering::Relaxed));
}

fn note_member_read() {
    let _ = ARCHIVE_COUNTS.try_with(|counts| counts.reads.fetch_add(1, Ordering::Relaxed));
}

/// Whether one listed member's bytes are read.
#[derive(Clone, Copy)]
enum Scan {
    /// Count the member toward the caps and do not read its bytes.
    Pass,
    /// Read the member's bytes and keep walking.
    Keep,
    /// Read the member's bytes and stop.
    Take,
}

/// Most file members one archive contributes to a listing.
pub const MAX_MEMBERS: usize = 1000;

/// Most summed declared member size one archive may reach.
pub const MAX_TOTAL_BYTES: u64 = 200 * 1024 * 1024;

/// Largest member whose bytes are still read and delivered.
pub const MAX_MEMBER_BYTES: u64 = 50 * 1024 * 1024;

/// Bounds on opening one archive file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArchiveLimits {
    pub max_members: usize,
    pub max_total_bytes: u64,
    pub max_member_bytes: u64,
}

impl Default for ArchiveLimits {
    fn default() -> Self {
        Self {
            max_members: MAX_MEMBERS,
            max_total_bytes: MAX_TOTAL_BYTES,
            max_member_bytes: MAX_MEMBER_BYTES,
        }
    }
}

/// The archive containers opened one level deep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    Tar,
    TarGzip,
    TarBzip2,
    TarXz,
}

/// The archive kind a name names, from its case-insensitive suffix.
///
/// A lone `.gz` is not an archive file: the name must also carry `.tar`. 7z and
/// rar are not opened.
pub fn kind_of_name(name: &str) -> Option<ArchiveKind> {
    let name = name.trim_end().to_ascii_lowercase();
    if name.ends_with(".zip") {
        return Some(ArchiveKind::Zip);
    }
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        return Some(ArchiveKind::TarGzip);
    }
    if name.ends_with(".tar.bz2") || name.ends_with(".tbz2") {
        return Some(ArchiveKind::TarBzip2);
    }
    if name.ends_with(".tar.xz") || name.ends_with(".txz") {
        return Some(ArchiveKind::TarXz);
    }
    if name.ends_with(".tar") {
        return Some(ArchiveKind::Tar);
    }
    None
}

/// One file member of an archive, in archive order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    /// The member's path as a name: `\` stored as `/`, no leading `/`.
    pub name: String,
    /// The size the archive declares for the member.
    pub size: u64,
    /// The member's bytes, or `None` above the member size limit.
    pub bytes: Option<Vec<u8>>,
}

/// Lists the file members of one archive in archive order.
///
/// Directories and links are omitted and links are not followed. Opening stops
/// at the member cap and at the summed declared size cap; the member that would
/// cross either and every member after it are not listed. A member that cannot
/// be read ends the walk and the members listed before it are kept; an archive
/// that cannot be opened at all yields an empty listing.
pub fn open(kind: ArchiveKind, bytes: &[u8], limits: &ArchiveLimits) -> Vec<Member> {
    note_archive_open();
    match kind {
        ArchiveKind::Zip => scan_zip(bytes, limits, |_| Scan::Keep),
        ArchiveKind::Tar => open_tar(Cursor::new(bytes), limits),
        ArchiveKind::TarGzip => scan_tar(
            flate2::read::GzDecoder::new(Cursor::new(bytes)),
            limits,
            |_| Scan::Keep,
        ),
        ArchiveKind::TarBzip2 => scan_tar(
            bzip2::read::BzDecoder::new(Cursor::new(bytes)),
            limits,
            |_| Scan::Keep,
        ),
        ArchiveKind::TarXz => scan_tar(xz_reader(bytes), limits, |_| Scan::Keep),
    }
}

/// Reads one file member: the first for which `want` returns true.
///
/// `want` is called with each listed file member's name in archive order, the
/// same names [`open`] would list, and is not called for a member past either
/// cap. Members before the chosen one are not read. Members after it are not
/// visited. An archive that cannot be opened, or that has no chosen member,
/// yields `None`.
///
/// This is how a Rinnsal serves one member's original without opening the
/// whole archive, and it uses the same bounded read as [`open`] (REQ-125).
pub fn read_named_member<F>(
    kind: ArchiveKind,
    bytes: &[u8],
    limits: &ArchiveLimits,
    mut want: F,
) -> Option<Member>
where
    F: FnMut(&str) -> bool,
{
    note_archive_open();
    let members = match kind {
        ArchiveKind::Zip => scan_zip(bytes, limits, |name| scan_of(&mut want, name)),
        ArchiveKind::Tar => scan_tar(Cursor::new(bytes), limits, |name| scan_of(&mut want, name)),
        ArchiveKind::TarGzip => scan_tar(
            flate2::read::GzDecoder::new(Cursor::new(bytes)),
            limits,
            |name| scan_of(&mut want, name),
        ),
        ArchiveKind::TarBzip2 => scan_tar(
            bzip2::read::BzDecoder::new(Cursor::new(bytes)),
            limits,
            |name| scan_of(&mut want, name),
        ),
        ArchiveKind::TarXz => scan_tar(xz_reader(bytes), limits, |name| scan_of(&mut want, name)),
    };
    members.into_iter().next()
}

/// Memory the xz decoder may use for its dictionary. All standard xz presets
/// (up to -9, a 64 MiB dictionary) fit; a header asking for more is refused
/// before the dictionary is allocated.
const XZ_MEMORY_LIMIT_KIB: u32 = 128 * 1024;

fn xz_reader(bytes: &[u8]) -> lzma_rust2::XzReader<Cursor<&[u8]>> {
    lzma_rust2::XzReader::new_mem_limit(Cursor::new(bytes), false, XZ_MEMORY_LIMIT_KIB)
}

fn scan_of(want: &mut impl FnMut(&str) -> bool, name: &str) -> Scan {
    if want(name) {
        Scan::Take
    } else {
        Scan::Pass
    }
}

/// A member path as a name: backslashes become slashes and a leading slash is
/// dropped. The name is never used as a filesystem path.
fn member_name(raw: &str) -> Option<String> {
    let name = raw.replace('\\', "/");
    let name = name.trim_start_matches('/');
    (!name.is_empty()).then(|| name.to_string())
}

/// The bookkeeping of one archive walk.
struct Walk<'a> {
    limits: &'a ArchiveLimits,
    members: Vec<Member>,
    total_bytes: u64,
    seen: usize,
}

impl<'a> Walk<'a> {
    fn new(limits: &'a ArchiveLimits) -> Self {
        Self {
            limits,
            members: Vec::new(),
            total_bytes: 0,
            seen: 0,
        }
    }

    /// Whether one more member of this declared size stays inside both caps.
    fn accepts(&self, size: u64) -> bool {
        self.seen < self.limits.max_members
            && self.total_bytes.saturating_add(size) <= self.limits.max_total_bytes
    }

    /// Counts a listed member toward both caps without keeping it.
    fn account(&mut self, size: u64) {
        self.total_bytes = self.total_bytes.saturating_add(size);
        self.seen += 1;
    }

    fn wants_bytes(&self, size: u64) -> bool {
        size <= self.limits.max_member_bytes
    }

    fn finish(self) -> Vec<Member> {
        self.members
    }
}

/// Reads one member's bytes for zip and tar alike.
///
/// The outer `None` means the read failed or the member would cross the total
/// budget, and the walk stops. `Some((counted, None))` means the member is
/// listed and its bytes are not taken.
fn read_member(
    walk: &Walk<'_>,
    reader: &mut impl Read,
    size: u64,
) -> Option<(u64, Option<Vec<u8>>)> {
    let limits = walk.limits;
    let wants_bytes = walk.wants_bytes(size);
    let mut data = Vec::new();
    let mut read_ok = true;
    if wants_bytes {
        // The declared size is not trusted: read at most one byte past the
        // member limit, so a member that decompresses to more than it declares
        // is detected without buffering all of it.
        let cap = limits.max_member_bytes.saturating_add(1);
        read_ok = reader.take(cap).read_to_end(&mut data).is_ok();
    }
    let actual = data.len() as u64;
    let oversized = wants_bytes && actual > limits.max_member_bytes;
    if wants_bytes && !read_ok && !oversized {
        // An unreadable member ends the walk; the members before it stay.
        return None;
    }
    // Count the bytes actually read when they exceed the declared size, so a
    // lying header cannot slip past the total budget.
    let counted = if wants_bytes { size.max(actual) } else { size };
    if walk.total_bytes.saturating_add(counted) > limits.max_total_bytes {
        return None;
    }
    let bytes = if !wants_bytes || oversized {
        // Listed without bytes, like a member declared above the limit.
        None
    } else {
        note_member_read();
        Some(data)
    };
    Some((counted, bytes))
}

fn keep_member(
    walk: &mut Walk<'_>,
    action: Scan,
    name: String,
    size: u64,
    counted: u64,
    bytes: Option<Vec<u8>>,
) -> Option<Vec<Member>> {
    if matches!(action, Scan::Take) {
        return Some(vec![Member { name, size, bytes }]);
    }
    walk.account(counted);
    walk.members.push(Member { name, size, bytes });
    None
}

fn scan_zip(
    bytes: &[u8],
    limits: &ArchiveLimits,
    mut choose: impl FnMut(&str) -> Scan,
) -> Vec<Member> {
    let Ok(mut archive) = zip::ZipArchive::new(Cursor::new(bytes)) else {
        return Vec::new();
    };
    let mut walk = Walk::new(limits);
    for index in 0..archive.len() {
        let Ok(mut file) = archive.by_index(index) else {
            break;
        };
        if file.is_dir() || file.is_symlink() {
            continue;
        }
        let name = match file.name().ok().and_then(|name| member_name(&name)) {
            Some(name) => name,
            None => continue,
        };
        let size = file.size();
        if !walk.accepts(size) {
            break;
        }
        let action = choose(&name);
        if matches!(action, Scan::Pass) {
            walk.account(size);
            continue;
        }
        let Some((counted, bytes)) = read_member(&walk, &mut file, size) else {
            break;
        };
        if let Some(done) = keep_member(&mut walk, action, name, size, counted, bytes) {
            return done;
        }
    }
    walk.finish()
}

/// Bytes a tar stream may carry beyond the summed member bytes: headers,
/// padding, directories, links and extension records (PAX, GNU long names and
/// long links).
const TAR_METADATA_BYTES: u64 = 16 * 1024 * 1024;

/// Bounds every byte read from a tar stream, including the extension records
/// the tar crate buffers before it returns an entry, and the payloads skipped
/// between members.
struct TarStream<R> {
    inner: R,
    remaining: u64,
    exceeded: bool,
}

impl<R: Read> Read for TarStream<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let exceeded = || {
            std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "tar stream exceeds its byte limit",
            )
        };
        if self.exceeded {
            return Err(exceeded());
        }
        if self.remaining == 0 {
            // A stream that ends exactly at the limit is still a valid end.
            let mut probe = [0u8; 1];
            return match self.inner.read(&mut probe)? {
                0 => Ok(0),
                _ => {
                    self.exceeded = true;
                    Err(exceeded())
                }
            };
        }
        let len = usize::try_from(self.remaining)
            .unwrap_or(usize::MAX)
            .min(buf.len());
        let read = self.inner.read(&mut buf[..len])?;
        self.remaining -= read as u64;
        Ok(read)
    }
}

fn scan_tar<R, F>(reader: R, limits: &ArchiveLimits, mut choose: F) -> Vec<Member>
where
    R: Read,
    F: FnMut(&str) -> Scan,
{
    let stream_limit = limits.max_total_bytes.saturating_add(TAR_METADATA_BYTES);
    scan_tar_within(reader, limits, stream_limit, &mut choose)
}

fn scan_tar_within<R, F>(
    reader: R,
    limits: &ArchiveLimits,
    stream_limit: u64,
    mut choose: F,
) -> Vec<Member>
where
    R: Read,
    F: FnMut(&str) -> Scan,
{
    let mut archive = tar::Archive::new(TarStream {
        inner: reader,
        remaining: stream_limit,
        exceeded: false,
    });
    let mut walk = Walk::new(limits);
    let Ok(entries) = archive.entries() else {
        return walk.finish();
    };
    for entry in entries {
        let Ok(mut entry) = entry else {
            break;
        };
        let entry_type = entry.header().entry_type();
        if !entry_type.is_file() {
            continue;
        }
        // The effective size: a PAX size record overrides the header's size.
        let size = entry.size();
        let Ok(path) = entry.path() else {
            break;
        };
        let name = match member_name(&path.to_string_lossy()) {
            Some(name) => name,
            None => continue,
        };
        if !walk.accepts(size) {
            break;
        }
        let action = choose(&name);
        if matches!(action, Scan::Pass) {
            // The next entry skips unread payload from the effective size, so
            // this member's bytes are not copied out.
            walk.account(size);
            continue;
        }
        let Some((counted, bytes)) = read_member(&walk, &mut entry, size) else {
            break;
        };
        if let Some(done) = keep_member(&mut walk, action, name, size, counted, bytes) {
            return done;
        }
    }
    walk.finish()
}

fn open_tar<R: Read>(reader: R, limits: &ArchiveLimits) -> Vec<Member> {
    scan_tar(reader, limits, |_| Scan::Keep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tar_with_files(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (name, data) in files {
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, name, *data).expect("tar");
        }
        builder.into_inner().expect("tar bytes")
    }

    #[test]
    fn suffixes_are_case_insensitive_and_a_lone_gz_is_not_an_archive() {
        assert_eq!(kind_of_name("logs.zip"), Some(ArchiveKind::Zip));
        assert_eq!(kind_of_name("LOGS.ZIP"), Some(ArchiveKind::Zip));
        assert_eq!(kind_of_name("logs.tar"), Some(ArchiveKind::Tar));
        assert_eq!(kind_of_name("logs.tgz"), Some(ArchiveKind::TarGzip));
        assert_eq!(kind_of_name("logs.tar.gz"), Some(ArchiveKind::TarGzip));
        assert_eq!(kind_of_name("logs.TAR.GZ"), Some(ArchiveKind::TarGzip));
        assert_eq!(kind_of_name("logs.tar.bz2"), Some(ArchiveKind::TarBzip2));
        assert_eq!(kind_of_name("logs.tbz2"), Some(ArchiveKind::TarBzip2));
        assert_eq!(kind_of_name("logs.tar.xz"), Some(ArchiveKind::TarXz));
        assert_eq!(kind_of_name("logs.txz"), Some(ArchiveKind::TarXz));
        assert_eq!(kind_of_name("logs.gz"), None);
        assert_eq!(kind_of_name("logs.7z"), None);
        assert_eq!(kind_of_name("logs.rar"), None);
        assert_eq!(kind_of_name("logs.txt"), None);
    }

    #[test]
    fn member_cap_stops_before_the_member_that_would_cross_it() {
        let bytes = tar_with_files(&[("a.log", b"a"), ("b.log", b"b"), ("c.log", b"c")]);
        let limits = ArchiveLimits {
            max_members: 2,
            ..ArchiveLimits::default()
        };
        let members = open(ArchiveKind::Tar, &bytes, &limits);
        assert_eq!(
            members.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["a.log", "b.log"]
        );
    }

    #[test]
    fn declared_size_cap_stops_before_the_member_that_would_cross_it() {
        let bytes = tar_with_files(&[("a.log", b"aaaaa"), ("b.log", b"bbbbb"), ("c.log", b"c")]);
        let limits = ArchiveLimits {
            max_total_bytes: 10,
            ..ArchiveLimits::default()
        };
        let members = open(ArchiveKind::Tar, &bytes, &limits);
        assert_eq!(
            members.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["a.log", "b.log"],
            "the member that would cross the cap and every later one are left out"
        );
    }

    #[test]
    fn a_member_above_the_member_size_limit_is_listed_but_not_read() {
        let bytes = tar_with_files(&[("big.log", b"0123456789")]);
        let limits = ArchiveLimits {
            max_member_bytes: 5,
            ..ArchiveLimits::default()
        };
        let members = open(ArchiveKind::Tar, &bytes, &limits);
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].size, 10);
        assert_eq!(members[0].bytes, None);
    }

    #[test]
    fn the_default_limits_are_the_spec_numbers() {
        let limits = ArchiveLimits::default();
        assert_eq!(limits.max_members, 1000);
        assert_eq!(limits.max_total_bytes, 200 * 1024 * 1024);
        assert_eq!(limits.max_member_bytes, 50 * 1024 * 1024);
    }

    #[test]
    fn an_unreadable_archive_has_an_empty_listing() {
        let members = open(
            ArchiveKind::TarGzip,
            b"not a gzip stream",
            &ArchiveLimits::default(),
        );
        assert!(members.is_empty());
    }

    /// Yields the archive bytes until `readable` bytes have been read, then
    /// fails, the way a truncated or damaged archive file does mid-walk.
    struct FailingReader {
        data: Vec<u8>,
        position: usize,
        readable: usize,
    }

    impl Read for FailingReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.position >= self.readable {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "unreadable member",
                ));
            }
            let end = (self.position + buf.len())
                .min(self.readable)
                .min(self.data.len());
            let read = end - self.position;
            buf[..read].copy_from_slice(&self.data[self.position..end]);
            self.position = end;
            Ok(read)
        }
    }

    // REQ-110: one unreadable member must not throw away what was already
    // listed. The walk stops there and the archive is still delivered.
    #[test]
    fn an_unreadable_member_keeps_the_members_listed_before_it() {
        let bytes = tar_with_files(&[
            ("a.log", b"aaaaa"),
            ("b.log", b"bbbbb"),
            ("c.log", b"ccccc"),
        ]);
        // Each member is a 512-byte header plus its data padded to 512 bytes, so
        // "b.log"'s data starts at 1536. Failing inside it leaves "a.log" whole.
        let reader = FailingReader {
            data: bytes,
            position: 0,
            readable: 1538,
        };
        let members = open_tar(reader, &ArchiveLimits::default());
        assert_eq!(
            members.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            ["a.log"],
            "the member listed before the failure is kept and the walk stops"
        );
        assert_eq!(members[0].bytes.as_deref(), Some(&b"aaaaa"[..]));
    }

    #[test]
    fn member_names_store_backslashes_as_slashes_and_drop_a_leading_slash() {
        assert_eq!(member_name("logs\\a.log").as_deref(), Some("logs/a.log"));
        assert_eq!(member_name("/logs/a.log").as_deref(), Some("logs/a.log"));
        assert_eq!(member_name(""), None);
    }

    fn zip_with_files(files: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut writer = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (name, data) in files {
            writer
                .start_file(
                    *name,
                    zip::write::SimpleFileOptions::default()
                        .compression_method(zip::CompressionMethod::Deflated),
                )
                .expect("zip entry");
            writer.write_all(data).expect("zip write");
        }
        writer.finish().expect("zip finish").into_inner()
    }

    /// Rewrites the uncompressed size of `member` in its local file header and
    /// in its central directory entry, so the header declares `declared` bytes.
    fn declare_uncompressed_size(zip: &mut [u8], member: &str, declared: u32) {
        let mut patched = 0;
        for i in 0..zip.len().saturating_sub(4) {
            let (name_len_at, name_at, size_at) = match &zip[i..i + 4] {
                b"PK\x03\x04" => (i + 26, i + 30, i + 22),
                b"PK\x01\x02" => (i + 28, i + 46, i + 24),
                _ => continue,
            };
            let name_len =
                usize::from(u16::from_le_bytes([zip[name_len_at], zip[name_len_at + 1]]));
            if zip.get(name_at..name_at + name_len) == Some(member.as_bytes()) {
                zip[size_at..size_at + 4].copy_from_slice(&declared.to_le_bytes());
                patched += 1;
            }
        }
        assert_eq!(patched, 2, "local header and central directory entry");
    }

    fn listing(members: &[Member]) -> Vec<(&str, Option<&[u8]>)> {
        members
            .iter()
            .map(|m| (m.name.as_str(), m.bytes.as_deref()))
            .collect()
    }

    #[test]
    fn a_zip_is_listed_with_its_member_bytes() {
        let bytes = zip_with_files(&[("a.log", b"aaaaa"), ("b.log", b"bbbbb")]);
        let members = open(ArchiveKind::Zip, &bytes, &ArchiveLimits::default());
        assert_eq!(
            listing(&members),
            [
                ("a.log", Some(&b"aaaaa"[..])),
                ("b.log", Some(&b"bbbbb"[..]))
            ]
        );
    }

    #[test]
    fn a_zip_member_declared_above_the_member_limit_is_listed_without_bytes() {
        let bytes = zip_with_files(&[("big.log", &[b'x'; 2_000]), ("c.log", b"c")]);
        let limits = ArchiveLimits {
            max_member_bytes: 1_000,
            ..ArchiveLimits::default()
        };
        let members = open(ArchiveKind::Zip, &bytes, &limits);
        assert_eq!(
            listing(&members),
            [("big.log", None), ("c.log", Some(&b"c"[..]))]
        );
    }

    // #72: the header declares a small size, the member decompresses to far
    // more. Whatever the zip reader reports, the member's bytes are never
    // delivered and no delivered member is above the member limit.
    #[test]
    fn a_zip_member_whose_header_understates_its_size_is_never_delivered_above_the_limit() {
        let bomb = vec![b'x'; 20_000];
        for declared in [10, 1_000] {
            let mut bytes = zip_with_files(&[
                ("a.log", b"aaaaa"),
                ("bomb.log", &bomb),
                ("c.log", b"ccccc"),
            ]);
            declare_uncompressed_size(&mut bytes, "bomb.log", declared);
            let limits = ArchiveLimits {
                max_member_bytes: 1_000,
                ..ArchiveLimits::default()
            };
            let members = open(ArchiveKind::Zip, &bytes, &limits);
            assert_eq!(
                members
                    .first()
                    .map(|m| (m.name.as_str(), m.bytes.as_deref())),
                Some(("a.log", Some(&b"aaaaa"[..]))),
                "declared {declared}: the member before the lying one is kept"
            );
            for member in &members {
                if member.name == "bomb.log" {
                    assert_eq!(
                        member.bytes, None,
                        "declared {declared}: the lying member is listed without bytes"
                    );
                }
                if let Some(data) = &member.bytes {
                    assert!(
                        data.len() as u64 <= limits.max_member_bytes,
                        "declared {declared}: {} is delivered with {} bytes",
                        member.name,
                        data.len()
                    );
                }
            }
            let named =
                read_named_member(ArchiveKind::Zip, &bytes, &limits, |name| name == "bomb.log");
            assert!(
                named.is_none_or(|member| member.bytes.is_none()),
                "declared {declared}: the lying member is not delivered by name"
            );
        }
    }

    /// Appends one raw tar entry, declaring `declared` bytes in its header
    /// whatever the data holds.
    fn raw_tar_entry(
        out: &mut Vec<u8>,
        kind: tar::EntryType,
        name: &str,
        declared: u64,
        data: &[u8],
    ) {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).expect("tar path");
        header.set_entry_type(kind);
        header.set_size(declared);
        header.set_mode(0o644);
        header.set_cksum();
        out.extend_from_slice(header.as_bytes());
        out.extend_from_slice(data);
        let padding = (512 - data.len() % 512) % 512;
        out.resize(out.len() + padding, 0);
    }

    fn raw_pax_size(out: &mut Vec<u8>, size: u64) {
        let body = format!(" size={size}\n");
        let mut len = body.len() + 1;
        while body.len() + len.to_string().len() != len {
            len = body.len() + len.to_string().len();
        }
        let record = format!("{len}{body}");
        raw_tar_entry(
            out,
            tar::EntryType::XHeader,
            "PaxHeader",
            record.len() as u64,
            record.as_bytes(),
        );
    }

    /// a.log, then middle.log with the given header and optional PAX size,
    /// then c.log.
    fn tar_with_declared_sizes(header_size: u64, pax_size: Option<u64>, data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        raw_tar_entry(&mut out, tar::EntryType::Regular, "a.log", 5, b"aaaaa");
        if let Some(pax) = pax_size {
            raw_pax_size(&mut out, pax);
        }
        raw_tar_entry(
            &mut out,
            tar::EntryType::Regular,
            "middle.log",
            header_size,
            data,
        );
        raw_tar_entry(&mut out, tar::EntryType::Regular, "c.log", 5, b"ccccc");
        out.extend_from_slice(&[0; 1024]);
        out
    }

    fn tar_formats(bytes: &[u8]) -> Vec<(ArchiveKind, Vec<u8>)> {
        use std::io::Write;
        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(bytes).expect("gzip write");
        let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
        bz.write_all(bytes).expect("bzip2 write");
        let mut xz = lzma_rust2::XzWriter::new(Vec::new(), lzma_rust2::XzOptions::with_preset(1))
            .expect("xz writer");
        xz.write_all(bytes).expect("xz write");
        vec![
            (ArchiveKind::Tar, bytes.to_vec()),
            (ArchiveKind::TarGzip, gz.finish().expect("gzip")),
            (ArchiveKind::TarBzip2, bz.finish().expect("bzip2")),
            (ArchiveKind::TarXz, xz.finish().expect("xz")),
        ]
    }

    fn assert_within(members: &[Member], limits: &ArchiveLimits) {
        for member in members {
            if let Some(data) = &member.bytes {
                assert!(
                    data.len() as u64 <= limits.max_member_bytes,
                    "{} is delivered with {} bytes",
                    member.name,
                    data.len()
                );
            }
        }
    }

    // #87: the header declares a small size, the PAX record declares the real,
    // large one. The member is listed without bytes, by listing and by name.
    #[test]
    fn a_tar_member_whose_pax_size_exceeds_its_small_header_is_listed_without_bytes() {
        let big = vec![b'x'; 20_000];
        let limits = ArchiveLimits {
            max_member_bytes: 1_000,
            ..ArchiveLimits::default()
        };
        for declared in [0, 10, 1_000] {
            let tar = tar_with_declared_sizes(declared, Some(20_000), &big);
            for (kind, bytes) in tar_formats(&tar) {
                let members = open(kind, &bytes, &limits);
                assert_eq!(
                    listing(&members),
                    [
                        ("a.log", Some(&b"aaaaa"[..])),
                        ("middle.log", None),
                        ("c.log", Some(&b"ccccc"[..]))
                    ],
                    "{kind:?}, header {declared}"
                );
                assert_eq!(members[1].size, 20_000, "{kind:?}");
                assert_within(&members, &limits);
                let named = read_named_member(kind, &bytes, &limits, |name| name == "middle.log");
                assert_eq!(
                    named,
                    Some(Member {
                        name: "middle.log".to_string(),
                        size: 20_000,
                        bytes: None
                    }),
                    "{kind:?}, header {declared}"
                );
            }
        }
    }

    #[test]
    fn a_tar_member_whose_pax_size_exceeds_the_total_budget_ends_the_walk() {
        let data = vec![b'x'; 600];
        let tar = tar_with_declared_sizes(1, Some(600), &data);
        let limits = ArchiveLimits {
            max_member_bytes: 1_000,
            max_total_bytes: 500,
            ..ArchiveLimits::default()
        };
        for (kind, bytes) in tar_formats(&tar) {
            let members = open(kind, &bytes, &limits);
            assert_eq!(
                listing(&members),
                [("a.log", Some(&b"aaaaa"[..]))],
                "{kind:?}"
            );
            for name in ["middle.log", "c.log"] {
                assert_eq!(
                    read_named_member(kind, &bytes, &limits, |n| n == name),
                    None,
                    "{kind:?}, {name}"
                );
            }
        }
    }

    // The PAX record overrides the header in both directions: a large header
    // size does not hide a small member, and a small PAX size delivers only
    // the bytes it covers.
    #[test]
    fn a_tar_member_follows_its_pax_size_when_the_header_overstates_or_understates() {
        let limits = ArchiveLimits {
            max_member_bytes: 1_000,
            ..ArchiveLimits::default()
        };
        let overstated = tar_with_declared_sizes(20_000, Some(6), b"middle");
        for (kind, bytes) in tar_formats(&overstated) {
            let members = open(kind, &bytes, &limits);
            assert_eq!(
                listing(&members),
                [
                    ("a.log", Some(&b"aaaaa"[..])),
                    ("middle.log", Some(&b"middle"[..])),
                    ("c.log", Some(&b"ccccc"[..]))
                ],
                "{kind:?}"
            );
            assert_eq!(members[1].size, 6, "{kind:?}");
            let named = read_named_member(kind, &bytes, &limits, |name| name == "middle.log");
            assert_eq!(
                named.and_then(|m| m.bytes).as_deref(),
                Some(&b"middle"[..]),
                "{kind:?}"
            );
        }

        let big = vec![b'x'; 20_000];
        for (header, pax) in [
            (20_000, Some(10)),
            (10, None),
            (20_000, None),
            (1_000, None),
        ] {
            let tar = tar_with_declared_sizes(header, pax, &big);
            for (kind, bytes) in tar_formats(&tar) {
                let members = open(kind, &bytes, &limits);
                assert_eq!(
                    members
                        .first()
                        .map(|m| (m.name.as_str(), m.bytes.as_deref())),
                    Some(("a.log", Some(&b"aaaaa"[..]))),
                    "{kind:?}, header {header}, pax {pax:?}"
                );
                assert_within(&members, &limits);
                let middle = members.iter().find(|m| m.name == "middle.log");
                let effective = pax.unwrap_or(header);
                let expected =
                    (effective <= limits.max_member_bytes).then(|| vec![b'x'; effective as usize]);
                assert_eq!(
                    middle.map(|m| m.bytes.clone()),
                    Some(expected.clone()),
                    "{kind:?}, header {header}, pax {pax:?}"
                );
                let named = read_named_member(kind, &bytes, &limits, |name| name == "middle.log");
                assert_eq!(
                    named.map(|m| m.bytes),
                    Some(expected),
                    "{kind:?}, header {header}, pax {pax:?}"
                );
            }
        }
    }

    #[test]
    fn a_tar_member_whose_header_or_pax_size_runs_past_the_end_keeps_earlier_members() {
        let limits = ArchiveLimits {
            max_member_bytes: 1_000,
            ..ArchiveLimits::default()
        };
        for (header, pax) in [(900, None), (3, Some(900)), (3, Some(50_000))] {
            let mut tar = Vec::new();
            raw_tar_entry(&mut tar, tar::EntryType::Regular, "a.log", 5, b"aaaaa");
            if let Some(pax) = pax {
                raw_pax_size(&mut tar, pax);
            }
            raw_tar_entry(&mut tar, tar::EntryType::Regular, "middle.log", header, b"");
            tar.extend_from_slice(b"abc");
            for (kind, bytes) in tar_formats(&tar) {
                let members = open(kind, &bytes, &limits);
                assert_eq!(
                    members
                        .first()
                        .map(|m| (m.name.as_str(), m.bytes.as_deref())),
                    Some(("a.log", Some(&b"aaaaa"[..]))),
                    "{kind:?}, header {header}, pax {pax:?}"
                );
                assert_within(&members, &limits);
            }
        }
    }

    /// A reader that yields far more than any declared size and counts what
    /// was taken from it.
    struct CountingReader {
        remaining: usize,
        consumed: usize,
    }

    impl Read for CountingReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.remaining);
            buf[..n].fill(b'x');
            self.remaining -= n;
            self.consumed += n;
            Ok(n)
        }
    }

    #[test]
    fn the_shared_member_read_stops_one_byte_past_the_limit() {
        let limits = ArchiveLimits {
            max_member_bytes: 1_000,
            max_total_bytes: 10_000,
            ..ArchiveLimits::default()
        };
        let walk = Walk::new(&limits);
        let mut reader = CountingReader {
            remaining: 20_000,
            consumed: 0,
        };
        assert_eq!(read_member(&walk, &mut reader, 10), Some((1_001, None)));
        assert_eq!(reader.consumed, 1_001);

        let mut exact = CountingReader {
            remaining: 1_000,
            consumed: 0,
        };
        let (counted, bytes) = read_member(&walk, &mut exact, 10).expect("exact member");
        assert_eq!(counted, 1_000);
        assert_eq!(bytes.map(|b| b.len()), Some(1_000));

        let tight = ArchiveLimits {
            max_total_bytes: 500,
            ..limits
        };
        let walk = Walk::new(&tight);
        let mut reader = CountingReader {
            remaining: 600,
            consumed: 0,
        };
        assert_eq!(read_member(&walk, &mut reader, 10), None);
    }

    #[test]
    fn tar_extension_records_are_bounded_by_the_whole_stream_limit() {
        let big = vec![b'x'; 20_000];
        let limits = ArchiveLimits {
            max_member_bytes: 1_000,
            max_total_bytes: 10_000,
            ..ArchiveLimits::default()
        };
        for kind in [
            tar::EntryType::GNULongName,
            tar::EntryType::GNULongLink,
            tar::EntryType::XHeader,
            tar::EntryType::XGlobalHeader,
            tar::EntryType::Directory,
        ] {
            let mut tar = Vec::new();
            raw_tar_entry(&mut tar, tar::EntryType::Regular, "a.log", 5, b"aaaaa");
            raw_tar_entry(&mut tar, kind, "extension", big.len() as u64, &big);
            raw_tar_entry(&mut tar, tar::EntryType::Regular, "c.log", 5, b"ccccc");
            tar.extend_from_slice(&[0; 1024]);
            let mut reader = Cursor::new(tar.clone());
            let members = scan_tar_within(&mut reader, &limits, 4_096, |_| Scan::Keep);
            assert_eq!(
                listing(&members),
                [("a.log", Some(&b"aaaaa"[..]))],
                "{kind:?}"
            );
            assert!(
                reader.position() <= 4_097,
                "{kind:?}: {}",
                reader.position()
            );
            let named = scan_tar_within(&mut Cursor::new(tar), &limits, 4_096, |name| {
                if name == "c.log" {
                    Scan::Take
                } else {
                    Scan::Pass
                }
            });
            assert!(named.is_empty(), "{kind:?}");
        }
    }

    #[test]
    fn compressed_tar_extension_records_above_the_stream_limit_keep_earlier_members() {
        let limits = ArchiveLimits {
            max_member_bytes: 1_000,
            max_total_bytes: 10_000,
            ..ArchiveLimits::default()
        };
        let big = vec![b'x'; (limits.max_total_bytes + TAR_METADATA_BYTES) as usize];
        let mut tar = Vec::new();
        raw_tar_entry(&mut tar, tar::EntryType::Regular, "a.log", 5, b"aaaaa");
        raw_tar_entry(
            &mut tar,
            tar::EntryType::GNULongName,
            "././@LongLink",
            big.len() as u64,
            &big,
        );
        raw_tar_entry(&mut tar, tar::EntryType::Regular, "c.log", 5, b"ccccc");
        tar.extend_from_slice(&[0; 1024]);
        for (kind, bytes) in tar_formats(&tar) {
            let members = open(kind, &bytes, &limits);
            assert_eq!(
                listing(&members),
                [("a.log", Some(&b"aaaaa"[..]))],
                "{kind:?}"
            );
            assert_eq!(
                read_named_member(kind, &bytes, &limits, |name| name == "c.log"),
                None,
                "{kind:?}"
            );
        }
    }

    #[test]
    fn ordinary_tar_extension_records_and_long_names_are_still_read() {
        let long = format!("{}.log", "n".repeat(180));
        let tar = tar_with_files(&[("a.log", b"aaaaa"), (long.as_str(), b"long")]);
        for (kind, bytes) in tar_formats(&tar) {
            let members = open(kind, &bytes, &ArchiveLimits::default());
            assert_eq!(
                listing(&members),
                [
                    ("a.log", Some(&b"aaaaa"[..])),
                    (long.as_str(), Some(&b"long"[..]))
                ],
                "{kind:?}"
            );
        }

        let mut exact = TarStream {
            inner: Cursor::new(vec![1u8, 2, 3]),
            remaining: 3,
            exceeded: false,
        };
        let mut data = Vec::new();
        exact
            .read_to_end(&mut data)
            .expect("a stream ending at the limit");
        assert_eq!(data, [1, 2, 3]);
    }

    #[test]
    fn an_xz_archive_asking_for_an_excessive_dictionary_is_not_opened() {
        use std::io::Write;
        let tar = tar_with_files(&[("a.log", b"aaaaa")]);
        let encode = |dict_size: u32| {
            let mut options = lzma_rust2::XzOptions::with_preset(1);
            options.lzma_options.dict_size = dict_size;
            let mut xz = lzma_rust2::XzWriter::new(Vec::new(), options).expect("xz writer");
            xz.write_all(&tar).expect("xz write");
            xz.finish().expect("xz")
        };
        let normal = encode(1 << 20);
        assert_eq!(
            listing(&open(
                ArchiveKind::TarXz,
                &normal,
                &ArchiveLimits::default()
            )),
            [("a.log", Some(&b"aaaaa"[..]))]
        );

        // Rewrite the dictionary property of the LZMA2 filter to 256 MiB and
        // repair the block header's CRC32.
        let mut excessive = normal;
        let header_len = (usize::from(excessive[12]) + 1) * 4;
        let crc_at = 12 + header_len - 4;
        let filter = (14..crc_at - 2)
            .find(|&i| excessive[i] == 0x21 && excessive[i + 1] == 1)
            .expect("LZMA2 filter");
        excessive[filter + 2] = 32;
        let mut crc = u32::MAX;
        for &byte in &excessive[12..crc_at] {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                crc = if crc & 1 != 0 {
                    (crc >> 1) ^ 0xEDB8_8320
                } else {
                    crc >> 1
                };
            }
        }
        excessive[crc_at..crc_at + 4].copy_from_slice(&(!crc).to_le_bytes());

        let mut decoder = xz_reader(&excessive);
        let mut data = Vec::new();
        let error = decoder
            .read_to_end(&mut data)
            .expect_err("dictionary limit");
        assert!(
            error.to_string().contains("mem_limit"),
            "unexpected error: {error}"
        );
        assert!(open(ArchiveKind::TarXz, &excessive, &ArchiveLimits::default()).is_empty());
        assert_eq!(
            read_named_member(
                ArchiveKind::TarXz,
                &excessive,
                &ArchiveLimits::default(),
                |name| name == "a.log"
            ),
            None
        );
    }
}
