# Architecture and module contracts

Windows, Linux and macOS, std-only (zero crates). All `unsafe`/FFI lives under
`src/win/`, `src/unix/` or `src/mac/`; every module above them is safe Rust. `src/lib.rs` aliases the
platform module as `crate::native`, so the engines name one surface on all three.
Research behind these choices: `docs/ROADMAP.md`.

```text
src/lib.rs            module list; re-exports par_for_each
src/model.rs          shared data types: Totals, TopEntry, BigFile, ErrorKind/ErrorCounts, Source, ScanResult
src/queue.rs          par_for_each work queue
src/cli.rs            arg parser + human units
src/guard.rs          protected-root guard
src/report.rs         text / JSON rendering of ScanResult, SearchReport and path listings
src/scan.rs           scanner engine: readdir/batched/mft backends, watch
src/prune.rs          pruning engine: plan + execute
src/search.rs         search engine: tree walk, candidate filters, content scanner
src/pattern.rs        what a pattern is: literal or regex, case and word rules
src/regex.rs          regex engine: lazy DFA over a Thompson NFA, Pike VM fallback
src/glob.rs           gitignore-style glob matcher
src/findexpr.rs       GNU find's expression language: parser, evaluator, printf, exec requests
src/archive.rs        gzip/DEFLATE expansion and the CRC-32 it checks
src/archive_bz2.rs    bzip2 expansion          src/archive_lz4.rs   LZ4 frame expansion
src/archive_xz.rs     xz/LZMA2 expansion       src/archive_zstd.rs  zstd frame expansion
src/archive_brotli.rs brotli expansion (plus archive_brotli_dict.rs, the static dictionary)
src/ignore.rs         ignore layers (builtin caches, .gitignore, .ignore) and -g filters
src/bytes.rs          byte primitives: memmem, ASCII/Unicode folding, word boundaries
src/encodings.rs      UTF-8/UTF-16/Latin-1 detection and transcoding
src/preset.rs         prune presets: built in plus the config file
src/cmd/mod.rs        subcommand dispatch and the Fail(exit code, message) type
src/cmd/scan.rs       scan / big
src/cmd/search.rs     search / find, their help text
src/cmd/du.rs         du: per-directory totals
src/cmd/tree.rs       tree: the tree with on-disk and apparent sizes, its help text
src/cmd/df.rs         df: mounted filesystems; row selection, columns, units, JSON
src/cmd/prune.rs      prune / fastdel, its help text
src/model.rs          cross-platform surface: Kind (file..block), Stat, Totals, ErrorCounts
src/win/sys.rs        shared FFI decls + open()/wide_verbatim()/check()
src/win/enumerate.rs  batched enumeration, readdir fallback, reparse/file_id/stream helpers
src/win/delete.rs     handle-based delete, never follows reparse points
src/win/prefetch.rs   loads file records in bulk ahead of a delete (admin, NTFS)
src/win/usn.rs        USN journal + file-reference resolution
src/win/mft.rs        raw MFT reader
src/win/df.rs         GetDiskFreeSpaceExW + the volume list for `df`
src/win/watch.rs      change feed for --watch (USN journal)
src/unix/sys.rs       errno table + inotify/poll declarations
src/unix/enumerate.rs getdents64 enumeration, statx fields, symlink and mount helpers
src/unix/delete.rs    unlink/rmdir delete, never follows symlinks
src/unix/df.rs        statvfs + /proc/self/mounts for `df`
src/unix/watch.rs     change feed for --watch (inotify)
src/mac/sys.rs        Darwin struct layouts, kqueue/stat/unlink declarations
src/mac/enumerate.rs  readdir$INODE64 + fstatat enumeration, symlink and mount helpers
src/mac/delete.rs     unlink/rmdir delete, never follows symlinks
src/mac/watch.rs      change feed for --watch (FSEvents, kqueue fallback)
src/mac/fsevents.rs   the FSEvents stream and its CoreServices/CoreFoundation FFI
src/bin/dusage.rs     thin CLI: cmd::dispatch + cmd::finish
src/bin/fastdel.rs    thin CLI over cmd::prune
tests/                dusage_cli.rs, fastdel_cli.rs, search_cli.rs (run the built binaries)
```

## Rules for every lane

- Edit only the files your lane owns. Extra FFI decls/structs/constants go in
  your own `win/*.rs` or `unix/*.rs` file, not `sys.rs`. If you truly need a
  change elsewhere, report it instead of making it.
- Platform differences belong in `crate::native` (the `win`/`unix` module), never
  in `scan.rs`, `prune.rs` or `report.rs`; reaching for `#[cfg(target_os)]` there
  is a design smell to raise, not to fix locally.
- Every `unsafe` block gets a `// SAFETY:` comment. Struct layouts for FFI are
  `#[repr(C)]` and must match the Microsoft Learn definition; add a
  `size_of`/`offset_of!` test per struct against the documented layout.
- Per-entry I/O errors never abort: return/collect them, classify with
  `model::ErrorKind`.
- Tests that need admin (raw volume, USN) must detect `ERROR_ACCESS_DENIED`
  and return early with an `eprintln!("skipped: needs admin")`, not fail.
- Tests use unique dirs under `std::env::temp_dir()` and clean up after.
  Junctions in tests: `cmd /c mklink /J link target` (no admin needed).
  Symlinks need Developer Mode: skip the test if creation fails.
- `cargo clippy --all-targets -- -D warnings` and `cargo test` must pass.

## Contracts

### queue (`src/queue.rs`)

```rust
pub fn par_for_each<T, F>(initial: Vec<T>, threads: usize, f: F)
where T: Send + 'static, F: Fn(&T, &dyn Fn(T)) + Send + Sync;
```
Signature is frozen. Requirements: a single `Mutex<State{queue, active}>` plus
`Condvar` (no sleep polling). Pop and `active += 1` happen in one critical section.
Termination when queue empty and `active == 0`. A panic in `f` must not
hang the other workers. The panic propagates to the caller after all workers stop.

### cli (`src/cli.rs`)

```rust
pub struct Args { /* positionals + flags */ }
impl Args {
    pub fn parse(raw: impl IntoIterator<Item = String>, value_flags: &[&str], bool_flags: &[&str]) -> Result<Args, String>;
    pub fn positional(&self, i: usize) -> Option<&str>;
    pub fn positionals(&self) -> &[String];
    pub fn flag(&self, name: &str) -> bool;            // "--dry"
    pub fn value(&self, name: &str) -> Option<&str>;   // "--age 7d" or "--age=7d"
}
pub fn parse_size(s: &str) -> Result<u64, String>;   // "1073741824", "300M", "1.5G", "512KiB", "2T"; 1K = 1024
pub fn parse_age(s: &str) -> Result<Option<std::time::Duration>, String>;
    // "30s","15m","2h","7d","1w"; bare number = days (back-compat, "0.0834" ok);
    // any negative bare number = Ok(None) = no age filter; garbage = Err
pub fn parse_threads(s: &str) -> Result<usize, String>; // >= 1
pub fn default_threads() -> usize;                      // 4x available_parallelism, fallback 32
pub fn fmt_bytes(b: u64) -> String;                     // "1.23 GB" (decimal, matches existing output)
```
Unknown `--flags` are an error. `-h/--help` is a bool flag the caller handles.
A `--` ends flag parsing. Negative numbers like `-1` are positionals, not flags.

### guard (`src/guard.rs`)

```rust
pub fn is_protected_root(p: &Path) -> bool;
pub const PROTECTED_SUMMARY: &str;   // the refusal message's "what" clause
```

Two implementations behind one name. **Windows:** true for any volume root or share root in
every spelling (`C:`, `C:\`, `\\?\C:\`,
`\\server\share`, `\\?\UNC\server\share\`, `\\.\C:`), `%SystemRoot%`,
`%ProgramFiles%`, `%ProgramFiles(x86)%`, `%ProgramData%`, `%USERPROFILE%`, `C:\Users`,
and any ancestor of them. Normalise via `std::path::absolute` + components
(case-insensitive, trailing separators and `.`/`..` resolved) and also try
`fs::canonicalize` when the path exists, so a junction that points at a protected
dir is caught. fastdel refuses every protected root regardless of filters. Loopback UNC forms
(`\\localhost\C$`, `127.0.0.1`, `[::1]`, `<COMPUTERNAME>`, `\\?\UNC\localhost`) map to
the drive they name; other local `$` shares (`ADMIN$`, `IPC$`) are refused.

**Linux:** normalise with `std::path::absolute` + components, then `fs::canonicalize` when the
path exists, so a symlink to a system directory is caught. Protected when the candidate lies
inside an immutable system tree (`/etc`, `/usr`, `/bin`, `/sbin`, `/lib*`, `/boot`, `/proc`,
`/sys`, `/dev`, `/run`), or is a data root (`/var`, `/opt`, `/srv`, `/root`, `/home`, `$HOME`)
or an ancestor of one. `/` is always protected, and so is a path that cannot be normalised.
Their children stay prunable (`/var/tmp`, `/opt/app/cache`), the way `C:\Windows\Temp` does on
Windows. Mount points are deliberately not special-cased: a prune never descends into one, so
only a path the user typed can be a mount.

**macOS:** the same three layers, and both spellings. Whole subtrees: `/System`, `/Library`,
`/usr`, `/bin`, `/sbin`, `/etc`, `/private/etc`, `/Applications`, `/cores`, `/dev`. Refused with
their ancestors but not their children: `/Users`, `$HOME`, `/opt`, `/Volumes`, `/private/tmp`,
`/private/var`, and every volume root listed under `/Volumes`. `/` is always protected. The
canonical form is not enough on its own and the lexical one is not either — `/etc` and `/tmp`
and `/var` are symlinks into `/private`, so a path is protected when **either** spelling
matches, which is why `/etc/passwd` and `/private/etc/passwd` both answer and why `/private/var`
is refused while `/private/var/folders/x/y` is not. That last pair is deliberate: `$TMPDIR`
lives under `/private/var/folders`, and a pruner that cannot work there cannot do its job.

### report (`src/report.rs`)

```rust
pub struct ReportOptions { pub top_n: usize, pub min_big: u64, pub show_alloc: bool, pub by_ext: bool }
pub fn render_text(r: &ScanResult, o: &ReportOptions, out: &mut dyn std::io::Write) -> std::io::Result<()>;
pub fn render_json(r: &ScanResult, out: &mut dyn std::io::Write) -> std::io::Result<()>;
pub fn json_escape(s: &str, out: &mut String);
```
The text format keeps the existing header/sections (TOTAL line, top entries,
big files) and adds: on-disk column when `show_alloc`, a by-extension section,
and a footer with skipped reparse points, skipped mount points (`--one-filesystem`), hardlink
dupes, stream bytes, and error counts by category. Directory rows end with the platform's
separator (`std::path::MAIN_SEPARATOR`). JSON is one object containing every `ScanResult` field. Use
`elapsed_secs` as an f64 and `source` as a label. It must be valid JSON for any
path (control chars, quotes, backslashes, non-BMP).

### Platform layer (`src/win/*`, `src/unix/*`, `src/mac/*`) — the `crate::native` surface

All three platforms implement exactly this, and nothing above the platform layer knows which
one is present:

This is the whole surface — every item below is called from above the platform layer, so a
new platform must supply all of it. The eager half (`Entry`/`DirReader`) is what `scan`,
`prune`, `du` and `watch` use; the lazy half (`list`/`Lite`) is what `search` and `find`
walk, because a walk that only needs names and types must not pay a stat per entry.

```rust
pub struct Entry { /* platform fields */ }
impl Entry {
    pub fn is_dir(&self) -> bool;
    pub fn is_reparse(&self) -> bool;               // Windows: any reparse point; POSIX: symlink
    pub fn modified(&self) -> std::time::SystemTime;
}
pub fn is_skipped(e: &Entry) -> bool;              // "count as a link, never follow"
pub struct DirReader;
impl DirReader {
    pub fn new() -> Self;
    /// Enumerate one directory, skipping "." and "..". Per-entry failures go into
    /// `errs`; only an unreadable directory is returned as Err.
    pub fn read(&mut self, dir: &Path, out: &mut Vec<Entry>, errs: &mut ErrorCounts)
        -> std::io::Result<()>;
}
pub fn read_plain(dir: &Path, out: &mut Vec<Entry>, errs: &mut ErrorCounts) -> io::Result<()>;
pub fn refuse_reparse_root(path: &Path) -> io::Result<()>;
pub fn file_id_of(path: &Path) -> io::Result<u128>;
pub fn named_stream_bytes(path: &Path) -> io::Result<u64>;   // POSIX: always 0
pub fn dev_of(path: &Path) -> io::Result<u64>;               // 0 on Windows
pub fn other_filesystem(e: &Entry, root_dev: u64) -> bool;   // --one-filesystem boundary
pub fn same_filesystem(e: &Entry, parent_dev: u64) -> bool;  // prune must not cross mounts
pub fn is_unsupported(e: &io::Error) -> bool;                // backend fallback trigger
pub fn is_denied(e: &io::Error) -> bool;

// The lazy half, for the path walks.
pub struct Name;                                   // a name range in its directory's arena
impl Deref for Name { type Target = OsStr; }
// Ord + AsRef<OsStr> + AsRef<Path>, so a walker sorts and joins it like an OsStr.
pub struct Lite;                                   // name + kind + its directory + a stat slot
impl Lite {
    pub fn is_dir(&self) -> bool;
    pub fn is_reparse(&self) -> bool;
    pub fn kind(&self) -> Kind;                    // from the directory record, free
    pub fn stat(&self) -> io::Result<Stat>;        // deferred and cached, one lstat
}
pub fn list(dir: &Path, out: &mut Vec<Lite>, errs: &mut ErrorCounts) -> io::Result<()>;
pub fn lstat(path: &Path) -> io::Result<Stat>;      // never follows
pub fn stat(path: &Path) -> io::Result<Stat>;       // the --follow/-L exception
pub fn filesystem_types() -> HashMap<u64, String>;  // for -fstype; empty where unknown
pub const POSIX_FIELDS: bool;                       // mode/uid/gid/links are real
pub fn path_bytes(p: &Path) -> &[u8];               // change-feed helpers
pub fn os_from_bytes(b: &[u8]) -> OsString;

pub mod delete { pub fn delete_entry(path: &Path) -> io::Result<()>;
                 pub fn disk_order(id: u128) -> u128;   // sort key: where a file's record lies
                 pub struct RecordLoader;               // for_path fails off Windows, without
                                                        // admin rights and off NTFS
                 pub fn remove_tree(path: &Path) -> (u64, ErrorCounts); }

pub mod df {
    pub struct FsUsage {
        pub filesystem: String,      // "/dev/root", "tmpfs", "C:"
        pub fs_type: Option<String>, // "ext4", "NTFS", ... None when the platform will not say
        pub mount: PathBuf,
        pub size: u64, pub used: u64, pub available: u64,
        pub inodes: Option<u64>, pub inodes_used: Option<u64>, pub inodes_free: Option<u64>,
        pub device: u64,             // st_dev on Linux; 0 on Windows (rows keyed by name)
    }
    pub fn filesystems() -> io::Result<Vec<FsUsage>>;       // every mount, mount order
    pub fn usage_of(path: &Path) -> io::Result<FsUsage>;    // the mount holding path
}

pub mod watch {
    pub fn resolve_root(root: &Path) -> PathBuf;   // canonicalise: feeds report real paths
    pub struct ChangeSource;
    impl ChangeSource {
        pub fn open(root: &Path) -> Option<ChangeSource>;   // None => full rescans
        pub fn open_err(root: &Path) -> io::Result<ChangeSource>;  // same, with the reason
        /// Wait up to `interval` for changes; the affected entry paths.
        pub fn poll(&mut self, interval: Duration) -> io::Result<Vec<PathBuf>>;
    }
}
```

`ChangeSource` is the NTFS USN journal on Windows (elevated; returns Err when the journal
was truncated, which forces a full rescan), inotify on Linux (an unprivileged watch tree
with `IN_Q_OVERFLOW` mapped to Err) and kqueue `EVFILT_VNODE` on macOS (one watch per
directory, up to `MAX_WATCHED_DIRS`; a tree past that gets `None`, and `EV_ERROR` or
`NOTE_REVOKE` becomes Err mid-stream). All three return paths, and `scan::top_for` decides
which top-level entry each one belongs to. In every case `Err` and `None` mean the same
thing to the caller: reopen the feed and rescan everything, paced by the interval. `open_err`
exists so the reason can be printed: on Windows the whole difference between a feed and no
feed is whether the process holds an administrator token, and
"no change feed (Access is denied)" says so.

`Stat`, `Kind` and `POSIX_FIELDS`'s consumer live above the platform layer in
`src/model.rs`; `POSIX_FIELDS` is how a caller tells "no mode bits" from "mode 0", which is
what `find -perm` refuses on.

### win::enumerate (`src/win/enumerate.rs`)

```rust
pub struct Entry {
    pub name: std::ffi::OsString,
    pub attributes: u32,
    pub reparse_tag: u32,          // 0 unless FILE_ATTRIBUTE_REPARSE_POINT
    pub size: u64,                 // EndOfFile
    pub alloc: u64,                // AllocationSize
    pub file_id: u128,             // 0 when unknown
    pub last_write: u64,           // FILETIME as 100ns ticks since 1601
    pub change_time: u64,
}
pub struct DirReader { /* owns a reusable 64 KiB buffer (Vec<u64> for alignment) */ }
impl DirReader {
    pub fn with_buffer(bytes: usize) -> Self;
    /// Opens with FILE_LIST_DIRECTORY|SYNCHRONIZE, BACKUP_SEMANTICS|OPEN_REPARSE_POINT.
    /// Uses FileIdExtdDirectoryInfo; on ERROR_INVALID_PARAMETER/INVALID_LEVEL/NOT_SUPPORTED
    /// falls back to FileIdBothDirectoryInfo (64-bit id) for this and later calls.
}
pub fn volume_serial(path: &std::path::Path) -> std::io::Result<u64>;
/// Sum of named ($DATA other than the unnamed one) alternate stream sizes.
pub fn named_stream_bytes(path: &std::path::Path) -> std::io::Result<u64>;  // FindFirstStreamW/FindNextStreamW
pub fn cluster_size(path: &std::path::Path) -> std::io::Result<u64>;        // GetDiskFreeSpaceW on the volume root
/// Err ("root is a reparse point; pass its target") when `path` itself is a reparse point.
pub fn refuse_reparse_root(path: &std::path::Path) -> std::io::Result<()>;
pub fn file_id_of(path: &std::path::Path) -> std::io::Result<u128>;
```

### unix::enumerate (`src/unix/enumerate.rs`)

`Entry` carries `name`, `is_dir`, `is_link`, `size`, `alloc` (`st_blocks * 512`),
`file_id` (`dev << 64 | ino`) and `dev`. Directories are read with a raw
`getdents64` over one reusable 64 KiB buffer, and each record's `d_reclen` is checked
against the buffer, the name offset and the NUL before anything is parsed — a record
that is short, overlong, unaligned or unterminated is an error, never a read past the
buffer, and the same holds for an empty name. Sizes and timestamps come from `statx`
with `AT_SYMLINK_NOFOLLOW`, resolved against the open directory descriptor where a
listing already holds one, which is why the Linux backend no longer pays one path
resolution per entry. `read_plain` leaves `alloc`, `file_id` and `dev` zero, matching
the "size on disk unknown" contract. `refuse_reparse_root` refuses a symlink root;
`file_id_of` is the inode identity that makes `--dedup-hardlinks` correct; `dev_of` and
`other_filesystem` implement `--one-filesystem`; `same_filesystem` stops a prune at a
mount point.
The tests build directory batches by hand for every malformed-record case above, and
compare against a real fixture for names, sizes and dir flags, confirming that a
symlink is reported as one and is never followed. Windows bounds-check
`NextEntryOffset`/`FileNameLength` (bytes) against the returned buffer the same way.

### mac::enumerate (`src/mac/enumerate.rs`)

The same shapes as `unix::`, over different calls. `Entry` carries `name`, `is_dir`,
`is_link`, `size`, `alloc` (`st_blocks * 512`), `file_id` (`dev << 64 | ino`) and `dev`.
`Dir` opens with `open` (`O_RDONLY|O_DIRECTORY|O_CLOEXEC|O_NONBLOCK`), hands the descriptor
to `fdopendir`, and `readdir$INODE64` returns one `struct dirent` at a time; the entry type
comes free from `d_type` and the name is bounded by `d_namlen`. `fstat_at` resolves a name
against `dirfd(DIR *)` with `fstatat$INODE64` and `AT_SYMLINK_NOFOLLOW`, which is both the
`lstat` the eager path takes and the deferred `Lite::stat`. Darwin has no `getdents64`, so
the batch-restart logic the Linux enumerator needs has no counterpart: a directory that
mutates mid-read is reported as the kernel streamed it.

`struct stat` (144 bytes), `struct dirent`, `struct kevent` and `struct statfs` (2168 bytes,
`__DARWIN_STRUCT_STATFS64` from Apple's `bsd/sys/mount.h`, `f_fstypename` at 72) are declared
in `src/mac/sys.rs` and pinned by `const` `size_of`/`offset_of` assertions. Those execute in a
cross-check and prove only that the declaration is self-consistent; the macOS legs are what
prove it against libSystem, and the mount-record test is the one that catches a `struct statfs`
bound at the wrong offset. The `$INODE64` link names are what Darwin's headers resolve
`readdir`, `stat`, `lstat`, `fstatat`, `statfs` and `getmntinfo` to on x86_64, the plain
symbols filling the legacy structs of the same names instead; on arm64 those aliases compile
out and the plain names are the 64-bit ones. `open` is variadic, as in C, because rustc
rejects a fixed-arity declaration of it on Darwin.

`sys::mounts()` is the mount table: `getmntinfo$INODE64`, queried with `MNT_NOWAIT` so a dead
network mount cannot block it. `filesystem_types` keys it by the device `stat` reports for
each `f_mntonname`, because Darwin's `struct statfs` has no `st_dev` (`f_fsid` is a filesystem
id, not a `dev_t`), and `mount_roots` hands the same list to the guard so a filesystem mounted
outside `/Volumes` is still refused as a volume root. It returns an empty map when the kernel
answers nothing, which is "no names" rather than a wrong name.

### mac::delete (`src/mac/delete.rs`)

`unlink`/`rmdir`, path-based, chosen over `unlinkat` because `delete_entry` is handed a full
path and no directory descriptor. Neither follows a symlink. `remove_tree` is the same
explicit-stack walk as Linux's.

### mac::watch (`src/mac/watch.rs`)

`ChangeSource` is FSEvents first and kqueue second. The FSEvents stream watches a hierarchy
from one stream — `FSEventStreamCreate` with `WatchRoot` and without `UseCFTypes`, scheduled on
a dispatch queue so no run loop thread is owned — and its callback folds each batch into a
`Mutex<Buffer>` + `Condvar` that `poll` drains through the same quiet window inotify uses.
`MustScanSubDirs`, `EventIdsWrapped` and `RootChanged` become `Err`, which the caller already
turns into a full rescan; that is the fallback the owner required, and it is why the kqueue
feed staying as a second implementation is safe rather than load-bearing.

The kqueue feed is the fallback, unchanged in behaviour: one `kqueue()`, one `EVFILT_VNODE`
registration per directory with `EV_CLEAR`, `NOTE_WRITE`
and the rest. `poll` blocks for the first event then drains until nothing is ready. kqueue
names the directory, never the entry, so the reported path is the changed directory, which
`top_for` attributes to the top-level entry containing it; for the root itself the children
are reported instead.

### win::delete (`src/win/delete.rs`)

```rust
/// Delete one entry *without following* it: a junction/symlink is removed as a link.
/// Opens with DELETE|FILE_READ_ATTRIBUTES|FILE_WRITE_ATTRIBUTES, BACKUP_SEMANTICS|OPEN_REPARSE_POINT.
/// Tries FileDispositionInfoEx(DELETE|POSIX_SEMANTICS|IGNORE_READONLY_ATTRIBUTE);
/// on INVALID_PARAMETER/NOT_SUPPORTED falls back to clearing READONLY and FileDispositionInfo.
/// A non-empty directory yields ERROR_DIR_NOT_EMPTY.
pub fn delete_entry(path: &std::path::Path) -> std::io::Result<()>;
/// Recursive delete of `path` that never descends into reparse points (they are unlinked),
/// using `win::enumerate::DirReader` + `delete_entry`, deepest-first. Per-entry errors are
/// counted and the walk continues. Returns (deleted_entries, errors).
pub fn remove_tree(path: &std::path::Path) -> (u64, crate::model::ErrorCounts);
```
Tests cover: a read-only file, a nested tree, a junction whose target must
survive with its contents intact, a long path (>260 chars), and an open file (sharing
violation is reported, not panicked).

### win::usn (`src/win/usn.rs`)

```rust
pub struct JournalInfo { pub journal_id: u64, pub first_usn: i64, pub next_usn: i64, pub lowest_valid_usn: i64, pub max_usn: i64 }
pub struct UsnRecord { pub file_ref: u128, pub parent_ref: u128, pub usn: i64, pub reason: u32, pub attributes: u32, pub name: std::ffi::OsString }
pub struct Volume { /* owned \\.\X: handle */ }
impl Volume {
    pub fn open(letter: char) -> std::io::Result<Volume>;             // needs admin
    pub fn for_path(p: &std::path::Path) -> std::io::Result<Volume>;  // volume of p (drive-letter paths only)
    pub fn query(&self) -> std::io::Result<JournalInfo>;              // FSCTL_QUERY_USN_JOURNAL
    /// FSCTL_READ_USN_JOURNAL from `start`; returns records and the next start USN.
    /// ERROR_JOURNAL_ENTRY_DELETED / journal id mismatch -> io::Error the caller treats as "full rescan".
    pub fn read(&self, journal_id: u64, start: i64) -> std::io::Result<(Vec<UsnRecord>, i64)>;
    /// FSCTL_ENUM_USN_DATA over the whole MFT (names + parent refs, no sizes).
    pub fn enumerate(&self, f: &mut dyn FnMut(UsnRecord)) -> std::io::Result<()>;
    /// Resolve a file reference to a full path (OpenFileById + GetFinalPathNameByHandleW).
    pub fn path_of(&self, file_ref: u128) -> std::io::Result<std::path::PathBuf>;
}
```
Handle USN_RECORD_V2 and V3 (V3 has 128-bit refs). FSCTL codes are computed by
a `const fn ctl_code` and checked against winioctl.h values in tests.

### win::mft (`src/win/mft.rs`)

```rust
pub struct MftEntry { pub frn: u64 /* record index | seq<<48 */, pub parent: u64, pub name: std::ffi::OsString,
                      pub is_dir: bool, pub size: u64, pub alloc: u64, pub links: u16, pub reparse: bool,
                      pub approx: bool /* $DATA header not found (attribute list) */,
                      pub other_names: Vec<(u64, std::ffi::OsString)> /* further hardlinks: parent, name */ }
/// Pure parsers, testable on synthetic buffers:
pub fn apply_fixup(record: &mut [u8], bytes_per_sector: usize) -> Result<(), String>;
pub fn decode_runlist(data: &[u8]) -> Result<Vec<(i64 /*lcn, -1 sparse*/, u64 /*clusters*/)>, String>;
pub fn parse_record(record: &[u8], index: u64) -> Result<Option<MftEntry>, String>; // one record alone; None = not in use / extension record
/// Read every in-use record of the volume's $MFT (FSCTL_GET_NTFS_VOLUME_DATA, $MFT runlist from record 0
/// and its attribute list). Needs admin. Callback per entry; per-record parse errors are counted, not fatal.
pub fn scan_volume(letter: char, f: &mut dyn FnMut(MftEntry)) -> std::io::Result<MftStats>;
/// The same read, folded per worker: `Record` borrows its names from the record, so only the ones
/// wanted are decoded. `scan --mft` uses this with `scan::mft_tree::Part`.
/// Setting `stop` ends it early with `Interrupted`.
pub fn fold_volume<S: Default + Send>(letter: char, stop: &AtomicBool, each: &(dyn Fn(&mut S, &Record<'_>) + Sync))
    -> std::io::Result<(Vec<S>, MftStats)>;
pub struct MftStats { pub records: u64, pub in_use: u64, pub parse_errors: u64, pub approx_records: u64, pub elapsed: std::time::Duration }
```
Every non-DOS `$FILE_NAME` is a hardlink. The first WIN32 name (else POSIX) is `name`/`parent`,
and the rest go to `other_names`. `scan` walks one link per (parent, name), and
`--dedup-hardlinks` keys on the record index. Sizes come from the unnamed `$DATA` (resident:
value length, `alloc = 0`; non-resident: the VCN-0 extent's data and allocated sizes).

`fold_volume` splits the `$MFT` stream into record-aligned jobs of at most 4 MiB, without sparse
runs and without stretches of 64 KiB or more that `$MFT`'s own `$BITMAP` marks free (if the bitmap
cannot be read, everything is). Up to 16 workers read them through one `FILE_FLAG_NO_BUFFERING |
FILE_FLAG_OVERLAPPED` volume handle into 4 KiB-aligned buffers. One handle matters: NTFS flushes the
volume at the first read through each new one, 0.1-0.4 s a time. Base records with an
`$ATTRIBUTE_LIST` are held, and extension records (non-zero base reference) are collected by base
index. Both are merged after all workers finish, so names and `$DATA` in extension records count.
`approx` is set only when a list-bearing file still has no `$DATA` header; `scan` prints a note
with the count.

### scan / prune (wave 2)

Implemented as designed after wave 1. Signatures as built:

```rust
// scan.rs
pub enum Backend { Auto /*default*/, ReadDir, Batched, Mft }
pub struct ScanOptions { pub root: PathBuf, pub threads: usize, pub min_big: u64, pub top_n: usize,
                         pub backend: Backend, pub dedup_hardlinks: bool, pub streams: bool,
                         pub by_ext: bool, pub one_filesystem: bool }
impl ScanOptions { pub fn new(root: impl Into<PathBuf>) -> Self; }  // defaults: default_walk_threads(), 1 GiB, top 60, Auto
pub fn scan(o: &ScanOptions) -> io::Result<ScanResult>;
pub fn watch(o: &ScanOptions, interval: Duration,
             on_update: &mut dyn FnMut(&ScanResult, &str) -> bool) -> io::Result<()>;

// prune.rs
pub struct PruneOptions { pub root: PathBuf, pub min_age: Option<Duration>, pub prefixes: Vec<String>,
                          pub threads: usize, pub dry: bool, pub log: Option<PathBuf>, pub list_limit: usize }
pub struct Candidate { pub path: PathBuf, pub name: String, pub is_dir: bool, pub is_reparse: bool, pub modified: SystemTime }
pub struct PruneReport { pub deleted_entries: u64, pub candidates_done: u64, pub candidates_failed: u64,
                         pub errors: ErrorCounts, pub first_failures: Vec<(String, PathBuf)>, pub elapsed: Duration }
pub fn plan(o: &PruneOptions) -> io::Result<(Vec<Candidate>, usize /*kept*/)>;
pub fn execute(o: &PruneOptions, cands: Vec<Candidate>, progress: &dyn Fn(u64, u64)) -> PruneReport;
```

`scan` errors only when the root itself is missing, unreadable, not a directory or a reparse
point; everything below is counted in `ScanResult::errors`. `Backend::Mft` is refused with an
explanation on Linux. With `one_filesystem`, a directory on another device is counted in
`ScanResult::skipped_mounts` instead of being scanned. `plan` refuses protected roots and
non-directory or reparse roots (`InvalidInput`); `execute` never errors (failures are in the report).
`watch` calls `on_update` with the initial scan and then after each rescan that changed something;
returning false stops it. Every tick is paced by `interval`, including the ticks that fall back
to a full rescan: with no change feed (no journal, or no elevation) or after a journal reset, the
loop sleeps first and then rescans, so a watch never spins. A tick whose feed is gone reports why
(`no change feed (...); full rescan`, `change journal reset (...); full rescan`) and reopens the
feed, so a journal that comes back is picked up without restarting the watch. Set
`DUSAGE_WATCH_TRACE` to log one stderr line per poll (`N records, usn A..B`) when the feed needs
debugging.

#### Deviations recorded by the lanes

- `MftEntry.approx` and `MftStats.approx_records` were added to the wave-1 MFT contract.
- `ScanOptions::new(root)` supplies the defaults, so callers set only what they override.
- `Source` has three labels (`ReadDir`, `Batched`, `Mft`); `auto` reports the backend actually used.
- `--dedup-hardlinks` needs file ids, so it applies to the batched backend only (readdir has none).
- **Exit codes.** dusage: 2 = bad arguments (it also prints "try 'dusage --help'"), 1 = scan failed,
  including a missing or reparse-point root. fastdel: 2 = bad arguments or `plan` refused
  (protected or reparse root, empty `--prefix`), 1 = some candidates failed to delete, 0 = success or `--dry`.
- `fastdel` keeps the positional form `<root> <min_age> [prefixes] [threads]`; a positional `""`
  prefix means all entries (as before), while an empty `--prefix` value exits 2.
- **Search exit codes.** `search` and `find`: 0 = something matched, 1 = nothing did, 2 = bad
  arguments or a path that does not exist. `-q` prints nothing and still reports 0/1.

#### Behaviour notes (wave 3)

- **Roots.** A scan or prune root that is itself a reparse point (junction/symlink) is
  refused with "root is a reparse point; pass its target" (`enumerate::refuse_reparse_root`),
  because `DirReader` opens with `OPEN_REPARSE_POINT` and would list nothing. fastdel also
  refuses a root whose canonical target is protected (guard canonicalizes).
- **Guard and UNC.** `\\localhost\C$\...`, `\\127.0.0.1\C$\...`, `\\<COMPUTERNAME>\C$\...` map
  to the drive they name before the protected-set comparison; other local `$` shares
  (`ADMIN$`, `IPC$`) fail closed. Unknown aliases of the machine are not detected.
- **Watch mode.** The USN journal path comparison uses the canonicalized root (junction and
  `subst` safe). Records are read incrementally from the last returned USN (never re-read from
  the start), with `USN_REASON_CLOSE` out of the reason mask so a close-only record cannot
  trigger a rescan; a record that carries CLOSE beside a real reason still arrives. Partial rescans keep untouched top-level entries as last scanned, so a
  hardlink with names in a rescanned and a kept top may be counted per name until the next
  full rescan. With `--dedup-hardlinks` (per-run dedup state) every rescan is therefore full.
  `on_update` fires only when something changed, not on quiet ticks.
- **fastdel log.** `--log` is opened in append mode before any deletion; one line per
  candidate (`DELETED`/`FAILED`/`DRY`) and per root-cause failure (`SUBFAILED`, capped) is
  written whole as it happens, then a `SUMMARY`, so a crash mid-run keeps the log.
- **fastdel throughput.** `prune::Ctx::delete_all` alternates between two phases: list
  directories until `SWEEP_FILES` files are gathered, then delete those files sorted by
  `disk_order`. Workers claim `FILE_CHUNK` files at a time from one cursor, so they stay close
  together on the disk and one huge flat directory spreads over all of them. A directory goes
  when its last entry does. With a `RecordLoader`, directories are listed level by level and
  both phases first load the records they are about to open, `LOAD_FILES` at a time; loading is
  best effort and never decides what is deleted.

### search, find and their primitives (0.5.0)

`dusage search` (contents) and `dusage find` (paths) share one engine; `Scope` picks which
half runs. Contracts as built:

```rust
// search.rs
pub enum Scope { Content, Paths }
pub struct Candidate { pub path: PathBuf, pub rel: String, pub size: u64,
                       pub modified: Option<SystemTime>, pub is_dir: bool, pub is_link: bool }
pub struct SearchOptions { /* roots, scope, pattern, invert, line_numbers, with_filename,
                              before, after, max_count, only_matching, files_with_matches,
                              files_without_matches, count, quiet, hidden, no_ignore, globs,
                              max_depth, max_file_size, threads, one_filesystem, text,
                              max_columns, encoding */ }
pub struct SearchReport { pub files: Vec<FileHits>, pub paths: Vec<Candidate>,
                          pub stats: Stats, pub any_match: bool }
pub fn search(o: &SearchOptions) -> std::io::Result<SearchReport>;

// pattern.rs
pub enum PatternKind { Literal, Regex }
pub struct Pattern;
impl Pattern {
    pub fn new(text: &str, fixed: bool, ignore_case: bool, word: bool) -> Result<Pattern, String>;
    pub fn find_at(&self, hay: &[u8], from: usize) -> Option<Match>;
    pub fn is_match(&self, hay: &[u8]) -> bool;
    pub fn find_all(&self, hay: &[u8], limit: usize) -> Vec<Match>;
}

// regex.rs — lazy DFA over the byte program, Pike VM underneath it and for the
// character program. Flags { case_insensitive, multi_line, dot_matches_newline }
pub struct Regex;
impl Regex {
    pub fn new_with(pattern: &str, flags: Flags) -> Result<Regex, String>;  // error names an offset
    pub fn find_at(&self, hay: &[u8], at: usize) -> Option<Match>;
    pub fn required_byte(&self) -> Option<u8>;   // prefilter for the line scanner
    pub fn literal(&self) -> Option<&[u8]>;      // the whole pattern is plain text
}

// The DFA is built on demand and cached per thread (`DfaCache`), keyed by a pattern id:
// states are pc sets folded with the assertion context of the position they sit at, and
// the cache is capped (MAX_DFA_STATES) so a pattern that explodes falls back to the VM.

// glob.rs — one gitignore-style pattern, matched against paths relative to the walk root
pub struct Glob { pub negated: bool, pub dir_only: bool }
impl Glob {
    pub fn new(pattern: &str) -> Result<Glob, String>;
    pub fn new_with(pattern: &str, ignore_case: bool) -> Result<Glob, String>;
    pub fn matches(&self, rel: &str, is_dir: bool) -> bool;
}

// ignore.rs — layers 1 and 2, plus the -g filter
pub struct IgnoreRules;
impl IgnoreRules {
    pub fn new(builtin: bool) -> Self;
    pub fn add_globs(&mut self, globs: &[String]) -> Result<(), String>;
    pub fn push_dir(&mut self, dir: &Path, rel: &str) -> usize;   // marker for pop_to
    pub fn pop_to(&mut self, mark: usize);
    pub fn is_ignored(&self, rel: &str, is_dir: bool) -> bool;
    pub fn whitelisted(&self) -> bool;   // a positive -g switches the layers off
    pub fn glob_allows(&self, rel: &str, is_dir: bool) -> bool;
}

// encodings.rs
pub enum Encoding { Utf8, Utf16Le, Utf16Be, Latin1 }
pub fn detect(sample: &[u8]) -> Encoding;             // BOM, else a NUL-byte pattern
pub fn needs_transcode(e: Encoding) -> bool;
pub fn to_utf8(bytes: &[u8], e: Encoding) -> Vec<u8>;

// preset.rs
pub struct Preset { pub name: String, pub prefixes: Vec<String>,
                    pub age: Option<Duration>, pub list_limit: Option<usize> }
pub fn builtin() -> Vec<Preset>;                     // cargo, node, agent-temp
pub fn effective() -> Result<Vec<Preset>, String>;   // config file over builtin, by name
```

**Threading.** The walk is single-threaded and deterministic: one `DirReader` at a time, the
ignore layers pushed as the recursion enters a directory and popped on the way out, and the
candidates sorted by relative path before anything is printed. Only the expensive half goes
wide — the candidate list becomes the input of `queue::par_for_each`, and each worker opens,
reads (64 KiB blocks) and matches one file. Results land back in a slot vector by candidate
index, so `-j` changes the clock, never the output order or the content. `-q` short-circuits:
it scans serially and returns at the first match without starting any worker. `find` never
reads file contents, so it has no parallel phase at all.

**Content scanning.** A file whose bytes need transcoding (UTF-16) is read whole, because a
code unit straddles any block boundary; everything else streams. A partial last line and the
`-B` history carry across blocks. `--max-count` stops reading the file, `--max-columns`
truncates a printed line, and `-o` caps matches per line so a pathological pattern cannot
grow the output without bound.

**Encodings.** `detect` reads a byte order mark, else infers UTF-16LE/BE from the NUL-byte
pattern those files have; Latin-1 is never inferred, only forced with `--encoding latin1`.
Line numbers are counted after transcoding, and match spans are mapped back to the original
byte offsets.

### tree and df (0.6.0)

`dusage tree` and `dusage df` replace the last two tools a disk investigation reaches for.
Both are front ends over the same two surfaces every other command uses — the walk and
`crate::native` — so neither adds a filesystem path of its own.

**tree.** Two passes through `native::enumerate::DirReader`, the same batched enumerator
`du` uses, so each entry arrives with both its apparent and its allocated size from one
syscall. The first runs on `par_for_each`, prints nothing and keeps one `Dir` per directory: a name range into a shared byte arena, its subtree's two sizes, and `u32`
links to its first child and next sibling. Files and links are added to their directory's
totals and to the two column widths as they go by, and dropped; a child's record always
follows its parent's, so one backwards pass then sums the subtrees. The second pass prints on
one thread, depth first, and lists each directory again; `Ahead` has workers list them in
that same order, at most 256 directories or 64k entries early. It rebuilds its file and link
rows with the same filters, sorts that one directory's rows and prints them. Totals and widths must be known before the first row,
which is what makes `--sort size` and right-aligned columns possible; the cost is a second
listing of every directory that has a file or link row, where tree(1) streams in one.

The filters are `search`'s, not a second copy of them: `IgnoreRules` is built the way
`search::walk_rules`/`root_rules` build it, pushed per directory as the walk descends and
popped on the way out, and `allow()` repeats the three steps of `search::allow` in the same
order (hidden rule, ignore layers, `-g` globs). A positive `-g` therefore switches the ignore
files off here exactly as it does there. A reparse point is printed as `name -> target` and
never entered — the walk never asks the kernel to follow one, the same rule as everywhere
else — and its own blocks are charged, which is what `du` charges it. A directory's apparent
contribution is zero (GNU's `-b` rule); its allocated blocks are counted.

Directory rows carry subtree totals, so the two passes and the arena are the design; a file
row is its own size. `--json` writes the same records in print order as one object, streamed
into the writer rather than assembled into a string.

**df.** `src/cmd/df.rs` holds every decision — which rows print, the three filters GNU df
applies (a zero-size filesystem, a dummy type, a second mount of one device), column widths,
units, the percent rule — and contains no `#[cfg(target_os)]`. The platform layer answers two
questions: `filesystems()` for the mount list with each mount's numbers, and `usage_of(path)`
for the filesystem holding one path.

Linux reads `statvfs` behind a `#[repr(C)]` struct asserted against `bits/statvfs.h` (112
bytes: `f_bsize` at 0, `f_blocks` at 16, `f_fsid` at 64, `f_namemax` at 80, `f_type` at 88)
and parses `/proc/self/mounts` — the table GNU df itself reads — with the four octal escapes
undone, because a mount point with a space in it is otherwise unparseable. Rows are keyed by
`st_dev` (`enumerate::dev_of`), the number `same_filesystem` already compares, which is what
keeps three `tmpfs` mounts three rows while collapsing one filesystem mounted twice.
`used` is `(f_blocks - f_bfree) * f_frsize`, and `available` is `f_bavail * f_frsize`: the
reserved blocks are used but not available, which is why Use% is computed against
`used + available` and rounded up.

Windows has no mount table file. `GetLogicalDrives` lists letters, `GetDriveTypeW` says which
are ready, `GetDiskFreeSpaceExW` answers the numbers, `GetVolumeInformationW` the type, and
`FindFirstVolumeW`/`GetVolumePathNamesForVolumeNameW` cover volumes mounted in folders so one
volume mounted twice is one row. `usage_of` resolves a path to its volume root with
`GetVolumePathNameW`. Inodes do not exist there and are `None`, not zero.

## Invariants the two commands keep

- Zero dependencies: `statvfs` and the Win32 calls are `extern` declarations, not crates.
- Read-only: neither writes, and neither opens a file.
- Never follow: tree prints a link and stops; df asks the kernel about a filesystem, never
  walks one.
- One platform surface: `cmd/tree.rs` and `cmd/df.rs` contain no platform branch, and every
  `unsafe` block sits under `src/unix/df.rs` or `src/win/df.rs` with a `SAFETY:` comment.
