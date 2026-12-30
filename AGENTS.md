# AGENTS.md — dusage repo

Guidance for agents developing this repo. The user intends to grow this into a
proper disk-tooling suite installed on PATH — keep the codebase easy to extend.
Module contracts and wave-3 behaviour notes: `docs/ARCHITECTURE.md`. Status of
every improvement: `docs/ROADMAP.md`.

## Layout

```text
src/lib.rs            module list; re-exports queue::par_for_each; `native` = win, unix or mac
src/queue.rs          par_for_each: condvar work queue (one mutex, panic-safe)
src/cli.rs            arg parser, human units (sizes, ages), thread default
src/guard.rs          protected-root guard, one implementation per platform
src/hyperlink.rs      --hyperlink-format: URL template, aliases, path encoding
src/model.rs          shared types: Totals, TopEntry, BigFile, ErrorKind/ErrorCounts, Source, ScanResult
src/report.rs         text / JSON rendering of ScanResult, SearchReport, path listings
src/scan.rs           scan engine (readdir / batched / mft backends) and watch
src/scan/mft_tree.rs  $MFT records to per-top totals, resolved upwards by record number
src/prune.rs          prune engine: plan + execute, streaming --log, deletes in disk order
src/preset.rs         prune presets (built in + presets.conf)
src/search.rs         search/find engine: tree walk, filters, streaming line scanner
src/pattern.rs        literal vs regex dispatch, case and word rules
src/regex.rs          Pike VM over a Thompson NFA (no backtracking)
src/glob.rs           gitignore-style glob matcher
src/ignore.rs         builtin caches + .gitignore/.ignore layers + -g filters
src/bytes.rs          memmem, case folding, word boundaries
src/encodings.rs      UTF-8/UTF-16/Latin-1/single-byte detection and transcoding
src/encoding_tables.rs  generated: WHATWG labels and single-byte tables (scripts/gen_encoding_tables.py)
src/win/sys.rs        shared FFI decls and helpers
src/win/enumerate.rs  batched directory enumeration, readdir fallback, reparse/stream helpers
src/win/delete.rs     handle-based delete that never follows reparse points
src/win/prefetch.rs   loads file records in bulk ahead of a delete (admin, NTFS)
src/win/usn.rs        USN journal query/read/enumerate, path by file reference
src/win/mft.rs        raw $MFT reader (admin)
src/win/watch.rs      --watch change feed over the USN journal
src/unix/sys.rs       errno table + inotify/poll FFI decls
src/unix/enumerate.rs readdir + statx enumeration, symlink/reparse-root checks, mount helpers
src/unix/delete.rs    unlink/rmdir delete that never follows symlinks
src/unix/watch.rs     --watch change feed over inotify
src/mac/sys.rs        Darwin `struct stat`/`struct dirent` layouts, kqueue decls, errno helpers
src/mac/enumerate.rs  readdir$INODE64 + fstatat enumeration, symlink/mount helpers
src/mac/delete.rs     unlink/rmdir delete that never follows symlinks
src/mac/watch.rs      --watch change feed: FSEvents, kqueue as the fallback
src/mac/fsevents.rs   the FSEvents stream, CoreServices/CoreFoundation FFI
src/cmd/              subcommand front ends: scan/big, search/find, prune/fastdel
src/bin/dusage.rs     thin CLI over cmd::dispatch + cmd::finish
src/bin/fastdel.rs    thin CLI over cmd::prune
tests/                dusage_cli.rs, fastdel_cli.rs, search_cli.rs (run the built binaries)
```

The three platform modules expose the same small surface, which is all `scan.rs`,
`prune.rs` and `guard.rs` see through `crate::native`:

```rust
enumerate::{Entry, DirReader::read(dir, out, errs), read_plain, is_skipped,
            refuse_reparse_root, file_id_of, named_stream_bytes, dev_of,
            other_filesystem, same_filesystem, is_unsupported, is_denied}
delete::{delete_entry, disk_order, RecordLoader}
watch::{resolve_root, ChangeSource::open(root), ChangeSource::open_err(root),
            ChangeSource::poll(interval) -> Vec<PathBuf>}
```

All `unsafe` and FFI lives under `src/win/`, `src/unix/`, `src/mac/` or `src/simd.rs`; code
outside those is safe Rust. `src/simd.rs` is the only non-platform module with
intrinsics: x86 vector loads for one-byte search and counting, reached only
after a runtime feature check and always falling back to a portable loop.
`par_for_each(initial, threads, f)` runs `f(&item, push)` per item; children are
enqueued via `push`. It stops when the queue is empty and nothing is active.

## Commands

- Format: `cargo fmt --check`
- Lint: `cargo clippy --all-targets -- -D warnings`
- Test: `cargo test` (tests needing admin skip themselves, and so do the link cases
  without Developer Mode or an elevated shell)
- Build: `cargo build --release`
- CI: the same four steps on `windows-latest`, `macos-15-intel` and `macos-15` (arm64) in
  `.github/workflows/ci.yml`, and on Linux in `.sentinel.yml`, plus a Linux smoke test that compares a `/usr` scan with
  `find -printf '%s'`. Run them locally before finishing.
- Install to PATH: `cargo install --path .` → `%CARGO_HOME%\bin` / `~/.cargo/bin`
- Cross-check the other platform without a toolchain VM:
  `rustup target add x86_64-pc-windows-msvc && cargo clippy --target x86_64-pc-windows-msvc --all-targets -- -D warnings`
- Smoke test: `dusage <small dir>` and `fastdel <dir> --age 7d --dry`
  (legacy `fastdel <dir> <age> <prefix> <n> --dry` still works)

## Invariants — do not break

1. **Zero dependencies.** std only. If a feature truly needs a crate, raise it
   explicitly — do not quietly add deps.
2. **dusage stays read-only.** No writes, ever (the USN journal is only
   queried and read).
3. **Never follow reparse points.** On Windows skip ANY entry with
   `FILE_ATTRIBUTE_REPARSE_POINT` (junctions, symlinks, DFS, dedup, WIM, ...),
   not just `is_symlink()`; on Linux a symlink is the whole class. A scan/prune
   root that is itself one is refused (`enumerate::refuse_reparse_root`); the user
   passes its target. A prune also stops at a mount point (`same_filesystem`), so
   a delete never walks into another device.
4. **fastdel is permanent** (no recycle bin). `guard::is_protected_root`
   refuses protected roots in every spelling (`C:`, `\?\C:\`, UNC, loopback
   admin shares, junction targets; on Linux `/`, the system trees, `/home`,
   `$HOME` and ancestors, symlink targets included) regardless of age/prefix filters. Never add
   an implicit yes/auto-confirm. An empty `--prefix` value is an error; a positional
   `""` prefix keeps its original meaning (all entries) for back-compat.
5. Deletion/scan callbacks must handle per-entry errors by skipping — a
   locked or vanished file must not abort the run.
6. **`unsafe` stays under `src/win/`, `src/unix/`, `src/mac/` and `src/simd.rs`**, each block with a
   `// SAFETY:` comment and FFI structs checked by size/offset tests.

7. **One platform surface.** `scan.rs`, `prune.rs` and `report.rs` must stay free
   of `#[cfg(target_os)]` where possible: put platform differences behind
   `crate::native`. The crate builds only for Windows, Linux and macOS (see `lib.rs`).

## Domain facts learned (Linux)

- `DirEntry::metadata()` is `lstat`: a symlink is described, never followed, so the
  enumerator needs no `FILE_FLAG_OPEN_REPARSE_POINT` equivalent.
- `file_type()` is free from `d_type` when the filesystem fills it; sizes still need one
  `statx` per entry (Rust's `metadata` uses `statx` on modern kernels), so the Linux
  `batched` backend is "one stat per entry", not "many entries per syscall".
- `st_blocks * 512` is the on-disk size; sparse and compressed files read 0 or small, which
  is the same number `du` reports and different from `ls -l`.
- A hardlink identity is `dev << 64 | ino`, the 128-bit stand-in for a Windows file id.
- A mount point is a directory whose `st_dev` differs from its parent's: the volume-root
  analogue. Mount points are scanned unless `--one-filesystem`, and never descended into by
  a prune (that is what makes "delete this tree" not delete another disk).
- inotify gives per-directory watches (a tree of 100k folders can exceed
  `max_user_watches`; the watcher then falls back to full rescans) and an
  `IN_Q_OVERFLOW` event when the queue drops events, which must force a full rescan.
- `rm -rf` on 50k entries took 0.60 s on 2 vCPUs; fastdel took 0.36 s. The parallel
  chunked delete wins here too, but the margin is much smaller than on Windows
  (reflinks/NTFS deletes are slower than ext4/overlayfs unlink).

## Domain facts learned (Windows)

- Directory mtime = last direct-child create/delete (not recursive).
- `DirEntry::metadata()` on Windows is served from the cached find data: no
  extra syscall.
- Worker defaults differ by what the workers wait for (docs/BENCHMARKS.md, "Whole drives").
  A walk with a *warm* cache plateaus near eight; a *cold* one is small random reads, one
  in flight per worker, and 32 is 2.4-2.5x faster than 8 on NVMe and about 1.2x on a hard
  disk. So `native::WALK_WORKERS` is 32 (`scan`, `big`, `du`, `tree`),
  `DELETE_WORKERS` 16 (NTFS serialises the updates) and `MAX_WORKERS` 8 (`search`, `find`).
  Never tune these on a warm cache alone.
- A delete costs one read and one write of the file's 1 KiB $MFT record, four to a 4 KiB page.
  In name order each page is read and rewritten several times; in record order, once.
- An NTFS file id is a record number with a reuse counter in its top 16 bits. Mask the counter
  before sorting (`delete::disk_order`). A freshly formatted test volume hides the mistake,
  because every counter there is 1.
- `FSCTL_FILE_PREFETCH` (type 1) loads the records of up to 768 files per call into the cache
  that opens use. It needs a volume handle, so administrator rights. Reading the volume directly
  does not warm that cache.
- Most $MFT writes of a mass delete are forced by NTFS's limit on unwritten metadata
  (`LogFileFullExceptions` in `FSCTL_FILESYSTEM_GET_STATISTICS`). One delete worker takes twice as
  long as 16; 4 and 16 are close.
- A file cannot be deleted through a handle opened by file id.
- `std::path::absolute` drops trailing dots and spaces and turns `nul` into a device. Append
  listed names to a verbatim path instead (`sys::wide_verbatim`).
- Reading a large file does not evict directory metadata: only the elevated standby-list
  purge makes a walk cold.
- Opening a directory (filter drivers included) is 75-80% of a warm walk. Opening by file id
  or relative to the parent handle costs the same as opening by path.
- Per-directory cost, not per-entry cost, is what a real volume pays: 1M entries
  in 1000 directories enumerate at 3.8M/s, `C:\Windows` (264k entries from 68k
  directories) at 41k/s.
- `FILE_ID_EXTD_DIR_INFO` (`GetFileInformationByHandleEx`) returns
  AllocationSize and a 128-bit FileId per entry without opening each file.
- std `remove_dir_all` already retries sharing violations; blind retries add
  nothing. fastdel reports final errors by category instead.
- `robocopy /L /E /XJ` is a decent correctness oracle for directory sizes.
- Hardlinks (pnpm stores, .git objects) inflate naive byte sums: measured at 21.4%
  on `C:\projects` and 43.7% on `C:\forge` against `--dedup-hardlinks`, which
  counts each FileId once. The 5-10% the user reported was an underestimate.
- Tool and agent temp dirs can regenerate at
  ~100 GB/day — that's why fastdel exists.
- The USN journal needs an administrator token for `CreateFileW` on the volume device
  (`\\.\X:` with `GENERIC_READ`);
  a non-elevated `--watch` has no feed at all and every tick is a full rescan (paced by the
  interval since 2026-11-21). `fsutil usn queryjournal` works unelevated, so it is not a test
  of whether a watch has a feed.
- Twelve real changes produced 28 journal records on both a busy system volume and a clean
  VHD: 3 per create (create, data write, close), 2 per data extend, 3 per rename (old name,
  new name, close), 1 per delete. `USN_REASON_CLOSE` is in nearly every one of them, so
  `--watch` masks it out and only a close-only record is dropped.
- Journal geometry is fixed when the volume is formatted: 1 TB C: gets 32 MB / 8 MB,
  a 512 MB VHD gets 1 MB / 256 KB, and `fsutil usn createjournal m=... a=...` returns 0
  afterwards without changing either. A purge therefore needs unread records to exceed the
  journal, which on C: means hundreds of thousands of records between two polls.

## Roadmap status (details in `docs/ROADMAP.md`)

Done: raw-attribute reparse skipping, verbatim/UNC guard, batched enumerator,
hardlink dedup, condvar queue, error categories, chunked parallel deletes, ADS
accounting (`--streams`), USN-assisted `--watch`, MFT backend (`--mft`),
`--json`, `--by-ext`, `--on-disk`, `fastdel --log`, human-unit age, real arg
parsing, CI, and (0.4.0) the whole Linux port: statx enumeration, inode dedup,
symlink handling, inotify `--watch`, Linux guard, `--one-filesystem`, Linux CI
and release artifacts.

Also done in 0.5.0: the search suite (`search`/`find` over one deterministic
walk plus a parallel content scanner) and the single binary with subcommands
(`dusage scan|big|search|find|prune`, `fastdel` and `del` aliases for `prune`,
presets for the pruner). Search limits are listed in `docs/ROADMAP.md`.

Also done, and merged to `main`: the macOS port, `src/mac/` as the third `crate::native`
arm — `readdir$INODE64`/`fstatat` enumeration, `unlink`/`rmdir` deletion, a kqueue
`EVFILT_VNODE` change feed and a macOS guard — cross-checked for `x86_64-apple-darwin`
and `aarch64-apple-darwin` from Linux, with `macos-15-intel` and `macos-15` CI legs. See the open item below for what that does
not prove.

Open:
- Validate the USN `--watch` path on a real volume in an elevated shell — done 2026-11-21 on
  DOOMBRINGER: 12 changes gave 4 update lines and 28 journal records, the incremental totals
  equalled a full scan, and a purged journal (a 20,000-file burst against the 1 MB journal a
  small volume gets) fails the read with 1181 and still lands on the right totals.
- Run the benchmark questions in `docs/ROADMAP.md` (no speedup is measured yet).
- Measure the Linux backends properly: the cold-cache numbers in README were taken on a
  2-vCPU container. The raw `getdents64` enumerator is shipped (#45) and the thread sweep
  is measured at 13 interleaved rounds on a 4-vCPU container (one thread per core is
  fastest for `scan` and `search`; 4x cores costs 35-58%), so what remains is `io_uring`
  batching, which the zero-dependency and read-only rules both argue against.
- Keep the macOS coverage alive. Both architectures build and test on real Macs —
  `macos-15-intel` binds the `$INODE64` symbols and `macos-15` binds the plain ones arm64
  uses — so what is left is coverage, not the platform: labels retire (`macos-14` was already
  gone when the arm64 leg was added) and MRI-14 tracks the schedule. `getmntinfo` and
  `struct statfs` are bound, so a volume root is refused wherever it is mounted and `-fstype`
  answers from the kernel's table. FSEvents and the kqueue feed's 4096-directory budget are
  MRI-13. The guard matches both the lexical and the canonical spelling of a path, because
  `/etc`, `/tmp`, `/bin`, `/sbin` and `/var` are symlinks into `/private` there. Details in
  `docs/ROADMAP.md`.

## Style

- Compact std code; comments only where semantics are non-obvious.
- Errors: `eprintln!` for diagnostics, keep going on per-file failures. Exit
  codes: dusage 2 = bad arguments, 1 = scan failed (including a missing or
  reparse-point root); fastdel 2 = bad arguments or plan refused (protected or
  reparse root), 1 = some candidates failed to delete.
