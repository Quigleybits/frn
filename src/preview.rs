//! Reads a file for the edit pane: the first 64 KB for the live preview, or the whole file.
use crate::buffer::split;
use std::io::Read;
use std::path::Path;

pub const PREVIEW_BYTES: u64 = 64 * 1024;
pub const MAX_BYTES: u64 = 16 * 1024 * 1024;
/// The most lines that an open, a reload or a paste gives the editor: each line costs 25 B to 72 B beyond
/// its text, so a file of short lines under `MAX_BYTES` cannot fill hundreds of MiB.
pub const MAX_LINES: usize = 1 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageInfo {
    pub format: &'static str,
    pub dims: Option<(u32, u32)>,
    pub size: u64,
}

impl ImageInfo {
    pub fn summary(&self) -> String {
        match self.dims {
            Some((w, h)) => format!("{} image, {w} x {h}, {}", self.format, human(self.size)),
            None => format!("{} image, {}", self.format, human(self.size)),
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Content {
    /// `partial` is true when the read stopped before the end of the file.
    Text { lines: Vec<String>, partial: bool },
    /// Header metadata for a binary image file.
    Image(ImageInfo),
    /// One line that tells why the file does not show.
    Note(String),
    /// The one line of a confirmed `video`, `audio`, `document` or `archive` file (its kind), which `Enter` opens with
    /// `xdg-open`.
    Media(&'static str, String),
}

impl Content {
    pub fn line_count(&self) -> usize {
        match self {
            Content::Text { lines, .. } => lines.len(),
            Content::Image(_) | Content::Note(_) | Content::Media(..) => 1,
        }
    }
}

/// Match a file extension without allocating a lowercase copy of it.
#[inline(never)]
pub fn ext_in(ext: &str, choices: &[&str]) -> bool {
    choices.iter().any(|choice| ext.eq_ignore_ascii_case(choice))
}

/// The extensions of the files that Enter can open externally: the raster images first, then each video, audio,
/// document and archive extension of `media_header`.
#[cfg(feature = "desktop")]
pub const EXTERNAL: [&str; 53] = [
    "png", "jpg", "jpeg", "jpe", "jfif", "gif", "webp", "avif", "bmp", "tif", "tiff", "ico", "heic", "heif", "jxl",
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "mpg", "mpeg", "flv", "ogv", "mp3", "wav", "flac", "ogg", "opus", "m4a",
    "aac", "pdf", "docx", "xlsx", "pptx", "odt", "ods", "odp", "epub", "rtf", "zip", "7z", "rar", "gz", "tgz", "xz",
    "txz", "zst", "tzst", "bz2", "tbz2", "tar",
];

/// True when `path` has a recognized raster image filename extension (case-insensitive).
#[cfg(feature = "desktop")]
pub fn is_image_ext(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| ext_in(ext, crate::text::slice_to(&EXTERNAL, 15)))
}

/// True when `path` has the extension of an image, video, audio, document or archive file, which Enter can open
/// externally once its preview confirms the header (case-insensitive).
#[cfg(feature = "desktop")]
pub fn external_ext(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|ext| ext_in(ext, &EXTERNAL))
}

#[cfg(not(feature = "desktop"))]
pub fn is_image_ext(_path: &Path) -> bool {
    false
}

/// For an upper-case `ext` of a video, audio, document or archive file: its kind, and true when `bytes` start with its
/// header.
#[cfg(feature = "desktop")]
fn media_header(ext: &str, bytes: &[u8]) -> Option<(&'static str, bool)> {
    let at = |r: std::ops::Range<usize>| bytes.get(r).unwrap_or_default();
    Some(match ext {
        "MP4" | "M4V" => ("video", at(4..8) == b"ftyp"),
        "MOV" => ("video", matches!(at(4..8), b"ftyp" | b"moov" | b"mdat" | b"wide" | b"free")),
        "MKV" | "WEBM" => ("video", at(0..4) == b"\x1A\x45\xDF\xA3"),
        "AVI" => ("video", at(0..4) == b"RIFF" && at(8..12) == b"AVI "),
        "MPG" | "MPEG" => ("video", matches!(at(0..4), b"\0\0\x01\xBA" | b"\0\0\x01\xB3")),
        "FLV" => ("video", bytes.starts_with(b"FLV")),
        "OGV" => ("video", bytes.starts_with(b"OggS")),
        "MP3" => ("audio", at(0..3) == b"ID3" || matches!(bytes, [0xFF, b, ..] if b & 0xE0 == 0xE0)),
        "WAV" => ("audio", at(0..4) == b"RIFF" && at(8..12) == b"WAVE"),
        "FLAC" => ("audio", at(0..4) == b"fLaC"),
        "OGG" | "OPUS" => ("audio", at(0..4) == b"OggS"),
        "M4A" => ("audio", at(4..8) == b"ftyp"),
        "AAC" => ("audio", matches!(bytes, [0xFF, b, ..] if b & 0xF6 == 0xF0)),
        "PDF" => ("document", bytes.starts_with(b"%PDF-")),
        "DOCX" | "XLSX" | "PPTX" | "ODT" | "ODS" | "ODP" | "EPUB" => ("document", bytes.starts_with(b"PK\x03\x04")),
        "RTF" => ("document", bytes.starts_with(b"{\\rtf")),
        "ZIP" => ("archive", bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06")),
        "7Z" => ("archive", bytes.starts_with(b"7z\xBC\xAF\x27\x1C")),
        "RAR" => ("archive", bytes.starts_with(b"Rar!\x1A\x07")),
        "GZ" | "TGZ" => ("archive", bytes.starts_with(b"\x1F\x8B")),
        "XZ" | "TXZ" => ("archive", bytes.starts_with(b"\xFD7zXZ\0")),
        "ZST" | "TZST" => ("archive", bytes.starts_with(b"\x28\xB5\x2F\xFD")),
        "BZ2" | "TBZ2" => ("archive", bytes.starts_with(b"BZh")),
        "TAR" => ("archive", at(257..262) == b"ustar"),
        _ => return None,
    })
}

/// Parses format and pixel dimensions from the leading bytes of a binary image file without external crates.
#[cfg(feature = "desktop")]
pub fn parse_image(bytes: &[u8], size: u64) -> Option<ImageInfo> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let dims = (bytes.len() >= 24 && &bytes[8..16] == b"\0\0\0\rIHDR").then(|| {
            let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
            (w > 0 && h > 0).then_some((w, h))
        });
        return Some(ImageInfo { format: "PNG", dims: dims.flatten(), size });
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(ImageInfo { format: "JPEG", dims: jpeg_dims(bytes), size });
    }
    if (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) && bytes.len() >= 10 {
        let w = u32::from(u16::from_le_bytes([bytes[6], bytes[7]]));
        let h = u32::from(u16::from_le_bytes([bytes[8], bytes[9]]));
        return Some(ImageInfo { format: "GIF", dims: (w > 0 && h > 0).then_some((w, h)), size });
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(ImageInfo { format: "WebP", dims: webp_dims(bytes), size });
    }
    if let Some(format) = ftyp_image_format(bytes) {
        return Some(ImageInfo { format, dims: None, size });
    }
    if bytes.starts_with(b"BM") && bytes.len() >= 26 {
        let le = |i: usize| i32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        let (w, h) = (le(18).unsigned_abs(), le(22).unsigned_abs());
        let dims = (le(14) as u32 >= 40 && w > 0 && h > 0).then_some((w, h));
        return Some(ImageInfo { format: "BMP", dims, size });
    }
    let format = if bytes.starts_with(b"II\x2A\0") || bytes.starts_with(b"MM\0\x2A") {
        "TIFF"
    } else if bytes.starts_with(b"\0\0\x01\0") && bytes.len() >= 6 && u16::from_le_bytes([bytes[4], bytes[5]]) > 0 {
        "ICO"
    } else if bytes.starts_with(b"\xFF\x0A") || bytes.starts_with(b"\0\0\0\x0CJXL \r\n\x87\n") {
        "JXL"
    } else {
        return None;
    };
    Some(ImageInfo { format, dims: None, size })
}

#[cfg(feature = "desktop")]
fn jpeg_dims(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            break;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0x00 || marker == 0x01 || (0xD0..=0xD8).contains(&marker) {
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = usize::from(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
        if seg_len < 2 {
            break;
        }
        if matches!(marker, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF) {
            if seg_len >= 7 && i + 7 <= bytes.len() {
                let h = u32::from(u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]));
                let w = u32::from(u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]));
                if w > 0 && h > 0 {
                    return Some((w, h));
                }
            }
            break;
        }
        i = i.checked_add(seg_len)?;
    }
    None
}

#[cfg(feature = "desktop")]
fn webp_dims(bytes: &[u8]) -> Option<(u32, u32)> {
    let chunk = bytes.get(12..16)?;
    let (w, h) = match chunk {
        b"VP8 " if bytes.len() >= 30 && bytes[23..26] == [0x9d, 0x01, 0x2a] => {
            let w = u32::from(u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF);
            let h = u32::from(u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF);
            (w, h)
        }
        b"VP8L" if bytes.len() >= 25 && bytes[20] == 0x2f => {
            let bits = u32::from_le_bytes([bytes[21], bytes[22], bytes[23], bytes[24]]);
            ((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1)
        }
        b"VP8X" if bytes.len() >= 30 => {
            let w = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
            let h = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
            (w, h)
        }
        _ => return None,
    };
    (w > 0 && h > 0).then_some((w, h))
}

#[cfg(feature = "desktop")]
fn ftyp_image_format(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let box_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
    if box_size < 12 {
        return None;
    }
    let end = box_size.min(bytes.len()).min(256);
    // AVIF wins over HEIC, and HEIC over the generic HEIF brands, in the major or any compatible brand.
    let rank = |brand: &[u8; 4]| -> usize {
        match brand {
            b"avif" | b"avis" => 3,
            b"heic" | b"heix" | b"hevc" | b"hevx" => 2,
            b"mif1" | b"msf1" => 1,
            _ => 0,
        }
    };
    let compatible = bytes.get(16..end).unwrap_or_default().as_chunks().0;
    let best = bytes[8..12].as_chunks().0.iter().chain(compatible).map(rank).max()?;
    ["HEIF", "HEIC", "AVIF"].get(best.checked_sub(1)?).copied()
}

#[cfg(not(feature = "desktop"))]
fn media_header(_ext: &str, _bytes: &[u8]) -> Option<(&'static str, bool)> {
    None
}

#[cfg(not(feature = "desktop"))]
pub fn parse_image(_bytes: &[u8], _size: u64) -> Option<ImageInfo> {
    None
}

enum ReadRaw {
    Text {
        text: String,
        partial: bool,
    },
    Image(ImageInfo),
    Note(String),
    /// Transient verification/read failure that must not cache a file stamp so later refreshes retry.
    UncachedNote(String),
    Media(&'static str, String),
}

#[cfg(test)]
thread_local! {
    static FAIL_FSTATFS_ONCE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Injects one transient `fstatfs` failure on the next `is_virtual_fs_fd` call on this thread (test-only).
#[cfg(test)]
pub(crate) fn fail_fstatfs_once() {
    FAIL_FSTATFS_ONCE.with(|flag| flag.set(true));
}

/// The identity, size and times of a file, the same while it does not change.
#[cfg(feature = "git")]
pub fn fingerprint(m: &std::fs::Metadata) -> [i64; 7] {
    use std::os::unix::fs::MetadataExt;
    [m.dev() as i64, m.ino() as i64, m.len() as i64, m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()]
}

/// True when `fd` resides on procfs or sysfs; fails closed on `fstatfs` errors.
pub(crate) fn is_virtual_fs_fd(fd: libc::c_int) -> std::io::Result<bool> {
    #[cfg(test)]
    if FAIL_FSTATFS_ONCE.with(|flag| flag.replace(false)) {
        return Err(crate::fsio::os_err(libc::EIO));
    }
    // SAFETY: `fstatfs` writes into valid zero-initialized stack storage for `fd`.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstatfs(fd, &mut st) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(matches!(st.f_type, libc::PROC_SUPER_MAGIC | libc::SYSFS_MAGIC))
}

fn is_virtual_fs(file: &std::fs::File) -> std::io::Result<bool> {
    use std::os::fd::AsRawFd;
    is_virtual_fs_fd(file.as_raw_fd())
}

fn read_raw_at(
    logical_path: &Path,
    open_path: &Path,
    meta: std::io::Result<std::fs::Metadata>,
    limit: u64,
    allow_large_image: bool,
) -> ReadRaw {
    use std::os::unix::fs::MetadataExt;
    let (size, expected_id) = match meta {
        Ok(m) if m.is_file() => (m.len(), (m.dev(), m.ino())),
        // An open of a FIFO, socket or device can block, and the preview runs on each selection move.
        Ok(_) => return ReadRaw::Note("not a regular file".into()),
        Err(e) => return ReadRaw::Note(format!("cannot read the file: {e}")),
    };
    let ext_hint = if allow_large_image && cfg!(feature = "desktop") { " · Alt-O: external" } else { "" };
    // A save reads a file of any size, to check it against the disk.
    let large = size > MAX_BYTES.max(limit);
    // Only a read that can show media uses the extension, so the others make no copy of it.
    let ext = match allow_large_image {
        true => logical_path.extension().map(|e| e.to_string_lossy().to_ascii_uppercase()).unwrap_or_default(),
        false => String::new(),
    };
    if large && !(allow_large_image && (is_image_ext(logical_path) || media_header(&ext, &[]).is_some())) {
        return ReadRaw::Note(format!("file too large to open, {}{ext_hint}", human(size)));
    }
    let mut options = std::fs::OpenOptions::new();
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK | libc::O_NOCTTY);
    let file = match options.read(true).open(open_path) {
        Ok(file) => file,
        Err(e) => return ReadRaw::Note(format!("cannot read the file: {e}")),
    };
    // The open file is checked again: another program can put a FIFO at the path after the first check.
    let Ok(fmeta) = file.metadata() else {
        return ReadRaw::Note("not a regular file".into());
    };
    if !fmeta.is_file() {
        return ReadRaw::Note("not a regular file".into());
    }
    if open_path != logical_path && (fmeta.dev(), fmeta.ino()) != expected_id {
        return ReadRaw::Note("cannot read the file: target changed".into());
    }
    match is_virtual_fs(&file) {
        Ok(true) => return ReadRaw::Note("virtual filesystem file is not read".into()),
        Ok(false) => {}
        Err(e) => return ReadRaw::UncachedNote(format!("cannot check filesystem: {e}")),
    }
    let want = limit.min(size);
    let cap = (want as usize).min(MAX_BYTES as usize).saturating_add(1);
    let mut bytes = Vec::with_capacity(cap);
    if let Err(e) = (&file).take(want.saturating_add(1)).read_to_end(&mut bytes) {
        return ReadRaw::Note(format!("cannot read the file: {e}"));
    }
    let partial = want < size || bytes.len() as u64 != size;
    bytes.truncate(want as usize);
    if allow_large_image && let Some((kind, true)) = media_header(&ext, &bytes) {
        return ReadRaw::Media(kind, format!("{ext} {kind}, {} · Enter or Alt-O: external", human(size)));
    }
    if large {
        return match parse_image(&bytes, size).filter(|_| is_image_ext(logical_path)) {
            Some(info) => ReadRaw::Image(info),
            None => ReadRaw::Note(format!("file too large to open, {}{ext_hint}", human(size))),
        };
    }
    if bytes.contains(&0) {
        return match parse_image(&bytes, size) {
            Some(info) => ReadRaw::Image(info),
            None => ReadRaw::Note(format!("binary file, {}{ext_hint}", human(size))),
        };
    }
    match String::from_utf8(bytes) {
        Ok(text) => ReadRaw::Text { text, partial },
        // A partial read can stop inside a character: keep the complete part.
        Err(e) if partial && e.utf8_error().error_len().is_none() => {
            let valid = e.utf8_error().valid_up_to();
            let mut bytes = e.into_bytes();
            bytes.truncate(valid);
            ReadRaw::Text { text: String::from_utf8(bytes).unwrap_or_default(), partial: true }
        }
        Err(e) => match parse_image(e.as_bytes(), size) {
            Some(info) => ReadRaw::Image(info),
            None => ReadRaw::Note(format!("not UTF-8, {}{ext_hint}", human(size))),
        },
    }
}

/// The text of a regular file, up to `limit` bytes, and true when the read stopped before the end or the file changed
/// its size after the first check. The error is a note that tells why the file does not show.
#[cfg(test)]
pub fn read(path: &Path, limit: u64) -> Result<(String, bool), String> {
    read_known(path, path.metadata(), limit)
}

/// `read` with the metadata of `path` that the caller has already read, so the read needs no call of its own for it.
#[inline]
pub fn read_known(path: &Path, meta: std::io::Result<std::fs::Metadata>, limit: u64) -> Result<(String, bool), String> {
    read_known_at(path, path, meta, limit)
}

/// Like `read_known`, opening `open_path` (e.g. `/proc/self/fd/<fd>`) while verifying `(dev, ino)` against `meta`.
#[inline(never)]
pub fn read_known_at(
    logical_path: &Path,
    open_path: &Path,
    meta: std::io::Result<std::fs::Metadata>,
    limit: u64,
) -> Result<(String, bool), String> {
    match read_raw_at(logical_path, open_path, meta, limit, false) {
        ReadRaw::Text { text, partial, .. } => Ok((text, partial)),
        ReadRaw::Image(info) => Err(info.summary()),
        ReadRaw::Note(note) | ReadRaw::UncachedNote(note) | ReadRaw::Media(_, note) => Err(note),
    }
}

fn to_content(raw: ReadRaw, limit: u64) -> Content {
    match raw {
        ReadRaw::Text { text, partial } => {
            let mut lines = split(&text);
            if partial && !text.is_empty() && !text.ends_with('\n') {
                lines.pop(); // The read stopped inside the last line.
            }
            // The read stopped inside the first line.
            if lines.is_empty() {
                let hint = if cfg!(feature = "desktop") { " · Alt-O: external" } else { "" };
                return Content::Note(format!("the first line is longer than {} KB{hint}", limit / 1024));
            }
            Content::Text { lines, partial }
        }
        ReadRaw::Image(info) => Content::Image(info),
        ReadRaw::Note(note) | ReadRaw::UncachedNote(note) => Content::Note(note),
        ReadRaw::Media(kind, line) => Content::Media(kind, line),
    }
}

/// The live preview of a file, reusing metadata the caller already fetched.
#[cfg(test)]
pub fn load_known(path: &Path, meta: std::io::Result<std::fs::Metadata>, limit: u64) -> Content {
    to_content(read_raw_at(path, path, meta, limit, true), limit)
}

/// Opens `path` once via `O_PATH | O_CLOEXEC`, validates containment against `root` via kernel `beneath()` (catching
/// leaf symlinks, parent-directory symlinks, and cross-mount/namespace prefix spoofs), and reads directly from
/// `/proc/self/fd/<fd>` without reopening the pathname.
/// Calls `skip_if` with `(meta, outside_target)` before reading bytes; returning `true` skips the read (`None`).
pub(crate) fn load_in_meta(
    path: &Path,
    root: Option<&crate::app::RootPin>,
    limit: u64,
    skip_if: impl FnOnce(&std::fs::Metadata, Option<&Path>) -> bool,
) -> Option<(Option<std::fs::Metadata>, Option<std::path::PathBuf>, Content)> {
    let opath = match crate::fsio::open_at(libc::AT_FDCWD, path, libc::O_PATH) {
        Ok(f) => f,
        Err(e) => return Some((None, None, Content::Note(format!("cannot read the file: {e}")))),
    };
    let meta = match opath.metadata() {
        Ok(m) => m,
        Err(e) => return Some((None, None, Content::Note(format!("cannot read the file: {e}")))),
    };
    let mut outside = None;
    if let Some(root) = root {
        match crate::app::beneath(root, &opath) {
            crate::app::Beneath::Inside(_) => {}
            crate::app::Beneath::Outside(target) => outside = Some(target),
            crate::app::Beneath::Replaced => {
                return Some((None, None, Content::Note("folder boundary changed".into())));
            }
            crate::app::Beneath::Unchecked(e) => {
                return Some((None, None, Content::Note(format!("cannot verify file location: {e}"))));
            }
        }
    }
    if skip_if(&meta, outside.as_deref()) {
        return None;
    }
    if let Some(out) = outside {
        let note = format!("symlink outside folder → {}", crate::text::clean(&crate::pathbar::shown(&out)));
        return Some((Some(meta), Some(out), Content::Note(note)));
    }
    let raw = read_raw_at(path, &crate::fsio::fd_path(&opath), Ok(meta.clone()), limit, true);
    let cache_meta = (!matches!(raw, ReadRaw::UncachedNote(_))).then_some(meta);
    Some((cache_meta, None, to_content(raw, limit)))
}

/// The live preview of a file, verifying containment against a pinned `RootPin`.
#[cfg(test)]
pub(crate) fn load_in_pin(path: &Path, root: &crate::app::RootPin, limit: u64) -> Content {
    load_in_meta(path, Some(root), limit, |_, _| false).expect("never skipped").2
}

/// The live preview of a file, refusing to silently read targets resolving outside `root`.
#[cfg(test)]
pub fn load_in(path: &Path, root: Option<&Path>, limit: u64) -> Content {
    let pin = match root {
        Some(r) => match crate::app::pin_dir(r, None, false, None) {
            crate::app::ResolveDir::Ok(p) => Some(p),
            _ => return Content::Note("cannot verify folder location".into()),
        },
        None => None,
    };
    load_in_meta(path, pin.as_ref(), limit, |_, _| false).expect("never skipped").2
}

/// The live preview of a file. The lines keep tabs and control characters; the edit pane cleans them.
#[cfg(test)]
pub fn load(path: &Path, limit: u64) -> Content {
    load_known(path, path.metadata(), limit)
}

/// A size in tenths of a KB or a MB. Pure `u64` arithmetic with tie-to-even rounding gives what `{:.1}` of the exact
/// quotient gives, without floating-point or 128-bit division/formatting code.
pub fn human(size: u64) -> String {
    let (unit, name) = match size {
        0..1024 => return format!("{size} B"),
        1024..1_048_576 => (1024u64, "KB"),
        _ => (1_048_576u64, "MB"),
    };
    let whole = size / unit;
    let frac10 = (size % unit) * 10;
    let tenth = frac10 / unit;
    let r = frac10 % unit;
    let bump = u64::from(2 * r > unit || (2 * r == unit && tenth % 2 == 1));
    let (whole, tenth) = if tenth + bump == 10 { (whole + 1, 0) } else { (whole, tenth + bump) };
    format!("{whole}.{tenth} {name}")
}
