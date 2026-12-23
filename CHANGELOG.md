# Changelog

## [Unreleased]

### Fixed

- **`fastdel` could delete the wrong file on Windows.** A name ending in a dot or a space
  (`old.`) was tidied to its neighbour (`old`) before the delete, so the neighbour went, even
  when the age filter had kept it, and the run reported success. A file called `nul` or `con`
  could not be deleted at all. Names now reach NTFS exactly as they were listed.

### Changed

- **`fastdel` is about four times faster on a hard disk and three times faster on an SSD** when
  the cache is cold (37,000 entries: 103 to 25 s, and 6.3 to 2.0 s; without administrator rights
  about 31 s on the hard disk). It gathers files from many folders and deletes them in the order their records lie on the disk, not in
  name order. In an administrator shell it also has Windows load those records in bulk.

- **The first scan of an NVMe drive is about twice as fast on Windows.** `scan`, `big` and `du` now
  default to two workers per core up to 32 (was 8), and `fastdel` to one per core up to 16.
  The old ceiling came from warm-cache sweeps and held an NVMe drive to a queue depth of 8.
  `--threads` still overrides it.
- **`dusage tree` is about ten times faster on deep trees** (`C:\Windows`: 19.6 to 1.8 s), with
  the same output, for 8 to 21 MB more peak memory in the trees measured.
- **`--mft` uses a fifth of the memory or less, and is about 40% faster on NVMe** (2.8 GB to
  0.5 GB on a volume of 5.6M files). On a hard disk the time is unchanged: the disk is the limit.
- **`--mft` is about another third faster** (7.7 to 5.0 s on an NVMe volume of 5.5M files): it skips
  the free parts of the file table and reads through one handle instead of sixteen.
- `scan` no longer decodes the names of files it only counts.

## [0.6.0] - 2026-12-16

### Fixed

- **`find` on a deep tree is several times faster.** The sorted streaming walk's read-ahead
  starved after the first 64 queued directories (dropped siblings were never re-asked for, so
  the merge thread read the rest itself), and each directory's ignore files were probed with
  blind opens (23.4 CPU-seconds over the 68k directories of `C:\Windows`). Both fixed with
  byte-identical output; see the 0.6.0 entries under Added for the surrounding work.
- **macOS `--watch` over FSEvents leaked one reference per stream and reported a root-level
  change as the bare root.** The stream context now hands the framework `Arc::as_ptr` (its
  retain/release balance only its own references), and a root-level change is expanded to the
  root's children, as the kqueue feed already did.

- **`--watch` no longer spins when the change feed is unavailable.** Both fallback arms of
  `scan::watch` did a full rescan and printed it without sleeping, so a `--watch` whose journal
  never opened (any non-elevated Windows run: the volume device fails with error 5) ran at the
  speed of its own rescans — measured as 142,929 stdout lines from 5,063 rescans in 14 s over a
  38-file directory, against 370 lines from 12 rescans after the fix. Every tick is now paced by
  the interval, and the tick says why: `no change feed (<reason>); full rescan`,
  `change journal reset (<reason>); full rescan`, or `change feed restored; full rescan` when a
  journal appears while the watch is running.

- **`find --help` and the docs agree with the parser about the search-only flags.** The help
  called `-d` an unknown option when it is find's deprecated `-depth`, and `docs/SEARCH.md` and
  `docs/ROADMAP.md` still said the help listed `--pre`, `--pre-glob`, `--binary-files`, `-I` and
  `-d`, which it stopped doing in 0.5.0. Those five stay out of `find`: they describe how file
  contents are read.

### Added

- **`dusage tree`** prints the directory shape with both sizes per row, one record per
  directory (87 MiB to 4 MiB on a 1M-entry tree against the first implementation).
- **`dusage df`** reports mounted filesystems and their usage, per-volume, on every platform.
- **macOS is a supported platform** (`src/mac/`): `readdir$INODE64`/`fstatat` enumeration,
  `unlink`/`rmdir` deletion, a `getmntinfo`-backed guard, and `--watch` over FSEvents with the
  kqueue feed as fallback and no 4096-directory ceiling. CI runs `macos-15-intel` and
  `macos-15` (arm64) legs.
- **Search flags:** `--glob-case-insensitive`, `--encoding` takes the WHATWG labels and decodes
  the single-byte encodings, `--no-unicode` forces byte semantics, and `--hyperlink-format`
  wraps printed paths in terminal hyperlinks.
- **`dusage search --stats` breaks the scan down by directory.** Under the summary line, stderr
  lists the ten directories whose files took longest to scan (time, files, bytes, matches),
  slowest first, and one row for the rest. Without `--stats` nothing is timed.
- **`DUSAGE_WATCH_TRACE=1`** logs one stderr line per `--watch` poll with the number of journal
  records read and the USN span they covered.

### Changed

- **USN reason mask** leaves `USN_REASON_CLOSE` out, so a close-only record cannot trigger a
  rescan. Records that carry CLOSE beside a real reason still arrive.
- **`bench/windows/admin.ps1` section 3** records the watch as an experiment rather than a
  stdout stream: 12 known changes in 4 groups must produce 4 update lines, the journal's own
  record count and reason histogram come from `bench/windows/usn_probe.py` as an independent
  oracle, and the last update's totals must equal a full scan of the same tree. Validated on
  DOOMBRINGER with the journal open: 4 changed lines, 28 journal records, totals equal.

## [0.5.0] - 2026-11-18

`dusage` is a search tool as well as a disk tool: `search` reads file contents, `find` lists
paths, and `prune` gains presets. Both binaries come out of one codebase with nothing added
from outside the standard library.

### Added

- **stdin**: `dusage search` reads a piped stdin when no paths are given, or `-` when it is
  named, so `cat log | dusage search -n error` works like `grep`.

- **`dusage search`** (`grep`, `rg`): matching lines from `<pattern> [paths...]`, with
  `-i -w -v -n -H -h -l -L -c -o -q -a -F -e -g -t -A -B -C -m -j --max-depth
  --max-filesize --max-columns --encoding --hidden --no-ignore -x --json --color --stats
  --count-matches --files -Z`.
  Patterns are regular expressions or, with `-F`, plain text; a pattern that is plain text
  either way takes a byte-scan fast path instead of the engine. `-e` may repeat and every
  pattern is an alternative; `--count-matches` counts occurrences rather than lines, and
  `--files` lists what a search would read.
- **`dusage find`** (`ls`): paths by gitignore-style glob or, with `-F`, a substring, with
  `-t --ext --size --older --newer --dirs --files --long --json` and the same walk filters.
- **A regular expression engine of its own** (`regex.rs`): Thompson NFA run by a Pike VM, so
  matching is linear in the input and `(a+)+$` costs time rather than exploding. Lookaround,
  backreferences and `\p{...}` are refused with an error naming the offset. Inline
  `(?i) (?s) (?m)` are supported; case-insensitive matching folds ASCII letters.
- **Ignore rules that feel like ripgrep's.** The built-in cache list (`.git`, `.hg`, `.svn`,
  `node_modules`, `target`, `__pycache__`, venvs, `.tox`, `.mypy_cache`, `.pytest_cache`,
  `.ruff_cache`, `.gradle`), then `.gitignore` and `.ignore` read per directory as the walk
  descends, deeper files winning and `!` re-including. A **positive `-g` overrides the ignore
  rules**, so `-g '*.log'` searches a file `.gitignore` hides; `-g '!pattern'` only excludes.
  `--no-ignore` switches the rules off, `--hidden` includes dot entries, `-x` stays on the
  starting filesystem.
- **Encodings.** UTF-16LE and UTF-16BE are detected from a byte order mark or the NUL-byte
  pattern, and transcoded for matching and line numbering; `--encoding latin1` reads Latin-1,
  which is never inferred. A file with a NUL byte is reported as `Binary file ... matches`
  unless `-a`.
- **`prune --preset NAME` and `--print-presets`.** `cargo` (`target`, `cargo-target`, 1 week),
  `node` (`node_modules`, `.next`, `dist`, `build`, 2 weeks) and `agent-temp` (`tmp-`,
  `scratch-`, `session-markers`, `agent-`, 2 hours) ship built in; a `presets.conf` in
  `$DUSAGE_CONFIG`, `$XDG_CONFIG_HOME/dusage` or `%APPDATA%\dusage` adds or replaces them by
  name. Command-line `--age`/`--limit` override the preset, `--prefix` values are appended.
- **One binary.** `dusage scan|big|search|find|prune`, each with its own `--help`. The
  original `dusage <root> [min_big] [threads] [top_n]` form still means `scan`, and `fastdel`
  stays a separate binary whose command is `prune`.

### Changed

- `dusage --help` now prints the subcommand map plus the `scan` options; every other command
  has its own help text.
- `-h` inside `search` and `find` is `--no-filename`, as in grep, not help.

### Fixed

- A directory with no ignore file of its own dropped every rule above it: a `.gitignore` at
  the search root stopped applying to the directories the walk visited after it. The rule
  stack is now restored to the depth it had on entry.
- `-w` treated only ASCII as word characters, so `-w caf` matched inside `café`. Every byte of
  a multi-byte character is now a word byte, matching `rg` and a UTF-8 `grep`.

## [0.4.0] - 2026-11-18

`dusage` and `fastdel` now run on Linux as well as Windows. Everything the Windows build
does has a Linux equivalent except the NTFS-only read paths: there is no master file table
to read, and no named alternate data streams.

### Added

- **Linux support.** A scan walks `std::fs::read_dir` with one `statx` per entry, so every
  row still carries its on-disk size (`st_blocks`) and a 128-bit file id (`dev << 64 | ino`)
  for hardlink dedup. A 180k-file `/usr` scans in 0.9 s, the same totals as
  `find -printf '%s'`.
- **`--watch` on Linux** reads an inotify watch tree instead of the USN journal and rescans
  only the top-level entries that changed. A new directory is watched as it appears, a burst
  of writes is coalesced into one rescan, and a queue overflow falls back to a full rescan.
- **`-x, --one-filesystem`** keeps a scan on the root's filesystem, counting mount points as
  skipped instead of descending into `/proc`, `/sys` or another disk.
- **Protected roots on Linux**: `/`, `/etc`, `/usr`, `/bin`, `/sbin`, `/lib*`, `/boot`,
  `/proc`, `/sys`, `/dev`, `/run`, `/var`, `/opt`, `/srv`, `/root`, `/home`, `$HOME` and their
  ancestors are refused by `fastdel`, including through a symlink. Symlinks are the Linux
  reparse point: skipped by a scan, unlinked by a prune, refused as a root.
- `fastdel` never follows a tree into another filesystem: a mount point inside a candidate is
  left in place and reported, the way a junction is on Windows.
- Linux CI job (fmt, clippy, tests, release build, binary artifact) and a Linux tarball on
  release.

### Changed

- Error categories are read per platform: errno on Linux (`EACCES`, `ENOTEMPTY`, `ETXTBSY`,
  `ENOENT`) and the Win32 codes on Windows. Previously the Win32 numbers were assumed, which
  misclassified Linux errors (`5` is `EIO`, not "access denied").
- `enumerate::DirReader::read` takes an error sink, so a per-entry failure inside a directory
  listing is counted instead of dropped.
- Directory rows in the text report use the platform separator.
- `--streams` is documented as NTFS-only and reports 0 bytes elsewhere.

### Fixed

- A failed `--backend mft` request on Linux now explains itself instead of failing to build.

## [0.3.0] - 2026-11-15

### Changed

- `dusage --mft` is no longer experimental. It reads the master file table on up to 16
  threads, each with its own unbuffered volume handle, and scans a whole system drive about
  6x faster than the default backend (11 s against 66 s in the README benchmark).

### Fixed

- `--mft` failed on volumes whose `$MFT` has a non-resident attribute list, and on reads
  that were not sector aligned.
- `--mft` undercounted files with several hardlinks, and files whose attributes spill into
  extension records (extra names, or the data size of a fragmented file). Extension records
  are now merged into their base record, and the totals match the default backend.

## [0.2.0] - 2026-11-15

The first public release. `dusage` gains native Windows backends and accurate
on-disk sizes; `fastdel` becomes safer and deletes big trees in parallel. All
earlier positional commands keep working.

### Added

- **Batched enumeration** (default backend): `GetFileInformationByHandleEx`
  returns many directory entries per call, with each file's size on disk and
  128-bit file id at no extra cost.
- `dusage --on-disk`, `--by-ext`, `--json`, `--dedup-hardlinks`, `--streams`
  (named alternate data streams), `--backend auto|batched|readdir|mft`.
- `dusage --watch SECS`: periodic rescans; in an elevated shell the NTFS USN
  journal limits each rescan to the top-level entries that changed.
- `dusage --mft` (experimental, admin): reads the raw NTFS `$MFT`.
- `fastdel --age 7d|2h|30m`, `--prefix`, `--log FILE` (streamed, survives a
  crash), `--limit`, and a per-category error summary.
- Human sizes everywhere (`300M`, `1.5G`, `512KiB`).
- CI on Windows (fmt, clippy, tests, release build) and tagged binary releases.

### Changed

- `fastdel` deletes large subtrees and huge flat directories across all
  workers, not one thread per top-level entry.
- Deletion is handle-based with POSIX semantics, ignores the read-only
  attribute, and works on paths longer than 260 characters.
- The work queue uses a condition variable instead of 1 ms polling.

### Fixed

- `fastdel` turned an unparsable age (`7x`, `7d` on 0.1) into **1 day**; it is now
  an error.
- Reparse points other than symlinks and junctions (DFS, dedup, WIM, cloud
  placeholders) were followed by `dusage`; every reparse point is now skipped.
- `fastdel` followed a top-level junction when checking `is_dir`; links are now
  unlinked, never descended.
- The protected-root guard missed `\?\C:\`, UNC and loopback admin shares
  (`\localhost\C$`), `..` spellings and junctions to protected folders, and only
  applied when no filter was given. It now refuses every spelling, always.
- A panicking worker could hang the scan; it now propagates.
- A root that is itself a junction or symlink is refused instead of scanning
  as empty.
- Access-denied and vanished entries are counted and reported instead of
  silently missing from totals.

## [0.1.0]

Initial private version: `dusage` and `fastdel` over `std::fs`.
