// HATOS: Internal visibility changes keep raw arena access out of the public API.
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(not(target_os = "windows"))]
use std::sync::atomic::AtomicPtr;
use std::sync::atomic::{AtomicI32, AtomicU8, AtomicU64, AtomicUsize, Ordering};

#[cfg(not(target_os = "windows"))]
use crate::constants::{FRESH_MMAP_THRESHOLD, MMAP_THRESHOLD};
use crate::constants::{MAX_CACHED_CONTENT_BYTES, MAX_FFFILE_SIZE, PATH_BUF_SIZE};
use crate::index::constraints::Constrainable;
use crate::query_tracker::QueryMatchEntry;
use crate::simd_path::ArenaPtr;
use fff_query_parser::{FFFQuery, FuzzyQuery, Location};

// HATOS: Item paths are relative to the picker root. Lexically reject empty,
// absolute and prefix paths and any `..` or leading `.` component before any
// open, so `openat(root_fd, rel)` / `base.join(rel)` cannot name a path above
// the root. Symlinks are still governed by `follow`: followed opens may reach
// link targets outside the root, as before.
fn require_relative(rel: &Path) -> std::io::Result<()> {
    let mut components = rel.components().peekable();
    if components.peek().is_none()
        || !components.all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "invalid relative path",
        ));
    }
    Ok(())
}

// HATOS: With following disabled, resolve components relative to directory descriptors so
// replacement with a symlink cannot escape the selected root on kernels
// that implement openat directory anchoring and O_NOFOLLOW.
#[cfg(unix)]
pub(crate) fn open_confined(
    base: &Path,
    rel: &Path,
    follow: bool,
) -> std::io::Result<std::fs::File> {
    open_confined_at(base, rel, follow, None)
}

// HATOS: Reuse the operation's pinned directory descriptor when supplied.
#[cfg(unix)]
fn open_confined_at(
    base: &Path,
    rel: &Path,
    follow: bool,
    root_fd: Option<i32>,
) -> std::io::Result<std::fs::File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::OpenOptionsExt;
    require_relative(rel)?;
    // HATOS: Following links needs search permission, not read access to parents.
    if follow {
        let file = if let Some(root_fd) = root_fd {
            let path = std::ffi::CString::new(rel.as_os_str().as_bytes()).map_err(|_| {
                std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path")
            })?;
            // SAFETY: root_fd is borrowed from the caller and path is a valid C string.
            let fd = unsafe {
                libc::openat(
                    root_fd,
                    path.as_ptr(),
                    libc::O_RDONLY | libc::O_CLOEXEC | libc::O_NONBLOCK,
                )
            };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            // SAFETY: openat returned a new owned descriptor.
            unsafe { std::fs::File::from_raw_fd(fd) }
        } else {
            // HATOS: A replaced FIFO must not block before the regular-file check.
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(base.join(rel))?
        };
        if !file.metadata()?.is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "not a regular file",
            ));
        }
        return Ok(file);
    }
    let root = if root_fd.is_none() {
        // HATOS: Reject non-directory roots without blocking on a FIFO.
        Some(
            std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_DIRECTORY)
                .open(base)?,
        )
    } else {
        None
    };
    let mut directory = None;
    let mut dir_fd = root_fd.unwrap_or_else(|| root.as_ref().unwrap().as_raw_fd());
    let mut components = rel.components().peekable();
    while let Some(component) = components.next() {
        let std::path::Component::Normal(name) = component else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid relative path",
            ));
        };
        let name = std::ffi::CString::new(name.as_bytes())
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in path"))?;
        let directory_flag = if components.peek().is_some() {
            libc::O_DIRECTORY
        } else {
            0
        };
        // SAFETY: directory is an open descriptor, and name is a valid C string.
        #[allow(unused_mut)]
        let mut fd = unsafe {
            libc::openat(
                dir_fd,
                name.as_ptr(),
                libc::O_RDONLY
                    | libc::O_CLOEXEC
                    | libc::O_NOFOLLOW
                    | libc::O_NONBLOCK
                    | directory_flag,
            )
        };
        // HATOS: Search-only directories need an O_PATH handle on Linux.
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if fd < 0
            && directory_flag != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EACCES)
        {
            // SAFETY: dir_fd is open and name is a valid C string.
            fd = unsafe {
                libc::openat(
                    dir_fd,
                    name.as_ptr(),
                    libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
                )
            };
        }
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: openat returned a new owned descriptor.
        let file = unsafe { std::fs::File::from_raw_fd(fd) };
        if directory_flag == 0 {
            if !file.metadata()?.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "not a regular file",
                ));
            }
            return Ok(file);
        }
        dir_fd = file.as_raw_fd();
        directory = Some(file);
    }
    drop(directory);
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidInput,
        "empty path",
    ))
}

// HATOS: Non-Unix lacks the descriptor-relative implementation; reject
// links and out-of-root canonical targets as a best-effort fallback.
#[cfg(not(unix))]
pub(crate) fn open_confined(
    base: &Path,
    rel: &Path,
    follow: bool,
) -> std::io::Result<std::fs::File> {
    require_relative(rel)?;
    let path = base.join(rel);
    if !follow {
        let root = base.canonicalize()?;
        // HATOS: These separate pathname checks are best effort, not atomic.
        let mut current = base.to_path_buf();
        for component in rel.components() {
            current.push(component.as_os_str());
            if std::fs::symlink_metadata(&current)?
                .file_type()
                .is_symlink()
            {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "symlink component",
                ));
            }
        }
        if !path.canonicalize()?.starts_with(root) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "outside root or symlink",
            ));
        }
    }
    let file = std::fs::File::open(path)?;
    if !file.metadata()?.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    Ok(file)
}

/// Different sources of the string storage used by FFF
/// implements as a deduplicated 16-bytes alined heap
/// can be stored in RAM or on disk
pub(crate) trait FFFStringStorage {
    /// Resolve the arena for a [`FileItem`] (handles base vs overflow split).
    fn arena_for(&self, file: &FileItem) -> ArenaPtr;

    /// The base arena (scan-time paths).
    fn base_arena(&self) -> ArenaPtr;
    /// The overflow arena (paths added after the last full scan).
    fn overflow_arena(&self) -> ArenaPtr;
}

impl FFFStringStorage for ArenaPtr {
    #[inline]
    fn arena_for(&self, _file: &FileItem) -> ArenaPtr {
        *self
    }

    #[inline]
    fn base_arena(&self) -> ArenaPtr {
        *self
    }

    #[inline]
    fn overflow_arena(&self) -> ArenaPtr {
        *self
    }
}

pub trait FileSliceExt {
    fn live_count(&self) -> usize;
}

impl FileSliceExt for [FileItem] {
    #[inline]
    fn live_count(&self) -> usize {
        self.iter().filter(|f| !f.is_deleted()).count()
    }
}

pub struct FileItemFlags;

impl FileItemFlags {
    pub const BINARY: u8 = 1 << 0;
    /// Tombstone: file was deleted but index slot is preserved so
    /// bigram indices for other files stay valid.
    pub const DELETED: u8 = 1 << 1;
    /// File was added after the last full reindex; its indices point
    /// into the overflow builder arena, not the base arena.
    pub const OVERFLOW: u8 = 1 << 2;
    // Cached language ID in bits 3..7; zero means unsupported.
    const DEFINITION_LANGUAGE_MASK: u8 = 0b1111_1000;
}

const _: () = assert!(
    FileItemFlags::DEFINITION_LANGUAGE_MASK
        & (FileItemFlags::BINARY | FileItemFlags::DELETED | FileItemFlags::OVERFLOW)
        == 0
);

pub struct DirFlags;

impl DirFlags {
    pub const OVERFLOW: u8 = 1 << 0;
    pub const DELETED: u8 = 1 << 1;
}

/// A directory in the file index. Shares chunk arena with file paths.
#[derive(Debug)]
pub struct DirItem {
    flags: u8,
    pub(crate) path: crate::simd_path::ChunkedString,
    /// Byte offset where the last path segment begins (e.g. for `src/components/`
    /// this is 4, pointing to `components/`). Used for dirname-bonus scoring.
    last_segment_offset: u16,
    /// Maximum `access_frecency_score` among direct child files.
    /// Atomic so parallel frecency updates can write directly without juggling.
    max_access_frecency: AtomicI32,
}

impl Clone for DirItem {
    fn clone(&self) -> Self {
        Self {
            flags: self.flags,
            path: self.path.clone(),
            last_segment_offset: self.last_segment_offset,
            max_access_frecency: AtomicI32::new(self.max_access_frecency()),
        }
    }
}

impl DirItem {
    #[inline(always)]
    pub fn is_overflow(&self) -> bool {
        self.flags & DirFlags::OVERFLOW != 0
    }

    #[inline(always)]
    pub fn is_deleted(&self) -> bool {
        self.flags & DirFlags::DELETED != 0
    }

    /// Marks the dir deleted/restored. Returns `true` when the state changed.
    pub(crate) fn set_deleted(&mut self, deleted: bool) -> bool {
        if self.is_deleted() == deleted {
            return false;
        }
        if deleted {
            self.flags |= DirFlags::DELETED;
        } else {
            self.flags &= !DirFlags::DELETED;
        }
        true
    }

    pub(crate) fn new(path: crate::simd_path::ChunkedString, last_segment_offset: u16) -> Self {
        Self {
            path,
            flags: 0,
            last_segment_offset,
            max_access_frecency: AtomicI32::new(0),
        }
    }

    /// A dir appended after the initial scan; its path lives in the overflow arena.
    pub(crate) fn new_overflow(
        path: crate::simd_path::ChunkedString,
        last_segment_offset: u16,
    ) -> Self {
        Self {
            path,
            flags: DirFlags::OVERFLOW,
            last_segment_offset,
            max_access_frecency: AtomicI32::new(0),
        }
    }

    /// Byte offset of the last path segment within the directory path.
    #[inline]
    pub fn last_segment_offset(&self) -> u16 {
        self.last_segment_offset
    }

    /// Current max access frecency score.
    #[inline]
    pub fn max_access_frecency(&self) -> i32 {
        self.max_access_frecency.load(Ordering::Relaxed)
    }

    /// Atomically update the directory's frecency score if the given score is larger.
    /// Safe to call from parallel threads.
    #[inline]
    pub fn update_frecency_if_larger(&self, score: i32) {
        self.max_access_frecency.fetch_max(score, Ordering::Relaxed);
    }

    /// Reset frecency to zero (used before full recomputation).
    #[inline]
    pub fn reset_frecency(&self) {
        self.max_access_frecency.store(0, Ordering::Relaxed);
    }

    pub(crate) fn read_relative_path<'a>(&self, arena: ArenaPtr, buf: &'a mut [u8]) -> &'a str {
        self.path.read_to_buf(arena, buf)
    }

    /// Relative dir path as owned String (cold path).
    pub(crate) fn relative_path(&self, arena: impl FFFStringStorage) -> String {
        let mut out = String::new();
        let ptr = if self.is_overflow() {
            arena.overflow_arena()
        } else {
            arena.base_arena()
        };

        self.path.write_to_string(ptr, &mut out);
        out
    }

    /// Write the last segment (dirname) of this directory path to `out`.
    pub(crate) fn write_dir_name(&self, arena: ArenaPtr, out: &mut String) {
        out.clear();
        let total = self.path.byte_len as usize;
        let offset = self.last_segment_offset as usize;
        if offset >= total {
            return;
        }
        // Read the full path, then slice from last_segment_offset
        let mut buf = [0u8; PATH_BUF_SIZE];
        let full = self.path.read_to_buf(arena, &mut buf);
        out.push_str(&full[offset..]);
    }

    /// The dirname (last segment) as an owned String. Cold path.
    #[allow(dead_code)] // HATOS: retained for internal directory path consumers.
    pub(crate) fn dir_name(&self, arena: impl FFFStringStorage) -> String {
        let mut out = String::new();
        let ptr = if self.is_overflow() {
            arena.overflow_arena()
        } else {
            arena.base_arena()
        };
        self.write_dir_name(ptr, &mut out);
        out
    }

    /// A path = base_path + "/" + relative. Cold path, allocates.
    #[allow(dead_code)] // HATOS: retained for internal path consumers.
    pub(crate) fn absolute_path(&self, arena: impl FFFStringStorage, base_path: &Path) -> PathBuf {
        let rel = self.relative_path(arena);
        if rel.is_empty() {
            base_path.to_path_buf()
        } else {
            base_path.join(&rel)
        }
    }
}

impl Constrainable for DirItem {
    #[inline]
    fn write_file_name(&self, arena: ArenaPtr, out: &mut String) {
        // For dirs, the "file name" equivalent is the last path segment
        self.write_dir_name(arena, out);
    }

    #[inline]
    fn write_relative_path(&self, arena: ArenaPtr, out: &mut String) {
        self.path.write_to_string(arena, out);
    }

    #[inline]
    fn git_status(&self) -> Option<crate::git::Status> {
        None
    }

    #[inline]
    fn is_overflow(&self) -> bool {
        DirItem::is_overflow(self)
    }
}

#[derive(Debug)]
pub struct FileItem {
    // HATOS: Capture the picker policy in each independently cloned item.
    pub(crate) follow_symlinks: bool,
    pub size: u64,
    pub modified: u64,
    pub access_frecency_score: i16,
    pub modification_frecency_score: i16,
    pub git_recency_score: i16,
    pub git_status: Option<crate::git::Status>,
    pub(crate) path: crate::simd_path::ChunkedString,
    pub(crate) parent_dir_index: u32,
    flags: AtomicU8,
    /// Lazy mmap cache (boxed, set once). Only populated by the actual file
    /// read, controlled by the budget. Null while empty.
    #[cfg(not(target_os = "windows"))]
    content: AtomicPtr<memmap2::Mmap>,
}

#[cfg(not(target_os = "windows"))]
impl Drop for FileItem {
    fn drop(&mut self) {
        self.take_content();
    }
}

impl Clone for FileItem {
    fn clone(&self) -> Self {
        Self {
            follow_symlinks: self.follow_symlinks,
            path: self.path.clone(),
            parent_dir_index: self.parent_dir_index,
            size: self.size,
            modified: self.modified,
            access_frecency_score: self.access_frecency_score,
            modification_frecency_score: self.modification_frecency_score,
            git_recency_score: self.git_recency_score,
            git_status: self.git_status,
            flags: AtomicU8::new(self.flags.load(Ordering::Relaxed)),
            // on clone we have to reset the content cache
            #[cfg(not(target_os = "windows"))]
            content: AtomicPtr::new(std::ptr::null_mut()),
        }
    }
}

/// Single-block read used by the binary classifier. Most binaries reveal a
/// NUL byte within the first filesystem block, so 16 KB lets one read settle
/// the classification for typical files while keeping the scratch buffer
/// small enough to live on the stack.
pub const BINARY_CLASSIFICATION_CHUNK_SIZE: usize = 16 * 1024;

/// A file is treated as binary if any NUL byte appears in the scanned prefix.
#[inline]
pub(crate) fn detect_binary_content(content: &[u8]) -> bool {
    memchr::memchr(0, content).is_some()
}

impl FileItem {
    pub fn new_raw(
        filename_start: u16,
        size: u64,
        modified: u64,
        git_status: Option<crate::git::Status>,
        is_binary: bool,
    ) -> Self {
        let mut flags = 0u8;
        if is_binary {
            flags |= FileItemFlags::BINARY;
        }

        let mut path = crate::simd_path::ChunkedString::empty();
        path.filename_offset = filename_start;

        Self {
            follow_symlinks: false,
            path,
            parent_dir_index: u32::MAX,
            size,
            modified,
            access_frecency_score: 0,
            modification_frecency_score: 0,
            git_recency_score: 0,
            git_status,
            flags: AtomicU8::new(flags),
            #[cfg(not(target_os = "windows"))]
            content: AtomicPtr::new(std::ptr::null_mut()),
        }
    }

    /// Returns an absolute path of the file
    #[allow(dead_code)] // HATOS: retained for internal path consumers.
    pub(crate) fn absolute_path(&self, arena: impl FFFStringStorage, base_path: &Path) -> PathBuf {
        let mut buf = [0u8; PATH_BUF_SIZE];
        let rel = self.path.read_to_buf(arena.arena_for(self), &mut buf);
        base_path.join(rel)
    }

    pub(crate) fn set_path(&mut self, path: crate::simd_path::ChunkedString) {
        self.path = path;
    }

    #[allow(dead_code)] // HATOS: retained for internal path consumers.
    pub(crate) fn dir_str(&self, arena: impl FFFStringStorage) -> String {
        let mut s = String::with_capacity(64);
        self.path.write_dir_to(arena.arena_for(self), &mut s);
        s
    }

    pub(crate) fn write_dir_str(&self, arena: ArenaPtr, out: &mut String) {
        self.path.write_dir_to(arena, out);
    }

    pub(crate) fn file_name(&self, arena: impl FFFStringStorage) -> String {
        let mut s = String::with_capacity(32);
        self.path.write_filename_to(arena.arena_for(self), &mut s);
        s
    }

    pub(crate) fn write_file_name_from_arena(&self, arena: ArenaPtr, out: &mut String) {
        self.path.write_filename_to(arena, out);
    }

    pub(crate) fn relative_path(&self, arena: impl FFFStringStorage) -> String {
        let mut s = String::with_capacity(64);
        self.path.write_to_string(arena.arena_for(self), &mut s);
        s
    }

    pub fn relative_path_len(&self) -> usize {
        self.path.byte_len as usize
    }

    pub fn filename_offset_in_relative_path(&self) -> usize {
        self.path.filename_offset as usize
    }

    pub(crate) fn relative_path_eq(&self, arena: ArenaPtr, other: &str) -> bool {
        self.path.equals(arena, other)
    }

    pub(crate) fn relative_path_starts_with(&self, arena: ArenaPtr, prefix: &str) -> bool {
        let mut buf = [0u8; PATH_BUF_SIZE];
        let path = self.path.read_to_buf(arena, &mut buf);
        path.starts_with(prefix)
    }

    /// Write `base_path + '/' + relative_path` into `buf` and return it
    /// as `&Path`. Takes a fixed-size array so the buffer can live on
    /// the stack (no heap allocation, no bounds checks in the hot loop).
    pub(crate) fn write_absolute_path<'a>(
        &self,
        arena: ArenaPtr,
        base_path: &Path,
        buf: &'a mut [u8; PATH_BUF_SIZE],
    ) -> &'a Path {
        let base = base_path.as_os_str().as_encoded_bytes();
        let base_len = base.len();
        buf[..base_len].copy_from_slice(base);
        let sep_len = if base_len > 0 && base[base_len - 1] != std::path::MAIN_SEPARATOR as u8 {
            buf[base_len] = std::path::MAIN_SEPARATOR as u8;
            1
        } else {
            0
        };

        let base_end_idx = base_len + sep_len;
        let relative_portion_str = self.path.read_to_buf(arena, &mut buf[base_end_idx..]);
        let rel_len = relative_portion_str.len();
        let total = base_end_idx + rel_len;
        // Stored relative paths are '/'-canonical; rewrite to the OS-native
        // separator so the result matches git-cache keys, the frecency DB, and
        // Win32 file APIs. No-op off Windows.
        crate::path_utils::nativize_slashes_in_place(&mut buf[base_end_idx..total]);
        // HATOS: Preserve arbitrary OS path bytes rather than assuming UTF-8.
        // SAFETY: The prefix is a complete OsStr encoding and the appended
        // separator and relative path are valid UTF-8, joined at boundaries.
        Path::new(unsafe { std::ffi::OsStr::from_encoded_bytes_unchecked(&buf[..total]) })
    }

    /// Write the relative path into `buf` and NUL-terminate, returning
    /// a `&CStr`. Fixed-size array so the buffer is stack-allocatable.
    ///
    /// Paired with a parent-directory fd this eliminates the per-file
    /// absolute-path memcpy: `openat(dir_fd, cstr.as_ptr(), O_RDONLY)`
    /// resolves the name relative to `dir_fd`. Unix-only.
    #[cfg(unix)]
    #[allow(dead_code)] // HATOS: retained for descriptor-relative path consumers.
    pub(crate) fn write_relative_cstr<'a>(
        &self,
        arena: ArenaPtr,
        buf: &'a mut [u8; PATH_BUF_SIZE],
    ) -> &'a std::ffi::CStr {
        // Reserve the last byte for the NUL terminator.
        let rel = self.path.read_to_buf(arena, &mut buf[..PATH_BUF_SIZE - 1]);
        let n = rel.len();
        buf[n] = 0;
        // SAFETY: `buf[..=n]` ends with the NUL we just wrote and
        // filesystem paths never contain interior NULs.
        unsafe { std::ffi::CStr::from_bytes_with_nul_unchecked(&buf[..=n]) }
    }

    #[inline]
    pub fn total_frecency_score(&self) -> i32 {
        self.access_frecency_score as i32 + self.modification_frecency_score as i32
    }

    #[allow(dead_code)]
    #[inline]
    pub(crate) fn is_likely_hot(&self) -> bool {
        self.access_frecency_score > 0 || self.git_status.is_some()
    }

    // HATOS: The descriptor walk enforces the picker policy at read time.
    pub(crate) fn read_trimmed_into_buf(
        &self,
        base_fd: i32,
        base_path: &Path,
        arena: ArenaPtr,
        _path_buf: &mut [u8; PATH_BUF_SIZE],
        buf: &mut [u8],
    ) -> usize {
        let mut path_buf = [0u8; PATH_BUF_SIZE];
        let rel = self.path.read_to_buf(arena, &mut path_buf);
        #[cfg(unix)]
        let opened = open_confined_at(
            base_path,
            Path::new(rel),
            self.follow_symlinks,
            (base_fd >= 0).then_some(base_fd),
        );
        #[cfg(not(unix))]
        let opened = {
            let _ = base_fd;
            open_confined(base_path, Path::new(rel), self.follow_symlinks)
        };
        let Ok(mut file) = opened else {
            return 0;
        };
        let mut filled = 0;
        while filled < buf.len() {
            match file.read(&mut buf[filled..]) {
                Ok(0) | Err(_) => break,
                Ok(n) => filled += n,
            }
        }
        filled
    }

    pub(crate) fn mark_definition_language(&mut self, filename: &str) {
        let language = crate::definition::Language::from_filename(filename) as u8;
        let flags = self.flags.get_mut();
        *flags = (*flags & !FileItemFlags::DEFINITION_LANGUAGE_MASK) | (language << 3);
    }

    /// Classify a returned match using the language recorded during indexing.
    /// Lines longer than 256 bytes are not classified as definitions.
    pub fn is_definition_match(&self, line: &str, ranges: &[(u32, u32)]) -> bool {
        let flags = self.flags.load(Ordering::Relaxed);
        flags & (FileItemFlags::BINARY | FileItemFlags::DELETED) == 0
            && crate::definition::is_definition_match(
                (flags & FileItemFlags::DEFINITION_LANGUAGE_MASK) >> 3,
                line.as_bytes(),
                ranges,
                false,
            )
    }

    pub(crate) fn classify_definition_match(
        &self,
        line: &[u8],
        ranges: &[(u32, u32)],
        fuzzy: bool,
    ) -> bool {
        let flags = self.flags.load(Ordering::Relaxed);
        flags & (FileItemFlags::BINARY | FileItemFlags::DELETED) == 0
            && crate::definition::is_definition_match(
                (flags & FileItemFlags::DEFINITION_LANGUAGE_MASK) >> 3,
                line,
                ranges,
                fuzzy,
            )
    }

    #[inline]
    pub(crate) fn supports_definitions(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & FileItemFlags::DEFINITION_LANGUAGE_MASK != 0
    }

    #[inline]
    pub fn is_binary(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & FileItemFlags::BINARY != 0
    }

    #[inline]
    pub fn set_binary(&self, val: bool) {
        if val {
            self.flags
                .fetch_or(FileItemFlags::BINARY, Ordering::Relaxed);
        } else {
            self.flags
                .fetch_and(!FileItemFlags::BINARY, Ordering::Relaxed);
        }
    }

    /// Chunked classifier of the binary content of the file chunk by chunk
    /// accepts path which to reuse the allocated buffer for absolute path read
    pub(crate) fn detect_binary_per_byte(&self, path: &Path, base: &Path, chunk: &mut [u8]) {
        if self.size == 0 {
            return;
        }

        // HATOS: Reject replacement links at the content-classification boundary.
        let Ok(rel) = path.strip_prefix(base) else {
            return;
        };
        let Ok(file) = open_confined(base, rel, self.follow_symlinks) else {
            return;
        };
        // only classify the first MAX_FFFILE_SIZE bytes, never read large files to EOF
        let mut file = file.take(MAX_FFFILE_SIZE);

        loop {
            match file.read(chunk) {
                Ok(0) => break,
                Err(e) => {
                    tracing::error!(?e, "Failed to read file chunk");
                    break;
                }
                Ok(n) => {
                    if detect_binary_content(&chunk[..n]) {
                        self.set_binary(true);
                        break;
                    }
                }
            }
        }
    }

    #[inline]
    pub fn is_deleted(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & FileItemFlags::DELETED != 0
    }

    #[inline]
    #[doc(hidden)]
    /// Don't use it, use FilePicker::delete_file
    pub fn set_deleted(&self, val: bool) {
        if val {
            self.flags
                .fetch_or(FileItemFlags::DELETED, Ordering::Relaxed);
        } else {
            self.flags
                .fetch_and(!FileItemFlags::DELETED, Ordering::Relaxed);
        }
    }

    #[inline]
    pub fn is_overflow(&self) -> bool {
        self.flags.load(Ordering::Relaxed) & FileItemFlags::OVERFLOW != 0
    }

    #[inline]
    // HATOS: Arena selection must stay consistent with the item’s originating store.
    pub(crate) fn set_overflow(&self, val: bool) {
        if val {
            self.flags
                .fetch_or(FileItemFlags::OVERFLOW, Ordering::Relaxed);
        } else {
            self.flags
                .fetch_and(!FileItemFlags::OVERFLOW, Ordering::Relaxed);
        }
    }
}

impl FileItem {
    /// Invalidate the cached mmap content, has to be called every time the file is updated.
    ///
    /// Call this when the background watcher detects that the file has been modified.
    /// On Unix, a file that is truncated while mapped can cause SIGBUS. On Windows,
    /// the stale buffer simply won't reflect the new contents. In both cases,
    /// invalidating ensures a fresh read on the next access.
    #[cfg(not(target_os = "windows"))]
    pub fn invalidate_mmap(&mut self, budget: &ContentCacheBudget) {
        if self.take_content().is_some() {
            budget.cached_count.fetch_sub(1, Ordering::Relaxed);
            budget.cached_bytes.fetch_sub(self.size, Ordering::Relaxed);
        }
    }

    #[cfg(not(target_os = "windows"))]
    #[inline]
    fn cached_content(&self) -> Option<&[u8]> {
        let ptr = self.content.load(Ordering::Acquire);
        // SAFETY: a non-null pointer is a leaked Box owned by this item until `take_content`.
        (!ptr.is_null()).then(|| unsafe { (&*ptr).as_ref() })
    }

    #[cfg(not(target_os = "windows"))]
    fn take_content(&mut self) -> Option<Box<memmap2::Mmap>> {
        let ptr = self.content.swap(std::ptr::null_mut(), Ordering::AcqRel);
        // SAFETY: non-null pointers always come from `Box::into_raw` in `get_cached_content`.
        (!ptr.is_null()).then(|| unsafe { Box::from_raw(ptr) })
    }

    #[cfg(target_os = "windows")]
    pub fn invalidate_mmap(&mut self, _: &ContentCacheBudget) {}

    pub fn update_metadata(
        &mut self,
        budget: &ContentCacheBudget,
        modified_secs: Option<u64>,
        new_size: Option<u64>,
    ) {
        if let Some(modified) = modified_secs
            && self.modified < modified
        {
            self.modified = modified;
        }

        self.invalidate_mmap(budget);

        if let Some(size) = new_size {
            self.size = size;
        }
    }

    /// Get the cached file contents or lazily load and cache them.
    ///
    /// Returns `None` if the file is too large, empty, can't be opened, **or
    /// the cache budget is exhausted**. Callers that need content regardless
    /// of the budget should use [`get_content_for_search`].
    ///
    /// After the first call, this is lock-free (just an atomic load + pointer deref).
    ///
    /// On Windows we never back this cache — `memmap2` would require a full
    /// `std::fs::read` heap copy and the OS page cache already absorbs repeat
    /// reopens. Returning `None` keeps callers on the scratch-read slow path
    /// and avoids duplicating every indexed file on the heap.
    #[cfg(target_os = "windows")]
    pub(crate) fn get_cached_content(
        &self,
        _arena: ArenaPtr,
        _base_path: &Path,
        _base_dir: Option<&std::fs::File>,
        _budget: &ContentCacheBudget,
    ) -> Option<&[u8]> {
        None
    }

    /// Returns a reference to a cached mmap of the file's contents.
    ///
    /// SAFETY-CRITICAL: callers must hold the picker read lock for as long as the returned slice is in use.
    #[cfg(not(target_os = "windows"))]
    pub(crate) fn get_cached_content(
        &self,
        arena: ArenaPtr,
        base_path: &Path,
        base_dir: Option<&std::fs::File>,
        budget: &ContentCacheBudget,
    ) -> Option<&[u8]> {
        if let Some(content) = self.cached_content() {
            return Some(content);
        }

        if self.size < MMAP_THRESHOLD || self.size > budget.max_file_size {
            return None;
        }

        // Check cache budget before creating a new persistent cache entry.
        let count = budget.cached_count.load(Ordering::Relaxed);
        let bytes = budget.cached_bytes.load(Ordering::Relaxed);
        let max_files = budget.max_files;
        let max_bytes = budget.max_bytes;
        if count >= max_files || bytes + self.size > max_bytes {
            return None;
        }

        // HATOS: Do not cache data read through a replaced symlink.
        let file = self.open_for_search(arena, base_path, base_dir)?;
        // SAFETY: the mmap is backed by the kernel page cache and reflects
        // file updates; the only risk is SIGBUS on a concurrent truncate,
        // which the watcher mitigates by invalidating on modification.
        let mmap = unsafe { memmap2::Mmap::map(&file) }.ok()?;
        let fresh = Box::into_raw(Box::new(mmap));
        match self.content.compare_exchange(
            std::ptr::null_mut(),
            fresh,
            Ordering::AcqRel,
            Ordering::Acquire,
        ) {
            Ok(_) => {
                budget.cached_count.fetch_add(1, Ordering::Relaxed);
                budget.cached_bytes.fetch_add(self.size, Ordering::Relaxed);
            }
            // Lost the race: another thread cached first, keep theirs.
            Err(_) => drop(unsafe { Box::from_raw(fresh) }),
        }

        self.cached_content()
    }

    // Uncached files remain searchable after the persistent cache budget fills.
    #[inline]
    pub(crate) fn get_content_for_search<'a>(
        &'a self,
        buf: &'a mut Vec<u8>,
        #[cfg_attr(target_os = "windows", allow(unused_variables))] mmap_slot: &'a mut MmapSlot,
        arena: ArenaPtr,
        base_path: &Path,
        budget: &ContentCacheBudget,
        base_dir: Option<&std::fs::File>,
    ) -> Option<&'a [u8]> {
        #[cfg(not(target_os = "windows"))]
        {
            // Fast path: persistent cache hit (zero-copy). Safe here because
            // grep callers hold the picker read lock for the lifetime of the
            // returned slice — see [`Self::get_cached_content`] safety note.
            if let Some(cached) = self.get_cached_content(arena, base_path, base_dir, budget) {
                return Some(cached);
            }
        }

        let max_file_size = budget.max_file_size;
        if self.is_binary() || self.size == 0 || self.size > max_file_size {
            return None;
        }

        let mut file = self.open_for_search(arena, base_path, base_dir)?;

        #[cfg(not(target_os = "windows"))]
        if self.size >= FRESH_MMAP_THRESHOLD {
            let mmap = unsafe { memmap2::Mmap::map(&file) }.ok()?;
            let stored = mmap_slot.insert(mmap);
            return Some(&stored[..]);
        } else {
            let _ = (mmap_slot, arena);
        }

        let len = self.size as usize;
        buf.resize(len, 0);

        file.read_exact(buf).ok()?;
        Some(buf.as_slice())
    }

    // HATOS: All grep and cache reads use the descriptor-relative policy.
    fn open_for_search(
        &self,
        arena: ArenaPtr,
        base_path: &Path,
        base_dir: Option<&std::fs::File>,
    ) -> Option<std::fs::File> {
        let mut path_buf = [0u8; PATH_BUF_SIZE];
        let rel = self.path.read_to_buf(arena, &mut path_buf);
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            open_confined_at(
                base_path,
                Path::new(rel),
                self.follow_symlinks,
                base_dir.map(AsRawFd::as_raw_fd),
            )
            .ok()
        }
        #[cfg(not(unix))]
        {
            let _ = base_dir;
            open_confined(base_path, Path::new(rel), self.follow_symlinks).ok()
        }
    }
}

/// Per-thread scratch slot owning a transient mmap returned from
/// [`FileItem::get_content_for_search`]. `Option<Mmap>` on Unix,
/// unit on Windows where mmap is unused.
#[cfg(not(target_os = "windows"))]
pub type MmapSlot = Option<memmap2::Mmap>;
#[cfg(target_os = "windows")]
pub type MmapSlot = ();

impl Constrainable for FileItem {
    #[inline]
    fn has_extension(&self, arena: ArenaPtr, extension: &str, _scratch: &mut String) -> bool {
        self.path.has_extension(arena, extension)
    }

    #[inline]
    fn write_file_name(&self, arena: ArenaPtr, out: &mut String) {
        self.path.write_filename_to(arena, out);
    }

    #[inline]
    fn write_relative_path(&self, arena: ArenaPtr, out: &mut String) {
        self.path.write_to_string(arena, out);
    }

    #[inline]
    fn git_status(&self) -> Option<crate::git::Status> {
        self.git_status
    }

    #[inline]
    fn is_overflow(&self) -> bool {
        FileItem::is_overflow(self)
    }
}

#[derive(Debug, Clone, Default)]
pub struct Score {
    pub total: i32,
    pub base_score: i32,
    pub filename_bonus: i32,
    pub special_filename_bonus: i32,
    pub frecency_boost: i32,
    pub git_status_boost: i32,
    pub git_recency_boost: i32,
    pub distance_penalty: i32,
    pub current_file_penalty: i32,
    pub combo_match_boost: i32,
    pub path_alignment_bonus: i32,
    pub exact_match: bool,
    pub match_type: &'static str,
}

#[derive(Debug, Clone, Copy)]
pub struct PaginationArgs {
    pub offset: usize,
    pub limit: usize,
}

impl Default for PaginationArgs {
    fn default() -> Self {
        Self {
            offset: 0,
            limit: 100,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScoringContext<'a> {
    pub query: &'a FFFQuery<'a>,
    pub project_path: Option<&'a Path>,
    pub current_file: Option<&'a str>,
    pub max_typos: u16,
    pub max_threads: usize,
    pub last_same_query_match: Option<QueryMatchEntry>,
    pub combo_boost_score_multiplier: i32,
    pub min_combo_count: u32,
    pub pagination: PaginationArgs,
}

impl ScoringContext<'_> {
    pub fn effective_query(&self) -> &str {
        match &self.query.fuzzy_query {
            FuzzyQuery::Text(t) => t,
            FuzzyQuery::Parts(parts) if !parts.is_empty() => parts[0],
            _ => self.query.raw_query.trim(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct SearchResult<'a> {
    pub items: Vec<&'a FileItem>,
    pub scores: Vec<Score>,
    pub match_byte_offsets: Vec<smallvec::SmallVec<[(u32, u32); 4]>>,
    pub total_matched: usize,
    pub total_files: usize,
    pub location: Option<Location>,
}

/// Search result for directory-only fuzzy search.
#[derive(Debug, Clone, Default)]
pub struct DirSearchResult<'a> {
    pub items: Vec<&'a DirItem>,
    pub scores: Vec<Score>,
    pub total_matched: usize,
    pub total_dirs: usize,
}

/// A single item in a mixed (files + directories) search result.
#[derive(Debug, Clone)]
pub enum MixedItemRef<'a> {
    File(&'a FileItem),
    Dir(&'a DirItem),
}

/// Search result for mixed (files + directories) fuzzy search.
/// Items are interleaved by total score in descending order.
#[derive(Debug, Clone, Default)]
pub struct MixedSearchResult<'a> {
    pub items: Vec<MixedItemRef<'a>>,
    pub scores: Vec<Score>,
    pub total_matched: usize,
    pub total_files: usize,
    pub total_dirs: usize,
    pub location: Option<Location>,
}

impl Default for MixedItemRef<'_> {
    fn default() -> Self {
        // Should never be used, exists only for Default derive on MixedSearchResult
        unreachable!("MixedItemRef::default should not be called")
    }
}

#[derive(Debug)]
pub struct ContentCacheBudget {
    pub max_files: usize,
    pub max_bytes: u64,
    pub max_file_size: u64,
    pub cached_count: AtomicUsize,
    pub cached_bytes: AtomicU64,
}

impl ContentCacheBudget {
    pub fn unlimited() -> Self {
        Self {
            max_files: usize::MAX,
            max_bytes: u64::MAX,
            max_file_size: MAX_FFFILE_SIZE,
            cached_count: AtomicUsize::new(0),
            cached_bytes: AtomicU64::new(0),
        }
    }

    pub fn zero() -> Self {
        Self {
            max_files: 0,
            max_bytes: 0,
            max_file_size: 0,
            cached_count: AtomicUsize::new(0),
            cached_bytes: AtomicU64::new(0),
        }
    }

    // Byte budget
    pub fn is_exhausted(&self) -> bool {
        self.cached_count.load(Ordering::Relaxed) >= self.max_files
            || self.cached_bytes.load(Ordering::Relaxed) >= self.max_bytes
    }

    pub fn new_for_repo(file_count: usize) -> Self {
        let max_files = if file_count > 50_000 {
            5_000
        } else if file_count > 10_000 {
            10_000
        } else {
            30_000 // effectively unlimited for small repos
        };

        let max_bytes = if file_count > 50_000 {
            128 * 1024 * 1024 // 128 MB
        } else if file_count > 10_000 {
            256 * 1024 * 1024 // 256 MB
        } else {
            MAX_CACHED_CONTENT_BYTES // 512 MB
        };

        Self {
            max_files,
            max_bytes,
            max_file_size: MAX_FFFILE_SIZE,
            cached_count: AtomicUsize::new(0),
            cached_bytes: AtomicU64::new(0),
        }
    }

    /// Apply an explicit file cap verbatim, keeping the default byte caps.
    /// `0` means no persistent caching at all — files stay searchable through
    /// the temporary mmaps that grep releases after each call.
    pub fn with_max_files(max_files: usize) -> Self {
        Self {
            max_files,
            ..Self::default()
        }
    }

    /// Build a budget from caller-supplied overrides.
    ///
    /// Each argument is a cap; `0` means "use the library default for that
    /// cap" (inherits from [`Self::default`], which is `new_for_repo(30_000)`).
    /// Returns `None` when every cap is `0`, signalling to the picker that it
    /// should auto-size the budget from the final scanned file count rather
    /// than applying an explicit override.
    pub fn from_overrides(max_files: usize, max_bytes: u64, max_file_size: u64) -> Option<Self> {
        if max_files == 0 && max_bytes == 0 && max_file_size == 0 {
            return None;
        }

        let mut budget = Self::default();
        if max_files > 0 {
            budget.max_files = max_files;
        }
        if max_bytes > 0 {
            budget.max_bytes = max_bytes;
        }
        if max_file_size > 0 {
            budget.max_file_size = max_file_size;
        }
        Some(budget)
    }

    pub fn reset(&self) {
        self.cached_count.store(0, Ordering::Relaxed);
        self.cached_bytes.store(0, Ordering::Relaxed);
    }
}

impl Default for ContentCacheBudget {
    fn default() -> Self {
        Self::new_for_repo(30_000)
    }
}

#[cfg(test)]
mod content_cache_budget_tests {
    use super::*;

    // HATOS: Replacing an admitted file or parent with a link cannot redirect reads.
    #[cfg(unix)]
    #[test]
    fn confined_open_rejects_symlink_replacement() {
        use std::io::Read;
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("sub")).unwrap();
        std::fs::write(root.path().join("sub/file"), b"inside").unwrap();
        std::fs::write(outside.path().join("file"), b"outside").unwrap();
        let rel = Path::new("sub/file");
        assert!(open_confined(root.path(), rel, false).is_ok());
        std::fs::remove_file(root.path().join(rel)).unwrap();
        std::os::unix::fs::symlink(outside.path().join("file"), root.path().join(rel)).unwrap();
        assert!(open_confined(root.path(), rel, false).is_err());
        let mut data = Vec::new();
        open_confined(root.path(), rel, true)
            .unwrap()
            .read_to_end(&mut data)
            .unwrap();
        assert_eq!(data, b"outside");
        std::fs::remove_file(root.path().join(rel)).unwrap();
        std::fs::remove_dir(root.path().join("sub")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.path().join("sub")).unwrap();
        assert!(open_confined(root.path(), rel, false).is_err());
        assert!(open_confined(root.path(), Path::new("../file"), false).is_err());
    }

    // HATOS: Invalid relative paths (`..`, leading `.`, absolute, empty) are rejected
    // with symlink following enabled or disabled.
    #[test]
    fn confined_open_rejects_non_relative_paths_when_following() {
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(parent.path().join("secret"), b"outside").unwrap();
        std::fs::write(root.join("file"), b"inside").unwrap();
        let secret = parent.path().join("secret");
        for rel in [
            Path::new("../secret"),
            Path::new("sub/../../secret"),
            Path::new("./file"),
            Path::new(""),
            secret.as_path(),
        ] {
            for follow in [true, false] {
                let err = open_confined(&root, rel, follow).unwrap_err();
                assert_eq!(
                    err.kind(),
                    std::io::ErrorKind::InvalidInput,
                    "{rel:?} {follow}"
                );
            }
        }
        assert!(open_confined(&root, Path::new("file"), true).is_ok());
    }

    // HATOS: An operation remains anchored after the configured path is replaced.
    #[cfg(unix)]
    #[test]
    fn confined_open_uses_pinned_root() {
        use std::os::fd::AsRawFd;
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("root");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("file"), b"original").unwrap();
        let fd = std::fs::File::open(&root).unwrap();
        std::fs::rename(&root, parent.path().join("old")).unwrap();
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("file"), b"replacement").unwrap();
        let mut item = FileItem::new_raw(0, 8, 0, None, false);
        let (store, strings) = crate::simd_path::build_chunked_path_store_from_strings(
            &["file".to_string()],
            std::slice::from_ref(&item),
        );
        item.set_path(strings.into_iter().next().unwrap());
        let arena = store.as_arena_ptr();
        let mut scratch = [0; PATH_BUF_SIZE];
        let mut indexed = [0; 8];
        assert_eq!(
            item.read_trimmed_into_buf(fd.as_raw_fd(), &root, arena, &mut scratch, &mut indexed),
            8
        );
        assert_eq!(&indexed, b"original");
        let mut buf = Vec::new();
        let mut mmap = MmapSlot::default();
        let budget = ContentCacheBudget::with_max_files(0);
        assert_eq!(
            item.get_content_for_search(&mut buf, &mut mmap, arena, &root, &budget, Some(&fd)),
            Some(&b"original"[..])
        );
        for follow in [false, true] {
            let mut content = String::new();
            open_confined_at(&root, Path::new("file"), follow, Some(fd.as_raw_fd()))
                .unwrap()
                .read_to_string(&mut content)
                .unwrap();
            assert_eq!(content, "original");
        }
    }

    // HATOS: Following links requires only search permission on parent directories.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn follow_open_accepts_search_only_parent() {
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let sub = root.path().join("sub");
        std::fs::create_dir(&sub).unwrap();
        std::fs::write(sub.join("file"), b"content").unwrap();
        let fd = std::fs::File::open(root.path()).unwrap();
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o111)).unwrap();
        for (root_fd, follow) in [None, Some(fd.as_raw_fd())]
            .into_iter()
            .flat_map(|fd| [(fd, true), (fd, false)])
        {
            let mut content = String::new();
            open_confined_at(root.path(), Path::new("sub/file"), follow, root_fd)
                .unwrap()
                .read_to_string(&mut content)
                .unwrap();
            assert_eq!(content, "content");
        }
        std::fs::set_permissions(&sub, std::fs::Permissions::from_mode(0o700)).unwrap();
    }

    // HATOS: A FIFO with no writer is rejected promptly on the pathname branch.
    #[cfg(unix)]
    #[test]
    fn follow_pathname_rejects_fifo_without_writer() {
        let root = tempfile::tempdir().unwrap();
        let fifo = root.path().join("fifo");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let path = root.path().to_owned();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            send.send(open_confined(&path, Path::new("fifo"), true).map(|_| ()))
                .unwrap();
        });
        let result = receive
            .recv_timeout(std::time::Duration::from_secs(2))
            .expect("FIFO open blocked");
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::InvalidInput);
    }

    // HATOS: An unpinned FIFO root must fail promptly, even without a writer.
    #[cfg(unix)]
    #[test]
    fn nofollow_rejects_fifo_root_without_blocking() {
        let root = tempfile::tempdir().unwrap();
        let fifo = root.path().join("fifo");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&fifo)
                .status()
                .unwrap()
                .success()
        );
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(open_confined(&fifo, Path::new("file"), false).map(|_| ()));
        });
        assert!(
            receive
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("root open blocked")
                .is_err()
        );
    }

    // HATOS: Non-UTF-8 root names remain valid OS paths.
    #[cfg(unix)]
    #[test]
    fn absolute_buffer_preserves_non_utf8_root() {
        use std::os::unix::ffi::OsStrExt;
        let root = Path::new(std::ffi::OsStr::from_bytes(b"/tmp/\xff"));
        let mut file = FileItem::new_raw(0, 0, 0, None, false);
        let (store, strings) = crate::simd_path::build_chunked_path_store_from_strings(
            &["name".to_string()],
            std::slice::from_ref(&file),
        );
        file.set_path(strings.into_iter().next().unwrap());
        let mut buf = [0; PATH_BUF_SIZE];
        assert_eq!(
            file.write_absolute_path(store.as_arena_ptr(), root, &mut buf),
            root.join("name")
        );
    }

    #[cfg(unix)]
    #[test]
    fn uncached_search_reads_relative_and_absolute_paths() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("nested")).unwrap();
        let path = "nested/é file.txt";
        let directory = std::fs::File::open(root.path()).unwrap();
        let budget = ContentCacheBudget::with_max_files(0);
        for size in [17, FRESH_MMAP_THRESHOLD as usize + 17] {
            let contents = vec![b'x'; size];
            std::fs::write(root.path().join(path), &contents).unwrap();
            let mut file = FileItem::new_raw(7, size as u64, 0, None, false);
            let (store, strings) = crate::simd_path::build_chunked_path_store_from_strings(
                &[path.to_string()],
                std::slice::from_ref(&file),
            );
            file.set_path(strings.into_iter().next().unwrap());
            for base_dir in [Some(&directory), None] {
                let mut buf = Vec::new();
                let mut mmap = MmapSlot::default();
                let actual = file
                    .get_content_for_search(
                        &mut buf,
                        &mut mmap,
                        store.as_arena_ptr(),
                        root.path(),
                        &budget,
                        base_dir,
                    )
                    .unwrap();
                assert_eq!(actual, contents);
                assert_eq!(budget.cached_count.load(Ordering::Relaxed), 0);
            }
        }
    }

    #[test]
    fn with_max_files_applies_the_cap_verbatim() {
        // regression: the cap used to be routed through new_for_repo, which
        // read it as a repo file count and bucketed 2000 up to 30_000
        assert_eq!(ContentCacheBudget::with_max_files(2000).max_files, 2000);
        assert_eq!(ContentCacheBudget::with_max_files(7).max_files, 7);
        assert_eq!(
            ContentCacheBudget::with_max_files(1_000_000).max_files,
            1_000_000
        );
    }

    #[test]
    fn with_max_files_zero_disables_persistent_caching_but_keeps_grep() {
        let budget = ContentCacheBudget::with_max_files(0);
        assert_eq!(budget.max_files, 0);
        assert!(budget.is_exhausted());
        // temporary-mmap grep is gated on max_file_size, which must survive
        assert_eq!(budget.max_file_size, MAX_FFFILE_SIZE);
        assert!(budget.max_bytes > 0);
    }

    #[test]
    fn with_max_files_keeps_default_byte_caps() {
        let budget = ContentCacheBudget::with_max_files(2000);
        let default = ContentCacheBudget::default();
        assert_eq!(budget.max_bytes, default.max_bytes);
        assert_eq!(budget.max_file_size, default.max_file_size);
    }
}

#[cfg(test)]
mod detect_binary_tests {
    use super::*;

    fn classify(content: &[u8]) -> bool {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("f");
        std::fs::write(&path, content).unwrap();
        let (item, _) = FileItem::new(path.clone(), root.path(), None);
        item.detect_binary_per_byte(
            &path,
            path.parent().unwrap(),
            &mut [0u8; BINARY_CLASSIFICATION_CHUNK_SIZE],
        );
        item.is_binary()
    }

    #[test]
    fn detects_nul_in_small_file() {
        let mut content = vec![b'a'; BINARY_CLASSIFICATION_CHUNK_SIZE * 3];
        content[10] = 0;
        assert!(classify(&content));
        assert!(!classify(b"plain text\n"));
    }

    #[test]
    fn reads_only_first_max_size_bytes() {
        let mut content = vec![b'a'; MAX_FFFILE_SIZE as usize + 1];
        content[0] = 0;
        assert!(classify(&content));

        content[0] = b'a';
        content[MAX_FFFILE_SIZE as usize] = 0;
        assert!(!classify(&content));
    }
}

#[cfg(test)]
mod definition_flag_tests {
    use super::FileItem;

    #[test]
    fn language_and_existing_flags_preserve_each_other() {
        for binary in [false, true] {
            for deleted in [false, true] {
                for overflow in [false, true] {
                    let mut file = FileItem::new_raw(0, 0, 0, None, binary);
                    file.set_deleted(deleted);
                    file.set_overflow(overflow);
                    assert!(!file.supports_definitions());
                    for filename in ["file.rs", "file.py", "file.txt", "file.hs", "file.rs"] {
                        file.mark_definition_language(filename);
                        assert_eq!(file.is_binary(), binary);
                        assert_eq!(file.is_deleted(), deleted);
                        assert_eq!(file.is_overflow(), overflow);
                        assert_eq!(file.supports_definitions(), filename != "file.txt");
                    }

                    let clone = file.clone();
                    assert_eq!(clone.is_binary(), binary);
                    assert_eq!(clone.is_deleted(), deleted);
                    assert_eq!(clone.is_overflow(), overflow);
                    assert!(clone.supports_definitions());
                    clone.set_binary(!binary);
                    clone.set_deleted(!deleted);
                    clone.set_overflow(!overflow);
                    assert!(clone.supports_definitions());
                    clone.set_binary(false);
                    clone.set_deleted(false);
                    clone.set_overflow(false);
                    assert!(clone.is_definition_match("fn needle() {}", &[(3, 9)]));
                    assert_eq!(file.is_binary(), binary);
                    assert_eq!(file.is_deleted(), deleted);
                    assert_eq!(file.is_overflow(), overflow);
                }
            }
        }
    }
}
