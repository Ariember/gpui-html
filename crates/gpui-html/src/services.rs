//! Controlled resource loading, project-root containment, and link policy.

use std::fs::File;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use gpui_html_protocol::HtmlError;
use percent_encoding::percent_decode_str;
use url::Url;

#[cfg(windows)]
use std::ffi::{OsString, c_void};
#[cfg(not(windows))]
use std::fs;
#[cfg(windows)]
use std::fs::OpenOptions;
#[cfg(windows)]
use std::iter::once;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::os::windows::ffi::{OsStrExt, OsStringExt};
#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::io::AsRawHandle;

#[cfg(windows)]
use windows_sys::Win32::Foundation as winfound;
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem as winfs;

/// Host-injected resource loader for static and interactive HTML previews.
///
/// Implementations must enforce origin isolation, path normalization, and byte limits
/// before allocating buffers for untrusted resource references.
pub trait ResourceResolver: Send + Sync {
    /// Reads the resource identified by `path`, rejecting access outside the allowed
    /// policy (`HtmlError::ResourceDenied`) or exceeding `limit` bytes
    /// (`HtmlError::ResourceLimit`).
    fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>, HtmlError>;
}

/// Strictly confined local directory root implementing [`ResourceResolver`].
///
/// All lookups must be relative paths inside the canonicalized local directory.
/// Remote URLs, `file:` URLs, drive/root paths, UNC shares, device paths, symlinks,
/// NTFS reparse points, alternate data streams, and post-open handle escapes are denied.
#[derive(Debug, Clone)]
pub struct ProjectRoot {
    canonical_root: PathBuf,
    #[cfg(windows)]
    root_dos_prefix: Vec<u16>,
    #[cfg(windows)]
    root_nt_prefix: Vec<u16>,
    #[cfg(windows)]
    volume_serial: u32,
}

impl ProjectRoot {
    /// Creates a confined project root anchored at an existing local directory.
    ///
    /// Rejects non-existent paths, non-directories, empty/NUL paths, UNC network shares,
    /// mapped network drives, and Win32 device namespace paths.
    pub fn new(root: impl AsRef<Path>) -> Result<Self, HtmlError> {
        Self::new_inner(root.as_ref())
    }

    #[cfg(windows)]
    fn new_inner(root: &Path) -> Result<Self, HtmlError> {
        reject_unsafe_root_input(root)?;

        let share = winfs::FILE_SHARE_READ | winfs::FILE_SHARE_WRITE | winfs::FILE_SHARE_DELETE;
        let dir_handle = OpenOptions::new()
            .access_mode(winfs::FILE_READ_ATTRIBUTES)
            .share_mode(share)
            .custom_flags(winfs::FILE_FLAG_BACKUP_SEMANTICS)
            .open(root)
            .map_err(|_| HtmlError::ResourceDenied)?;

        let handle: winfound::HANDLE = dir_handle.as_raw_handle();

        // SAFETY: `handle` is an open Win32 directory handle borrowed from `dir_handle`.
        let file_type = unsafe { winfs::GetFileType(handle) };
        if file_type != winfs::FILE_TYPE_DISK {
            return Err(HtmlError::ResourceDenied);
        }

        let mut info = winfs::BY_HANDLE_FILE_INFORMATION::default();
        let info_ptr = std::ptr::from_mut(&mut info);
        // SAFETY: `handle` is open and `info_ptr` points to a valid `BY_HANDLE_FILE_INFORMATION`.
        let ok = unsafe { winfs::GetFileInformationByHandle(handle, info_ptr) };
        if ok == winfound::FALSE {
            return Err(HtmlError::ResourceDenied);
        }
        if (info.dwFileAttributes & winfs::FILE_ATTRIBUTE_DIRECTORY) == 0
            || (info.dwFileAttributes & winfs::FILE_ATTRIBUTE_DEVICE) != 0
        {
            return Err(HtmlError::ResourceDenied);
        }

        let dos_flags = winfs::FILE_NAME_NORMALIZED | winfs::VOLUME_NAME_DOS;
        let root_dos = final_path_by_handle(handle, dos_flags)?;
        if !is_local_dos_final_path(&root_dos) {
            return Err(HtmlError::ResourceDenied);
        }

        let nt_flags = winfs::FILE_NAME_NORMALIZED | winfs::VOLUME_NAME_NT;
        let root_nt = final_path_by_handle(handle, nt_flags)?;
        if is_network_nt_path(&root_nt) {
            return Err(HtmlError::ResourceDenied);
        }

        let canonical_root = PathBuf::from(OsString::from_wide(&root_dos));
        let root_dos_prefix = ensure_trailing_backslash(root_dos);
        let root_nt_prefix = ensure_trailing_backslash(root_nt);

        Ok(Self {
            canonical_root,
            root_dos_prefix,
            root_nt_prefix,
            volume_serial: info.dwVolumeSerialNumber,
        })
    }

    #[cfg(not(windows))]
    fn new_inner(root: &Path) -> Result<Self, HtmlError> {
        let os = root.as_os_str();
        if os.is_empty() || os.as_encoded_bytes().contains(&0) {
            return Err(HtmlError::ResourceDenied);
        }

        let canonical_root = fs::canonicalize(root).map_err(|_| HtmlError::ResourceDenied)?;
        let meta = fs::metadata(&canonical_root).map_err(|_| HtmlError::ResourceDenied)?;
        if !meta.is_dir() {
            return Err(HtmlError::ResourceDenied);
        }

        Ok(Self { canonical_root })
    }

    #[cfg(windows)]
    fn read_segments(&self, segments: &[String], limit: usize) -> Result<Vec<u8>, HtmlError> {
        let (file_name, parent_dirs) = segments.split_last().ok_or(HtmlError::ResourceDenied)?;

        let mut candidate = self.canonical_root.clone();
        for dir in parent_dirs {
            candidate.push(dir);
            verify_intermediate_dir(&candidate)?;
        }
        candidate.push(file_name);

        let share = winfs::FILE_SHARE_READ | winfs::FILE_SHARE_WRITE | winfs::FILE_SHARE_DELETE;
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(share)
            .custom_flags(winfs::FILE_FLAG_OPEN_REPARSE_POINT)
            .open(&candidate)
            .map_err(|_| HtmlError::ResourceDenied)?;

        let file_size = verify_opened_file_handle(
            &file,
            &self.root_dos_prefix,
            &self.root_nt_prefix,
            self.volume_serial,
        )?;

        read_bounded(&mut file, file_size, limit)
    }

    #[cfg(not(windows))]
    fn read_segments(&self, segments: &[String], limit: usize) -> Result<Vec<u8>, HtmlError> {
        let (file_name, parent_dirs) = segments.split_last().ok_or(HtmlError::ResourceDenied)?;

        let mut candidate = self.canonical_root.clone();
        for dir in parent_dirs {
            candidate.push(dir);
            let meta = fs::symlink_metadata(&candidate).map_err(|_| HtmlError::ResourceDenied)?;
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(HtmlError::ResourceDenied);
            }
        }
        candidate.push(file_name);

        let link_meta = fs::symlink_metadata(&candidate).map_err(|_| HtmlError::ResourceDenied)?;
        if link_meta.file_type().is_symlink() || !link_meta.is_file() {
            return Err(HtmlError::ResourceDenied);
        }

        let mut file = File::open(&candidate).map_err(|_| HtmlError::ResourceDenied)?;
        let opened_meta = file.metadata().map_err(|_| HtmlError::ResourceDenied)?;
        if !opened_meta.is_file() {
            return Err(HtmlError::ResourceDenied);
        }

        let final_path = fs::canonicalize(&candidate).map_err(|_| HtmlError::ResourceDenied)?;
        if final_path == self.canonical_root || !final_path.starts_with(&self.canonical_root) {
            return Err(HtmlError::ResourceDenied);
        }

        #[cfg(unix)]
        {
            let verified_meta = fs::metadata(&final_path).map_err(|_| HtmlError::ResourceDenied)?;
            if opened_meta.dev() != verified_meta.dev() || opened_meta.ino() != verified_meta.ino()
            {
                return Err(HtmlError::ResourceDenied);
            }
        }

        read_bounded(&mut file, opened_meta.len(), limit)
    }
}

impl ResourceResolver for ProjectRoot {
    fn read(&self, path: &str, limit: usize) -> Result<Vec<u8>, HtmlError> {
        let segments = normalize_relative_path(path)?;
        self.read_segments(&segments, limit)
    }
}

/// Validates a user-clicked navigation link against the allowed URL policy.
///
/// Accepts only:
/// - In-page fragment anchors (`#` or `#id`) without control characters or whitespace.
/// - Valid `http://` and `https://` URLs with a non-empty host and no embedded credentials.
///
/// Rejects `file:`, `javascript:`, `data:`, `blob:`, `ms-*`, relative paths, scheme-relative
/// URLs, backslash-obfuscated URLs, control characters, and credentialed URLs.
pub fn validate_link(href: &str) -> Result<String, HtmlError> {
    if href.chars().any(char::is_control) {
        return Err(HtmlError::ResourceDenied);
    }

    let trimmed = href.trim_matches(' ');
    if trimmed.is_empty() {
        return Err(HtmlError::ResourceDenied);
    }

    if trimmed.starts_with('#') {
        if trimmed.chars().any(char::is_whitespace) {
            return Err(HtmlError::ResourceDenied);
        }
        return Ok(trimmed.to_owned());
    }

    if trimmed.contains('\\') {
        return Err(HtmlError::ResourceDenied);
    }

    let after_scheme = strip_http_scheme(trimmed).ok_or(HtmlError::ResourceDenied)?;
    let raw_authority = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    if raw_authority.is_empty() || raw_authority.contains('@') {
        return Err(HtmlError::ResourceDenied);
    }

    let parsed = Url::parse(trimmed).map_err(|_| HtmlError::ResourceDenied)?;
    if !matches!(parsed.scheme(), "http" | "https") || parsed.cannot_be_a_base() {
        return Err(HtmlError::ResourceDenied);
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(HtmlError::ResourceDenied);
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(HtmlError::ResourceDenied);
    }

    Ok(parsed.as_str().to_owned())
}

fn strip_http_scheme(input: &str) -> Option<&str> {
    let bytes = input.as_bytes();
    if bytes.len() >= 7 && bytes[..7].eq_ignore_ascii_case(b"http://") {
        Some(&input[7..])
    } else if bytes.len() >= 8 && bytes[..8].eq_ignore_ascii_case(b"https://") {
        Some(&input[8..])
    } else {
        None
    }
}

fn normalize_relative_path(raw: &str) -> Result<Vec<String>, HtmlError> {
    if raw.is_empty() || raw.chars().any(char::is_control) {
        return Err(HtmlError::ResourceDenied);
    }
    if raw.starts_with('/') || raw.starts_with('\\') {
        return Err(HtmlError::ResourceDenied);
    }

    let path_part = raw.split(['?', '#']).next().unwrap_or("");
    if path_part.is_empty() || path_part.contains(':') || path_part.contains("\\\\") {
        return Err(HtmlError::ResourceDenied);
    }

    validate_percent_encoding(path_part)?;
    let decoded = percent_decode_str(path_part)
        .decode_utf8()
        .map_err(|_| HtmlError::ResourceDenied)?;

    if decoded.is_empty() || decoded.chars().any(char::is_control) {
        return Err(HtmlError::ResourceDenied);
    }
    if decoded.starts_with('/')
        || decoded.starts_with('\\')
        || decoded.ends_with('/')
        || decoded.ends_with('\\')
    {
        return Err(HtmlError::ResourceDenied);
    }
    if decoded.contains(':') || decoded.contains("\\\\") {
        return Err(HtmlError::ResourceDenied);
    }
    if decoded.chars().any(is_forbidden_path_char) {
        return Err(HtmlError::ResourceDenied);
    }
    if matches!(
        decoded.split(['/', '\\']).next_back(),
        None | Some("") | Some(".") | Some("..")
    ) {
        return Err(HtmlError::ResourceDenied);
    }

    let mut segments = Vec::new();
    for segment in decoded.split(['/', '\\']) {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." {
            if segments.pop().is_none() {
                return Err(HtmlError::ResourceDenied);
            }
            continue;
        }
        if !is_safe_path_segment(segment) {
            return Err(HtmlError::ResourceDenied);
        }
        segments.push(segment.to_owned());
    }

    if segments.is_empty() {
        return Err(HtmlError::ResourceDenied);
    }
    Ok(segments)
}

fn validate_percent_encoding(input: &str) -> Result<(), HtmlError> {
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len()
                || !bytes[i + 1].is_ascii_hexdigit()
                || !bytes[i + 2].is_ascii_hexdigit()
            {
                return Err(HtmlError::ResourceDenied);
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    Ok(())
}

fn is_forbidden_path_char(c: char) -> bool {
    c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')
}

fn is_safe_path_segment(segment: &str) -> bool {
    if segment.is_empty() || segment.ends_with('.') || segment.ends_with(' ') {
        return false;
    }
    if segment
        .chars()
        .any(|c| is_forbidden_path_char(c) || c == '/' || c == '\\')
    {
        return false;
    }
    !is_windows_reserved_device_name(segment)
}

fn is_windows_reserved_device_name(segment: &str) -> bool {
    let stem = segment.split('.').next().unwrap_or(segment);
    let trimmed = stem.trim_end_matches(' ');
    if trimmed.eq_ignore_ascii_case("CON")
        || trimmed.eq_ignore_ascii_case("PRN")
        || trimmed.eq_ignore_ascii_case("AUX")
        || trimmed.eq_ignore_ascii_case("NUL")
        || trimmed.eq_ignore_ascii_case("CONIN$")
        || trimmed.eq_ignore_ascii_case("CONOUT$")
    {
        return true;
    }

    let mut chars = trimmed.chars();
    let prefix_match = matches!(
        (chars.next(), chars.next(), chars.next()),
        (Some('C' | 'c'), Some('O' | 'o'), Some('M' | 'm'))
            | (Some('L' | 'l'), Some('P' | 'p'), Some('T' | 't'))
    );
    prefix_match
        && matches!(
            (chars.next(), chars.next()),
            (Some('1'..='9' | '\u{00B9}' | '\u{00B2}' | '\u{00B3}'), None)
        )
}

fn resource_limit_error(actual: u64, limit: usize) -> HtmlError {
    let msg = format!("resource size {actual} bytes exceeds limit {limit} bytes");
    HtmlError::ResourceLimit(msg)
}

fn read_bounded(file: &mut File, expected_size: u64, limit: usize) -> Result<Vec<u8>, HtmlError> {
    let limit_u64 = u64::try_from(limit).unwrap_or(u64::MAX);
    if expected_size > limit_u64 {
        return Err(resource_limit_error(expected_size, limit));
    }

    let initial_cap = usize::try_from(expected_size)
        .unwrap_or(0)
        .min(limit)
        .min(1024 * 1024);
    let mut out = Vec::with_capacity(initial_cap);
    let mut chunk = [0u8; 8192];

    loop {
        let remaining = limit.saturating_sub(out.len());
        let max_read = if remaining == 0 {
            1
        } else {
            remaining.saturating_add(1).min(chunk.len())
        };

        let n = match file.read(&mut chunk[..max_read]) {
            Ok(0) => return Ok(out),
            Ok(n) => n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Err(HtmlError::ResourceDenied),
        };

        if n > remaining {
            let cur = u64::try_from(out.len()).unwrap_or(u64::MAX);
            let got = u64::try_from(n).unwrap_or(u64::MAX);
            return Err(resource_limit_error(cur.saturating_add(got), limit));
        }

        out.extend_from_slice(&chunk[..n]);
    }
}

#[cfg(windows)]
fn reject_unsafe_root_input(root: &Path) -> Result<(), HtmlError> {
    let wide: Vec<u16> = root.as_os_str().encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return Err(HtmlError::ResourceDenied);
    }

    let is_sep = |c: u16| c == u16::from(b'\\') || c == u16::from(b'/');
    if wide.len() >= 2 && is_sep(wide[0]) && is_sep(wide[1]) && !is_local_dos_final_path(&wide) {
        return Err(HtmlError::ResourceDenied);
    }

    Ok(())
}

#[cfg(windows)]
fn verify_intermediate_dir(path: &Path) -> Result<(), HtmlError> {
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(once(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 path string.
    let attrs = unsafe { winfs::GetFileAttributesW(wide.as_ptr()) };
    if attrs == winfs::INVALID_FILE_ATTRIBUTES {
        return Err(HtmlError::ResourceDenied);
    }
    if (attrs & winfs::FILE_ATTRIBUTE_DIRECTORY) == 0
        || (attrs & winfs::FILE_ATTRIBUTE_REPARSE_POINT) != 0
        || (attrs & winfs::FILE_ATTRIBUTE_DEVICE) != 0
    {
        return Err(HtmlError::ResourceDenied);
    }
    Ok(())
}

#[cfg(windows)]
fn verify_opened_file_handle(
    file: &File,
    root_dos_prefix: &[u16],
    root_nt_prefix: &[u16],
    volume_serial: u32,
) -> Result<u64, HtmlError> {
    let handle: winfound::HANDLE = file.as_raw_handle();

    // SAFETY: `handle` is an open Win32 file handle borrowed from `file`.
    let file_type = unsafe { winfs::GetFileType(handle) };
    if file_type != winfs::FILE_TYPE_DISK {
        return Err(HtmlError::ResourceDenied);
    }

    let mut info = winfs::BY_HANDLE_FILE_INFORMATION::default();
    let info_ptr = std::ptr::from_mut(&mut info);
    // SAFETY: `handle` is open and `info_ptr` points to a valid `BY_HANDLE_FILE_INFORMATION`.
    let ok = unsafe { winfs::GetFileInformationByHandle(handle, info_ptr) };
    if ok == winfound::FALSE {
        return Err(HtmlError::ResourceDenied);
    }

    let forbidden_attrs = winfs::FILE_ATTRIBUTE_DIRECTORY
        | winfs::FILE_ATTRIBUTE_REPARSE_POINT
        | winfs::FILE_ATTRIBUTE_DEVICE;
    if (info.dwFileAttributes & forbidden_attrs) != 0 {
        return Err(HtmlError::ResourceDenied);
    }
    if volume_serial != 0 && info.dwVolumeSerialNumber != volume_serial {
        return Err(HtmlError::ResourceDenied);
    }

    let mut tag_info = winfs::FILE_ATTRIBUTE_TAG_INFO::default();
    let tag_size = u32::try_from(std::mem::size_of::<winfs::FILE_ATTRIBUTE_TAG_INFO>())
        .map_err(|_| HtmlError::ResourceDenied)?;
    // SAFETY: `handle` is open and `tag_info` has exact byte size `tag_size`.
    let tag_ok = unsafe {
        winfs::GetFileInformationByHandleEx(
            handle,
            winfs::FileAttributeTagInfo,
            std::ptr::from_mut(&mut tag_info).cast::<c_void>(),
            tag_size,
        )
    };
    if tag_ok != winfound::FALSE {
        if (tag_info.FileAttributes & winfs::FILE_ATTRIBUTE_REPARSE_POINT) != 0
            || tag_info.ReparseTag != 0
        {
            return Err(HtmlError::ResourceDenied);
        }
    } else {
        // SAFETY: `GetLastError` retrieves the calling thread's last Win32 error code.
        let err = unsafe { winfound::GetLastError() };
        if err != winfound::ERROR_INVALID_FUNCTION && err != winfound::ERROR_NOT_SUPPORTED {
            return Err(HtmlError::ResourceDenied);
        }
    }

    let dos_flags = winfs::FILE_NAME_NORMALIZED | winfs::VOLUME_NAME_DOS;
    let final_dos = final_path_by_handle(handle, dos_flags)?;
    if !is_local_dos_final_path(&final_dos)
        || final_dos.len() <= root_dos_prefix.len()
        || !final_dos.starts_with(root_dos_prefix)
    {
        return Err(HtmlError::ResourceDenied);
    }

    let nt_flags = winfs::FILE_NAME_NORMALIZED | winfs::VOLUME_NAME_NT;
    let final_nt = final_path_by_handle(handle, nt_flags)?;
    if is_network_nt_path(&final_nt)
        || final_nt.len() <= root_nt_prefix.len()
        || !final_nt.starts_with(root_nt_prefix)
    {
        return Err(HtmlError::ResourceDenied);
    }

    let file_size = (u64::from(info.nFileSizeHigh) << 32) | u64::from(info.nFileSizeLow);
    Ok(file_size)
}

#[cfg(windows)]
fn final_path_by_handle(handle: winfound::HANDLE, flags: u32) -> Result<Vec<u16>, HtmlError> {
    const MAX_FINAL_PATH_UNITS: usize = 65_536;
    let mut buf = vec![0u16; 260];

    for _ in 0..4 {
        let cap = u32::try_from(buf.len()).map_err(|_| HtmlError::ResourceDenied)?;
        let ptr = buf.as_mut_ptr();
        // SAFETY: `handle` is an open Win32 handle and `ptr` has `cap` writable `u16` elements.
        let ret = unsafe { winfs::GetFinalPathNameByHandleW(handle, ptr, cap, flags) };
        if ret == 0 {
            return Err(HtmlError::ResourceDenied);
        }
        let needed = usize::try_from(ret).map_err(|_| HtmlError::ResourceDenied)?;
        if needed < buf.len() {
            buf.truncate(needed);
            return Ok(buf);
        }
        let next_len = if needed <= buf.len() {
            needed.saturating_add(1)
        } else {
            needed
        };
        if next_len > MAX_FINAL_PATH_UNITS {
            return Err(HtmlError::ResourceDenied);
        }
        buf.resize(next_len, 0);
    }

    Err(HtmlError::ResourceDenied)
}

#[cfg(windows)]
fn is_local_dos_final_path(wide: &[u16]) -> bool {
    wide.len() >= 7
        && wide[0] == u16::from(b'\\')
        && wide[1] == u16::from(b'\\')
        && wide[2] == u16::from(b'?')
        && wide[3] == u16::from(b'\\')
        && wide[4] <= 0x7F
        && (wide[4] as u8).is_ascii_alphabetic()
        && wide[5] == u16::from(b':')
        && wide[6] == u16::from(b'\\')
}

#[cfg(windows)]
fn is_network_nt_path(wide: &[u16]) -> bool {
    !starts_with_ascii_ignore_case_wide(wide, br"\Device\")
        || starts_with_ascii_ignore_case_wide(wide, br"\Device\Mup\")
        || starts_with_ascii_ignore_case_wide(wide, br"\Device\LanmanRedirector\")
        || starts_with_ascii_ignore_case_wide(wide, br"\Device\WebDavRedirector\")
        || starts_with_ascii_ignore_case_wide(wide, br"\Device\NamedPipe\")
        || starts_with_ascii_ignore_case_wide(wide, br"\Device\Mailslot\")
}

#[cfg(windows)]
fn starts_with_ascii_ignore_case_wide(wide: &[u16], prefix: &[u8]) -> bool {
    if wide.len() < prefix.len() {
        return false;
    }
    wide.iter()
        .zip(prefix.iter())
        .all(|(&w, &p)| w <= 0x7F && (w as u8).eq_ignore_ascii_case(&p))
}

#[cfg(windows)]
fn ensure_trailing_backslash(mut wide: Vec<u16>) -> Vec<u16> {
    if wide.last().copied() != Some(u16::from(b'\\')) {
        wide.push(u16::from(b'\\'));
    }
    wide
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestDir {
        path: PathBuf,
        #[cfg(windows)]
        junctions: Vec<PathBuf>,
    }

    impl TestDir {
        fn new(tag: &str) -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let id = COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("gpui_html_services_{tag}_{}_{id}", std::process::id());
            let path = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).expect("create test temp directory");
            Self {
                path,
                #[cfg(windows)]
                junctions: Vec::new(),
            }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        #[cfg(windows)]
        fn track_junction(&mut self, path: PathBuf) {
            self.junctions.push(path);
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            #[cfg(windows)]
            for junction in self.junctions.drain(..) {
                let _ = fs::remove_dir(&junction);
            }
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn project_root_is_send_and_sync_resolver() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<ProjectRoot>();

        let dir = TestDir::new("trait_obj");
        fs::write(dir.path().join("ok.txt"), b"hello").expect("write fixture");
        let root = ProjectRoot::new(dir.path()).expect("valid project root");
        let resolver: &dyn ResourceResolver = &root;
        assert_eq!(resolver.read("ok.txt", 64).expect("read ok"), b"hello");
    }

    #[test]
    fn project_root_new_rejects_invalid_roots() {
        let dir = TestDir::new("invalid_roots");
        let file = dir.path().join("not_a_dir.txt");
        fs::write(&file, b"abc").expect("write file");

        assert!(matches!(
            ProjectRoot::new(""),
            Err(HtmlError::ResourceDenied)
        ));
        assert!(matches!(
            ProjectRoot::new(&file),
            Err(HtmlError::ResourceDenied)
        ));
        let missing = dir.path().join("missing");
        assert!(matches!(
            ProjectRoot::new(&missing),
            Err(HtmlError::ResourceDenied)
        ));
        assert!(matches!(
            ProjectRoot::new("bad\0path"),
            Err(HtmlError::ResourceDenied)
        ));

        #[cfg(windows)]
        {
            for unsafe_root in [
                r"\\server\share\proj",
                "//server/share/proj",
                r"\\?\UNC\server\share\proj",
                r"\\.\pipe\test",
                r"\\.\C:\Windows",
            ] {
                assert!(
                    matches!(
                        ProjectRoot::new(unsafe_root),
                        Err(HtmlError::ResourceDenied)
                    ),
                    "root should be denied: {unsafe_root}"
                );
            }

            let canonical = fs::canonicalize(dir.path()).expect("canonicalize local dir");
            assert!(ProjectRoot::new(&canonical).is_ok());
        }
    }

    #[test]
    fn read_normalizes_relative_percent_encoded_and_query_paths() {
        let dir = TestDir::new("happy_paths");
        let sub = dir.path().join("assets").join("sub");
        fs::create_dir_all(&sub).expect("create subdirs");
        fs::write(dir.path().join("assets").join("hello world.txt"), b"spaced").expect("write");
        fs::write(
            dir.path().join("assets").join("中文.txt"),
            "你好".as_bytes(),
        )
        .expect("write");
        fs::write(dir.path().join("assets").join("100%.txt"), b"percent").expect("write");
        fs::write(dir.path().join("empty.bin"), b"").expect("write");

        let root = ProjectRoot::new(dir.path()).expect("create root");

        let spaced = root.read("./assets/hello%20world.txt", 64).expect("space");
        assert_eq!(spaced, b"spaced");

        let norm = root
            .read("assets/sub/../hello%20world.txt?v=1#top", 64)
            .expect("normalized query/fragment");
        assert_eq!(norm, b"spaced");

        let cjk = root
            .read("assets/%E4%B8%AD%E6%96%87.txt", 64)
            .expect("utf8 percent-decoded");
        assert_eq!(cjk, "你好".as_bytes());

        let pct = root
            .read("assets/100%25.txt", 64)
            .expect("single percent decode");
        assert_eq!(pct, b"percent");

        assert_eq!(root.read("empty.bin", 0).expect("zero byte limit"), b"");

        let exact = root
            .read("assets/hello%20world.txt", 6)
            .expect("exact limit");
        assert_eq!(exact, b"spaced");
    }

    #[test]
    fn read_handles_multi_chunk_payloads_and_exact_limit() {
        let dir = TestDir::new("multi_chunk");
        let payload: Vec<u8> = (0..25_000usize).map(|i| (i % 251) as u8).collect();
        fs::write(dir.path().join("blob.bin"), &payload).expect("write multi-chunk blob");

        let root = ProjectRoot::new(dir.path()).expect("create root");
        let got = root
            .read("blob.bin", 25_000)
            .expect("read exact multi-chunk");
        assert_eq!(got, payload);

        let err = root.read("blob.bin", 24_999);
        assert!(matches!(err, Err(HtmlError::ResourceLimit(_))));
    }

    #[test]
    fn read_enforces_size_limit_without_path_leak() {
        let dir = TestDir::new("size_limit");
        let payload = vec![b'x'; 128];
        fs::write(dir.path().join("big.bin"), &payload).expect("write big file");

        let root = ProjectRoot::new(dir.path()).expect("create root");
        let err = root
            .read("big.bin", 127)
            .expect_err("file exceeding limit must fail");

        match err {
            HtmlError::ResourceLimit(msg) => {
                assert!(msg.contains("128"), "missing actual size: {msg}");
                assert!(msg.contains("127"), "missing limit: {msg}");
                let root_str = dir.path().to_string_lossy();
                assert!(
                    !msg.contains(root_str.as_ref()),
                    "error message must not leak absolute path: {msg}"
                );
            }
            other => panic!("expected ResourceLimit, got {other:?}"),
        }

        let zero_err = root.read("big.bin", 0);
        assert!(matches!(zero_err, Err(HtmlError::ResourceLimit(_))));
    }

    #[test]
    fn read_rejects_traversal_schemes_unc_drives_ads_and_bad_encoding() {
        let workspace = TestDir::new("security_denials");
        let proj = workspace.path().join("proj");
        let sibling = workspace.path().join("proj2");
        let sub = proj.join("sub");
        fs::create_dir_all(&sub).expect("create proj/sub");
        fs::create_dir_all(&sibling).expect("create sibling");
        fs::write(workspace.path().join("outside.txt"), b"secret").expect("write outside");
        fs::write(sibling.join("secret.txt"), b"sibling-secret").expect("write sibling");
        fs::write(proj.join("ok.txt"), b"ok").expect("write ok");

        let root = ProjectRoot::new(&proj).expect("create root");

        let denied_cases = [
            "",
            ".",
            "..",
            "sub",
            "sub/",
            "sub/.",
            "sub/..",
            "ok.txt/.",
            "../outside.txt",
            "sub/../../outside.txt",
            "../proj2/secret.txt",
            "%2e%2e/outside.txt",
            "%2E%2E%5Coutside.txt",
            "..%2foutside.txt",
            "..%5coutside.txt",
            "sub/%2e%2e/%2e%2e/outside.txt",
            "%C0%AFoutside.txt",
            "%FF%FE.txt",
            "bad%ZZ.txt",
            "bad%2.txt",
            "bad%.txt",
            "ok.txt\0.png",
            "ok.txt%00.png",
            "ok\n.txt",
            "ok%0d%0a.txt",
            "file:///C:/Windows/win.ini",
            "file://localhost/etc/passwd",
            "http://example.com/a.png",
            "https://example.com/a.png",
            "data:text/plain,abc",
            "javascript:alert(1)",
            "ms-settings:about",
            "//example.com/a.png",
            "/etc/passwd",
            r"\Windows\win.ini",
            r"C:\Windows\win.ini",
            "C:/Windows/win.ini",
            "C:relative.txt",
            "c%3A/Windows/win.ini",
            r"\\?\C:\Windows\win.ini",
            r"\\.\PhysicalDrive0",
            r"\\.\pipe\test",
            r"\\server\share\file.txt",
            "//server/share/file.txt",
            "%5C%5Cserver%5Cshare%5Cfile.txt",
            "%2F%2Fserver%2Fshare%2Ffile.txt",
            "ok.txt:stream",
            "ok.txt::$DATA",
            "ok.txt%3Astream",
            "bad*.txt",
            "bad<1>.txt",
            "ok.txt%3F",
            "CON",
            "con.txt",
            "NUL",
            "sub/AUX.png",
            "COM1",
            "LPT9.css",
            "COM\u{00B2}",
            "ok.txt.",
            "ok.txt ",
            "?only=query",
            "#only-fragment",
            "missing.txt",
        ];

        for case in denied_cases {
            assert!(
                matches!(root.read(case, 1024), Err(HtmlError::ResourceDenied)),
                "path should be denied: {case:?}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn read_blocks_windows_reparse_points_and_symlinks() {
        let mut workspace = TestDir::new("win_reparse");
        let proj = workspace.path().join("proj");
        let sub = proj.join("sub");
        let outside = workspace.path().join("outside");
        fs::create_dir_all(&sub).expect("create proj/sub");
        fs::create_dir_all(&outside).expect("create outside");
        fs::write(outside.join("secret.txt"), b"outside-secret").expect("write outside");
        fs::write(sub.join("inside.txt"), b"inside-ok").expect("write inside");

        let junc_escape = proj.join("junc_escape");
        workspace.track_junction(junc_escape);
        let escape_out = std::process::Command::new("cmd")
            .current_dir(&proj)
            .args(["/D", "/C", "mklink", "/J", "junc_escape", r"..\outside"])
            .output()
            .expect("invoke cmd mklink /J");
        assert!(
            escape_out.status.success(),
            "mklink /J for escape junction failed"
        );

        let junc_inner = proj.join("junc_inner");
        workspace.track_junction(junc_inner);
        let inner_out = std::process::Command::new("cmd")
            .current_dir(&proj)
            .args(["/D", "/C", "mklink", "/J", "junc_inner", "sub"])
            .output()
            .expect("invoke cmd mklink /J");
        assert!(
            inner_out.status.success(),
            "mklink /J for inner junction failed"
        );

        let root = ProjectRoot::new(&proj).expect("create project root");

        let ok_bytes = root.read("sub/inside.txt", 1024).expect("normal file ok");
        assert_eq!(ok_bytes, b"inside-ok");

        let escape_res = root.read("junc_escape/secret.txt", 1024);
        assert!(matches!(escape_res, Err(HtmlError::ResourceDenied)));

        let inner_res = root.read("junc_inner/inside.txt", 1024);
        assert!(matches!(inner_res, Err(HtmlError::ResourceDenied)));

        // Direct post-open handle verification must deny an open handle outside the root.
        let outside_file = File::open(outside.join("secret.txt")).expect("open outside file");
        let handle_check = verify_opened_file_handle(
            &outside_file,
            &root.root_dos_prefix,
            &root.root_nt_prefix,
            root.volume_serial,
        );
        assert!(matches!(handle_check, Err(HtmlError::ResourceDenied)));

        let sym_escape = proj.join("sym_escape.txt");
        match std::os::windows::fs::symlink_file(outside.join("secret.txt"), &sym_escape) {
            Ok(()) => {
                let sym_res = root.read("sym_escape.txt", 1024);
                assert!(matches!(sym_res, Err(HtmlError::ResourceDenied)));
            }
            Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {}
            Err(err) => panic!("unexpected symlink_file error: {err}"),
        }
    }

    #[cfg(unix)]
    #[test]
    fn read_blocks_unix_symlinks() {
        let workspace = TestDir::new("unix_symlinks");
        let proj = workspace.path().join("proj");
        let outside = workspace.path().join("outside");
        fs::create_dir_all(&proj).expect("create proj");
        fs::create_dir_all(&outside).expect("create outside");
        fs::write(outside.join("secret.txt"), b"outside-secret").expect("write outside");

        std::os::unix::fs::symlink(outside.join("secret.txt"), proj.join("sym.txt"))
            .expect("create file symlink");
        std::os::unix::fs::symlink(&outside, proj.join("dir_link")).expect("create dir symlink");

        let root = ProjectRoot::new(&proj).expect("create root");
        let sym_res = root.read("sym.txt", 1024);
        assert!(matches!(sym_res, Err(HtmlError::ResourceDenied)));
        let dir_res = root.read("dir_link/secret.txt", 1024);
        assert!(matches!(dir_res, Err(HtmlError::ResourceDenied)));
    }

    #[test]
    fn validate_link_accepts_safe_http_https_and_fragments() {
        assert_eq!(validate_link("#").expect("root anchor"), "#");
        assert_eq!(
            validate_link("#section-1").expect("id anchor"),
            "#section-1"
        );

        let cjk_anchor = validate_link(" #中文标题 ").expect("trimmed unicode anchor");
        assert_eq!(cjk_anchor, "#中文标题");

        let https_root = validate_link("https://example.com").expect("https root");
        assert_eq!(https_root, "https://example.com/");

        let http_full = validate_link("HTTP://Example.COM:8080/a/b?k=1#top").expect("http full");
        assert_eq!(http_full, "http://example.com:8080/a/b?k=1#top");

        let at_in_path = validate_link("https://example.com/@author?email=a@b.com#@top")
            .expect("at sign outside authority");
        assert_eq!(at_in_path, "https://example.com/@author?email=a@b.com#@top");

        let ipv6 = validate_link("https://[::1]:8443/docs").expect("ipv6");
        assert_eq!(ipv6, "https://[::1]:8443/docs");
    }

    #[test]
    fn validate_link_rejects_credentials_disallowed_schemes_and_malformed() {
        let denied = [
            "",
            "   ",
            "#bad space",
            "#bad\0id",
            "#bad\nid",
            "https://user@example.com/a",
            "https://user:pass@example.com/a",
            "https://:pass@example.com/a",
            "https://@example.com/a",
            "https://:@example.com/a",
            "https://user@[::1]/a",
            "file:///C:/Windows/win.ini",
            "file://server/share/a.txt",
            "javascript:alert(1)",
            "JAVASCRIPT:alert(1)",
            "java\tscript:alert(1)",
            "data:text/html,<script>alert(1)</script>",
            "blob:https://example.com/123",
            "vbscript:msgbox(1)",
            "ms-settings:display",
            "ms-msdt:/id",
            "ftp://example.com/file",
            "mailto:user@example.com",
            "about:blank",
            "ws://example.com/socket",
            "wss://example.com/socket",
            "//example.com/protocol-relative",
            "/relative/path",
            "relative/path.html",
            "中文链接",
            "http:example.com",
            "https:/example.com",
            "https:///example.com",
            "https://",
            "http://",
            r"https:\\example.com",
            r"https://example.com\path",
            "ht\ttps://example.com",
            "https://example.com\r\nX-Inject: 1",
            "https://example.com/\0",
        ];

        for href in denied {
            assert!(
                matches!(validate_link(href), Err(HtmlError::ResourceDenied)),
                "href should be denied: {href:?}"
            );
        }
    }
}
