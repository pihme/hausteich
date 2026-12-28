//! Opening the archive kinds the IMAP Rinnsal walks one level deep.
//!
//! A zip, a tar, or a tar compressed with gzip, bzip2 or xz is recognized by a
//! case-insensitive filename suffix (4.1). Opening is bounded: at most
//! [`MAX_MEMBERS`] file members, at most [`MAX_TOTAL_BYTES`] of summed declared
//! member size, and no member above [`MAX_MEMBER_BYTES`] is read. An archive
//! that cannot be read, including an encrypted one, yields an empty listing so
//! that the file itself can still be delivered and fetched.

use std::io::{Cursor, Read};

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
    match kind {
        ArchiveKind::Zip => open_zip(bytes, limits),
        ArchiveKind::Tar => open_tar(Cursor::new(bytes), limits),
        ArchiveKind::TarGzip => open_tar(flate2::read::GzDecoder::new(Cursor::new(bytes)), limits),
        ArchiveKind::TarBzip2 => open_tar(bzip2::read::BzDecoder::new(Cursor::new(bytes)), limits),
        ArchiveKind::TarXz => {
            open_tar(lzma_rust2::XzReader::new(Cursor::new(bytes), false), limits)
        }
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
}

impl<'a> Walk<'a> {
    fn new(limits: &'a ArchiveLimits) -> Self {
        Self {
            limits,
            members: Vec::new(),
            total_bytes: 0,
        }
    }

    /// Whether one more member of this declared size stays inside both caps.
    fn accepts(&self, size: u64) -> bool {
        self.members.len() < self.limits.max_members
            && self.total_bytes.saturating_add(size) <= self.limits.max_total_bytes
    }

    fn push(&mut self, name: String, size: u64, bytes: Option<Vec<u8>>) {
        self.total_bytes = self.total_bytes.saturating_add(size);
        self.members.push(Member { name, size, bytes });
    }

    fn wants_bytes(&self, size: u64) -> bool {
        size <= self.limits.max_member_bytes
    }

    fn finish(self) -> Vec<Member> {
        self.members
    }
}

fn open_zip(bytes: &[u8], limits: &ArchiveLimits) -> Vec<Member> {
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
        let bytes = if walk.wants_bytes(size) {
            let mut data = Vec::new();
            if file.read_to_end(&mut data).is_err() {
                break;
            }
            Some(data)
        } else {
            None
        };
        walk.push(name, size, bytes);
    }
    walk.finish()
}

fn open_tar<R: Read>(reader: R, limits: &ArchiveLimits) -> Vec<Member> {
    let mut archive = tar::Archive::new(reader);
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
        let Ok(size) = entry.header().size() else {
            break;
        };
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
        let bytes = if walk.wants_bytes(size) {
            let mut data = Vec::new();
            if entry.read_to_end(&mut data).is_err() {
                break;
            }
            Some(data)
        } else {
            None
        };
        walk.push(name, size, bytes);
    }
    walk.finish()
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
}
