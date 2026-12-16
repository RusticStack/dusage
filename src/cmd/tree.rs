//! `dusage tree`: the shape of tree(1), with the sizes tree cannot print.
//!
//! Two passes, listed with the batched enumerator so each entry arrives with its apparent
//! and allocated bytes from one syscall: the first, on every worker, sums the subtrees and
//! measures the columns; the second prints depth first, with workers listing the directories
//! it is about to reach. Neither the rows nor their order depend on the workers. Two size columns go
//! in front of every name — the bytes the entry occupies on disk (`st_blocks * 512` on Linux,
//! the allocation size the Windows enumerator returns) and the length it claims (`st_size`).
//! A directory's row carries its subtree, the way `tree --du` shows directory usage, so the
//! columns answer "how big is this branch" and "where did the bytes go" in one listing.
//!
//! # Links
//!
//! A symlink — on Windows any reparse point — is printed as the entry it is (`name ->
//! target`) and never followed, for the reason every other command refuses to: a link to an
//! ancestor is a cycle and a link to `/` is another device's bytes. Its own blocks are
//! counted, which is what `du` charges it.
//!
//! # Filters
//!
//! The ignore layers are find's: the builtin caches, `.gitignore`, `.ignore`, the parent
//! directories' files, and the same hidden rule, so `dusage tree` on a checkout shows what
//! `dusage find` would return. `-a` turns the hidden rule off, `--no-ignore` turns the files
//! off, and `-g` filters with a gitignore-style glob exactly as find's does (a positive
//! pattern switches the ignore layers off for the paths it names).
//!
//! # Memory
//!
//! One record per directory — its name in one byte arena, its subtree's two totals, and
//! the links to its first child and next sibling — so memory follows the directory count,
//! not the entry count. Files and links are summed and measured as the first pass meets
//! them and then dropped; the second pass lists a directory again when it prints it and
//! holds that one directory's rows while it sorts them. Totals and column widths have to be
//! known before the first row, which is why nothing is printed during the first pass.
//!
//! The price is a second listing of every directory that has a file or link row (none under
//! `-d`), and a tree that changes between the two passes: a row the second pass sees is
//! printed with the sizes it has then, under totals and a footer from the first.

use super::Fail;
use crate::cli::{default_walk_threads, Args};
use crate::ignore::{listed_name, IgnoreRules};
use crate::model::ErrorCounts;
use crate::native::enumerate::{self, DirReader, Entry};
use crate::par_for_each;
use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fs;
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};

const TREE_HELP: &str = "dusage tree - a directory tree with on-disk and apparent sizes

USAGE:
    dusage tree [PATH...] [OPTIONS]

Each line is one entry, indented the way tree indents it, with two sizes in brackets
before the name: the bytes it occupies on disk first, then the length it claims. A
directory's row is its whole subtree (as `tree --du` reports directory usage), a file's is
its own, and a link's is the link itself, because links are never followed.

OPTIONS:
    -L, --level N         descend at most N levels below the start point (1 = its children)
    -a, --all             include dot entries; hidden entries are skipped without it
    -d, --dirs-only       print directories only
    -h, --human-readable  powers of 1024 (4.0K, 13K), the same rule as `du -h`
        --si              powers of 1000
        --sort KEY        `name` (default, byte order) or `size` (largest on-disk subtree
                          first, ties by name)
        --no-ignore       do not read .gitignore, .ignore or the builtin caches
    -g, --glob PATTERN    skip entries a gitignore-style glob excludes, or with a positive
                          pattern show only what it names and ignore the ignore files
    -x, --one-file-system do not descend into a directory on another filesystem
        --json            one JSON object: the entries in print order, with both sizes and
                          the run's totals
        --help            show this help (there is no short help flag: -h is human-readable)
    -V, --version         print the version

OUTPUT:
    /tmp/tt
    ├── [   40   3]  a.txt
    ├── [    0   4]  link -> /tmp
    └── [   60   2]  sub
        └── [ 4096   2]  b

    3 directories, 2 files (4136 bytes on disk, 11 apparent)

    Both columns right-align on the widest value in the tree; -h and --si scale them.
    The footer keeps tree's directory and file counts and adds the run's totals.

LINKS AND ERRORS:
    A symlink (on Windows, any reparse point) prints its target and is never followed. An
    unreadable directory is reported once on stderr, counted as empty, and makes the run
    exit 1; a missing start point is the same. Bad arguments exit 2.
";

/// The flags `tree` takes, for [`super::accepted_flags`].
pub(super) const VALUE_FLAGS: &[&str] = &["-L", "--level", "--sort", "-g", "--glob"];

pub(super) const BOOL_FLAGS: &[&str] = &[
    "-a",
    "--all",
    "-d",
    "--dirs-only",
    "-h",
    "--human-readable",
    "--si",
    "--no-ignore",
    "-x",
    "--one-file-system",
    "--json",
    "--help",
    "-V",
    "--version",
];

/// The tree help text, for `dusage --help`.
pub fn help() -> &'static str {
    TREE_HELP
}

struct Options {
    all: bool,
    dirs_only: bool,
    /// `usize::MAX` when no limit was given; level 1 is the start point's children.
    level: usize,
    /// `Some(base)` under `-h`/`--si`, `None` for plain byte counts.
    human: Option<u64>,
    by_size: bool,
    json: bool,
    no_ignore: bool,
    globs: Vec<String>,
    one_filesystem: bool,
}

/// A name in the tree's one byte arena: a range, not an owned string.
#[derive(Clone, Copy)]
struct Name {
    off: u32,
    len: u32,
}

/// The walk listed this directory; one it only counted (a mount point under `-x`) is not set.
const ENTERED: u8 = 1;
/// Listing it yields at least one row that is not a directory, so printing must read it again.
const HAS_ROWS: u8 = 2;
/// Its ignore files contributed a layer, so printing must stack them again.
const HAS_RULES: u8 = 4;
/// It was read by the portable reader, which decides what its entries' on-disk size means.
const PLAIN: u8 = 8;
/// Its listing failed and was reported; the second read is not reported again.
const FAILED: u8 = 16;

/// What the walk keeps: one record per directory. Files and links are folded into their
/// directory's totals and the column widths as they go by, and read again when printed.
struct Dir {
    name: Name,
    total_disk: u64,
    total_apparent: u64,
    /// The first child directory and the next sibling, in the order the walk met them;
    /// 0 is "none", because the start point is record 0 and nothing's child or sibling.
    first_kid: u32,
    next: u32,
    parent: u32,
    flags: u8,
}

/// Every directory record and what names them, read-only once the walk is over.
#[derive(Default)]
struct Records {
    nodes: Vec<Dir>,
    names: Vec<u8>,
    /// The real names of the directories whose text is a lossy rendering, by record, in
    /// record order: the second pass opens a directory by the name the filesystem gave.
    raw: Vec<(u32, OsString)>,
}

impl Records {
    fn add(&mut self, text: &str, disk: u64, apparent: u64, parent: u32) -> u32 {
        let idx = self.nodes.len() as u32;
        let off = self.names.len() as u32;
        self.names.extend_from_slice(text.as_bytes());
        self.nodes.push(Dir {
            name: Name {
                off,
                len: text.len() as u32,
            },
            total_disk: disk,
            total_apparent: apparent,
            first_kid: 0,
            next: 0,
            parent,
            flags: 0,
        });
        idx
    }

    /// The text of a record's name. Names are interned from `to_string_lossy` output, so
    /// every range is valid UTF-8 by construction.
    fn text(&self, node: u32) -> &str {
        let n = self.nodes[node as usize].name;
        std::str::from_utf8(&self.names[n.off as usize..(n.off + n.len) as usize]).unwrap_or("")
    }

    /// The path of child `node` of `dir`, by the name the filesystem gave.
    fn path(&self, dir: &Path, node: u32) -> PathBuf {
        match self.raw.binary_search_by_key(&node, |r| r.0) {
            Ok(at) => dir.join(&self.raw[at].1),
            Err(_) => dir.join(self.text(node)),
        }
    }

    fn kids(&self, node: u32) -> Vec<u32> {
        let mut kids = Vec::new();
        let mut kid = self.nodes[node as usize].first_kid;
        while kid != 0 {
            kids.push(kid);
            kid = self.nodes[kid as usize].next;
        }
        kids
    }

    /// Whether printing `node` reads its directory again for the files and links in it.
    fn listed_again(&self, o: &Options, node: u32) -> bool {
        !o.dirs_only && self.nodes[node as usize].flags & HAS_ROWS != 0
    }

    /// Whether a directory has any row under it to print.
    fn descends(&self, o: &Options, node: u32) -> bool {
        self.nodes[node as usize].first_kid != 0 || self.listed_again(o, node)
    }
}

/// One printed row, alive only while its directory is being printed.
struct Row {
    name: String,
    target: Option<String>,
    disk: u64,
    apparent: u64,
    /// The directory record behind the row, or 0 for a file or a link.
    dir: u32,
    link: bool,
}

struct Tree<'a> {
    o: &'a Options,
    rules: IgnoreRules,
    root_dev: u64,
    errs: ErrorCounts,
    messages: Vec<String>,
    dirs: u64,
    files: u64,
    links: u64,
    skipped_mounts: u64,
    /// A directory the walk read could not be read again to print its rows.
    late_failure: bool,
    /// Column widths over exactly the rows the listing prints.
    wd: usize,
    wa: usize,
}

thread_local! {
    static READER: RefCell<DirReader> = RefCell::new(DirReader::new());
}

fn list_batched(dir: &Path, out: &mut Vec<Entry>, errs: &mut ErrorCounts) -> io::Result<()> {
    READER.with(|r| r.borrow_mut().read(dir, out, errs))
}

/// One directory the walk has still to read.
struct Job {
    dir: PathBuf,
    rel: String,
    depth: usize,
    node: u32,
    /// The rules of the directories above it.
    rules: Arc<IgnoreRules>,
}

/// What the walk's workers fill in, a directory at a time.
#[derive(Default)]
struct Walked {
    rec: Records,
    errs: ErrorCounts,
    messages: Vec<(u32, String)>,
    dirs: u64,
    files: u64,
    links: u64,
    skipped_mounts: u64,
    wd: usize,
    wa: usize,
}

struct Walk<'a> {
    o: &'a Options,
    root_dev: u64,
    /// The filesystem rejected the batched query, so the rest of the run uses the portable
    /// reader (the scan engine's rule).
    plain: AtomicBool,
    out: Mutex<Walked>,
}

impl Walk<'_> {
    /// Read one directory; true when the portable reader did it.
    fn read(
        &self,
        dir: &Path,
        out: &mut Vec<Entry>,
        errs: &mut ErrorCounts,
    ) -> (bool, io::Result<()>) {
        if !self.plain.load(Ordering::Relaxed) {
            match list_batched(dir, out, errs) {
                Err(e) if enumerate::is_unsupported(&e) => {
                    self.plain.store(true, Ordering::Relaxed);
                    out.clear();
                }
                r => return (false, r),
            }
        }
        (true, enumerate::read_plain(dir, out, errs))
    }

    /// List one directory and queue the ones under it while the level limit allows.
    /// Directories get a record; everything else is counted, summed into this directory's
    /// record and measured for the columns, and then forgotten.
    fn step(&self, job: &Job, push: &dyn Fn(Job)) {
        struct Kid {
            entry: Entry,
            rel: String,
            disk: u64,
            apparent: u64,
            enter: bool,
        }
        let (o, depth) = (self.o, job.depth + 1);
        let mut flags = ENTERED;
        let mut errs = ErrorCounts::default();
        let mut message = None;
        let mut ents = Vec::new();
        let (plain, read) = self.read(&job.dir, &mut ents, &mut errs);
        if let Err(e) = read {
            message = Some(e.to_string());
            flags |= FAILED;
        }
        if plain {
            flags |= PLAIN;
        }
        let mut rules = job.rules.clone();
        if !o.no_ignore {
            // The listing says which ignore files exist, so absent ones cost no probe.
            let has = |want: &str| {
                ents.iter()
                    .any(|e| listed_name(&e.name.to_string_lossy(), want))
            };
            if has(".gitignore") || has(".ignore") || has(".git") {
                let own = Arc::make_mut(&mut rules);
                let mark = own.push_dir_listed(&job.dir, &job.rel, &has);
                if own.mark() > mark {
                    flags |= HAS_RULES;
                }
            }
        }
        let dir_hit = rules.builtin_under(&job.rel);
        let (mut disk, mut apparent) = (0u64, 0u64);
        let (mut files, mut links, mut mounts) = (0u64, 0u64, 0u64);
        let (mut wd, mut wa) = (0, 0);
        let mut kids = Vec::new();
        for e in ents {
            let link = e.is_reparse();
            if !link && depth > o.level {
                continue;
            }
            let text = e.name.to_string_lossy();
            let rel = if job.rel.is_empty() {
                text.to_string()
            } else {
                format!("{}/{text}", job.rel)
            };
            if !allow(&rules, o, &rel, &text, e.is_dir(), dir_hit) {
                continue;
            }
            let (own_disk, own_apparent) = own_sizes(&e, plain);
            if !link && e.is_dir() {
                let enter = !(o.one_filesystem && enumerate::other_filesystem(&e, self.root_dev));
                mounts += u64::from(!enter);
                drop(text);
                kids.push(Kid {
                    entry: e,
                    rel,
                    disk: own_disk,
                    apparent: own_apparent,
                    enter,
                });
                continue;
            }
            links += u64::from(link);
            files += 1;
            flags |= HAS_ROWS;
            disk += own_disk;
            apparent += own_apparent;
            if !o.dirs_only {
                wd = wd.max(size_width(own_disk, o.human));
                wa = wa.max(size_width(own_apparent, o.human));
            }
        }
        let first = {
            let mut w = self.out.lock().unwrap_or_else(|e| e.into_inner());
            let w = &mut *w;
            w.errs.add(&errs);
            w.messages.extend(message.map(|m| (job.node, m)));
            w.dirs += kids.len() as u64;
            w.files += files;
            w.links += links;
            w.skipped_mounts += mounts;
            w.wd = w.wd.max(wd);
            w.wa = w.wa.max(wa);
            // One directory's children take consecutive records, in listing order.
            let first = w.rec.nodes.len() as u32;
            for k in &kids {
                let text = k.entry.name.to_string_lossy();
                let idx = w.rec.add(&text, k.disk, k.apparent, job.node);
                if idx > first {
                    w.rec.nodes[idx as usize - 1].next = idx;
                }
                if let Cow::Owned(_) = text {
                    w.rec.raw.push((idx, k.entry.name.clone()));
                }
            }
            let n = &mut w.rec.nodes[job.node as usize];
            n.total_disk += disk;
            n.total_apparent += apparent;
            n.flags = flags;
            if !kids.is_empty() {
                n.first_kid = first;
            }
            first
        };
        for (i, k) in kids.into_iter().enumerate() {
            if k.enter {
                push(Job {
                    dir: job.dir.join(&k.entry.name),
                    rel: k.rel,
                    depth,
                    node: first + i as u32,
                    rules: rules.clone(),
                });
            }
        }
    }
}

/// How many directories the print pass reads ahead of the row it is printing, and how many
/// entries those listings may hold between them before it stops reading further.
const AHEAD_DIRS: usize = 256;
const AHEAD_ENTRIES: usize = 64 * 1024;

struct Listing {
    ents: Vec<Entry>,
    errs: ErrorCounts,
    result: io::Result<()>,
}

fn list_again(rec: &Records, dir: &Path, node: u32) -> Listing {
    let (mut ents, mut errs) = (Vec::new(), ErrorCounts::default());
    let result = if rec.nodes[node as usize].flags & PLAIN != 0 {
        enumerate::read_plain(dir, &mut ents, &mut errs)
    } else {
        list_batched(dir, &mut ents, &mut errs)
    };
    Listing { ents, errs, result }
}

/// The print pass's read-ahead. The records already say which directories will be read and
/// in what order, so workers list them early and printing takes each when it gets there.
struct Ahead<'a> {
    o: &'a Options,
    rec: &'a Records,
    st: Mutex<AheadState>,
    /// A listing arrived (for the printer), or room was made (for the workers).
    arrived: Condvar,
    room: Condvar,
}

struct AheadState {
    /// Directories still to visit, the next one last: print order is depth first.
    stack: Vec<(u32, PathBuf)>,
    ready: HashMap<u32, Listing>,
    /// Handed to a worker or sitting in `ready`.
    out: usize,
    entries: usize,
    stop: bool,
}

impl<'a> Ahead<'a> {
    fn new(o: &'a Options, rec: &'a Records, root: &Path) -> Self {
        Ahead {
            o,
            rec,
            st: Mutex::new(AheadState {
                stack: vec![(0, root.to_path_buf())],
                ready: HashMap::new(),
                out: 0,
                entries: 0,
                stop: false,
            }),
            arrived: Condvar::new(),
            room: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, AheadState> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The next directory printing will read again, in the order it will ask.
    fn next(&self, st: &mut AheadState) -> Option<(u32, PathBuf)> {
        while let Some((node, dir)) = st.stack.pop() {
            let mut kids = self.rec.kids(node);
            kids.retain(|&k| self.rec.descends(self.o, k));
            kids.sort_by(|&a, &b| {
                let (x, y) = (&self.rec.nodes[a as usize], &self.rec.nodes[b as usize]);
                let by_name = || self.rec.text(a).cmp(self.rec.text(b));
                row_order(self.o, x.total_disk, y.total_disk, by_name)
            });
            for &k in kids.iter().rev() {
                st.stack.push((k, self.rec.path(&dir, k)));
            }
            if self.rec.listed_again(self.o, node) {
                return Some((node, dir));
            }
        }
        None
    }

    fn work(&self) {
        // Runs on every way out, a panic included: the printer then reads for itself.
        let _stop = StopOnDrop(self);
        let mut st = self.lock();
        loop {
            while !st.stop && (st.out >= AHEAD_DIRS || st.entries >= AHEAD_ENTRIES) {
                st = self.room.wait(st).unwrap_or_else(|e| e.into_inner());
            }
            if st.stop {
                return;
            }
            let Some((node, dir)) = self.next(&mut st) else {
                // Nothing left to hand out; the other workers finish what they hold.
                std::mem::forget(_stop);
                return;
            };
            st.out += 1;
            drop(st);
            let l = list_again(self.rec, &dir, node);
            st = self.lock();
            st.entries += l.ents.len();
            st.ready.insert(node, l);
            self.arrived.notify_one();
        }
    }

    /// The listing of `node`, waiting for the worker that has it.
    fn take(&self, node: u32, dir: &Path) -> Listing {
        let mut st = self.lock();
        loop {
            if let Some(l) = st.ready.remove(&node) {
                st.out -= 1;
                st.entries -= l.ents.len();
                drop(st);
                self.room.notify_all();
                return l;
            }
            if st.stop {
                drop(st);
                return list_again(self.rec, dir, node);
            }
            st = self.arrived.wait(st).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn stop(&self) {
        self.lock().stop = true;
        self.room.notify_all();
        self.arrived.notify_all();
    }
}

struct StopOnDrop<'a, 'b>(&'a Ahead<'b>);

impl Drop for StopOnDrop<'_, '_> {
    fn drop(&mut self) {
        self.0.stop();
    }
}

/// The order two rows of one directory print in.
fn row_order(
    o: &Options,
    a_disk: u64,
    b_disk: u64,
    by_name: impl Fn() -> std::cmp::Ordering,
) -> std::cmp::Ordering {
    if o.by_size {
        b_disk.cmp(&a_disk).then_with(by_name)
    } else {
        by_name()
    }
}

impl<'a> Tree<'a> {
    fn new(o: &'a Options, rules: IgnoreRules) -> Self {
        Tree {
            o,
            rules,
            root_dev: 0,
            errs: ErrorCounts::default(),
            messages: Vec::new(),
            dirs: 0,
            files: 0,
            links: 0,
            skipped_mounts: 0,
            late_failure: false,
            wd: 1,
            wa: 1,
        }
    }

    /// The first pass: read every directory under `path`, whose own record is already in
    /// `rec`, then roll the totals up and measure the directories' rows.
    fn walk(&mut self, path: &Path, rec: Records) -> Records {
        let walk = Walk {
            o: self.o,
            root_dev: self.root_dev,
            plain: AtomicBool::new(false),
            out: Mutex::new(Walked {
                rec,
                ..Default::default()
            }),
        };
        let root = Job {
            dir: path.to_path_buf(),
            rel: String::new(),
            depth: 0,
            node: 0,
            rules: Arc::new(self.rules.clone()),
        };
        par_for_each(vec![root], default_walk_threads(), |j, push| {
            walk.step(j, push)
        });
        let w = walk.out.into_inner().unwrap_or_else(|e| e.into_inner());
        let mut rec = w.rec;
        self.errs.add(&w.errs);
        self.dirs += w.dirs;
        self.files += w.files;
        self.links += w.links;
        self.skipped_mounts += w.skipped_mounts;
        self.wd = self.wd.max(w.wd);
        self.wa = self.wa.max(w.wa);
        // A child's record always follows its parent's, so one backwards pass sums subtrees.
        for i in (1..rec.nodes.len()).rev() {
            let n = &rec.nodes[i];
            let (d, a, parent) = (n.total_disk, n.total_apparent, n.parent as usize);
            self.measure(d, a);
            rec.nodes[parent].total_disk += d;
            rec.nodes[parent].total_apparent += a;
        }
        rec.raw.sort_unstable_by_key(|r| r.0);
        self.messages = in_walk_order(&rec, w.messages);
        rec
    }

    /// A row the listing prints: widen the columns to hold it.
    fn measure(&mut self, disk: u64, apparent: u64) {
        self.wd = self.wd.max(size_width(disk, self.o.human));
        self.wa = self.wa.max(size_width(apparent, self.o.human));
    }

    /// The rows under record `node`, in print order: its child directories from their
    /// records, and — unless only directories are printed — its files and links from a
    /// second listing of `dir`, filtered exactly as the walk filtered them.
    fn rows(
        &mut self,
        rec: &Records,
        ahead: &Ahead,
        dir: &Path,
        rel: &str,
        depth: usize,
        node: u32,
    ) -> Vec<Row> {
        let mut rows = Vec::new();
        for kid in rec.kids(node) {
            let n = &rec.nodes[kid as usize];
            rows.push(Row {
                name: rec.text(kid).to_string(),
                target: None,
                disk: n.total_disk,
                apparent: n.total_apparent,
                dir: kid,
                link: false,
            });
        }
        if rec.listed_again(self.o, node) {
            let flags = rec.nodes[node as usize].flags;
            let plain = flags & PLAIN != 0;
            let l = ahead.take(node, dir);
            self.errs.add(&l.errs);
            if let Err(e) = l.result {
                if flags & FAILED == 0 {
                    eprintln!("dusage tree: {e}");
                    self.late_failure = true;
                }
            }
            let dir_hit = self.rules.builtin_under(rel);
            for e in l.ents {
                let link = e.is_reparse();
                if !link && (e.is_dir() || depth + 1 > self.o.level) {
                    continue;
                }
                let text = e.name.to_string_lossy();
                let child_rel = if rel.is_empty() {
                    text.to_string()
                } else {
                    format!("{rel}/{text}")
                };
                if !allow(&self.rules, self.o, &child_rel, &text, e.is_dir(), dir_hit) {
                    continue;
                }
                let (disk, apparent) = own_sizes(&e, plain);
                let target = if link {
                    fs::read_link(dir.join(&e.name))
                        .ok()
                        .map(|t| t.to_string_lossy().into_owned())
                } else {
                    None
                };
                rows.push(Row {
                    name: text.into_owned(),
                    target,
                    disk,
                    apparent,
                    dir: 0,
                    link,
                });
            }
        }
        rows.sort_by(|a, b| row_order(self.o, a.disk, b.disk, || a.name.cmp(&b.name)));
        rows
    }

    /// The second pass: print everything under the start point, with workers reading the
    /// directories it is about to reach.
    fn print_all(&mut self, rec: &Records, path: &Path, out: &mut dyn Write) -> io::Result<()> {
        let o = self.o;
        let again = (0..rec.nodes.len() as u32)
            .filter(|&n| rec.listed_again(o, n))
            .take(default_walk_threads())
            .count();
        let ahead = Ahead::new(o, rec, path);
        std::thread::scope(|s| {
            let _stop = StopOnDrop(&ahead);
            if again > 1 {
                for _ in 0..again {
                    s.spawn(|| ahead.work());
                }
            } else {
                ahead.stop();
            }
            self.print(rec, &ahead, path, "", 0, 0, &mut String::new(), out)
        })
    }

    /// Print everything under record `node`, one directory's rows in memory at a time per
    /// level of depth. `prefix` is the text listing's indentation and is unused by the JSON
    /// one.
    #[allow(clippy::too_many_arguments)]
    fn print(
        &mut self,
        rec: &Records,
        ahead: &Ahead,
        dir: &Path,
        rel: &str,
        depth: usize,
        node: u32,
        prefix: &mut String,
        out: &mut dyn Write,
    ) -> io::Result<()> {
        let flags = rec.nodes[node as usize].flags;
        let mark = if flags & HAS_RULES != 0 {
            self.rules.push_dir(dir, rel)
        } else {
            self.rules.mark()
        };
        let rows = self.rows(rec, ahead, dir, rel, depth, node);
        let base = prefix.len();
        let mut line = Vec::new();
        for (i, row) in rows.iter().enumerate() {
            let child_rel = if rel.is_empty() {
                row.name.clone()
            } else {
                format!("{rel}/{}", row.name)
            };
            let last = i + 1 == rows.len();
            line.clear();
            if self.o.json {
                write!(line, ",{{\"depth\":{},\"name\":", depth + 1).ok();
                push_json_str(&row.name, &mut line);
                line.extend_from_slice(b",\"rel\":");
                push_json_str(&child_rel, &mut line);
                write!(
                    line,
                    ",\"is_dir\":{},\"is_link\":{}",
                    row.dir != 0,
                    row.link
                )
                .ok();
                if let Some(t) = &row.target {
                    line.extend_from_slice(b",\"target\":");
                    push_json_str(t, &mut line);
                }
                write!(
                    line,
                    ",\"on_disk\":{},\"apparent\":{}}}",
                    row.disk, row.apparent
                )
                .ok();
            } else {
                let disk = size_text(row.disk, self.o.human);
                let apparent = size_text(row.apparent, self.o.human);
                let (wd, wa) = (self.wd, self.wa);
                let branch = if last { "└── " } else { "├── " };
                write!(
                    line,
                    "{prefix}{branch}[ {disk:>wd$} {apparent:>wa$}]  {}",
                    row.name
                )
                .ok();
                if let Some(t) = &row.target {
                    write!(line, " -> {t}").ok();
                }
                line.push(b'\n');
            }
            out.write_all(&line)?;
            let kid = row.dir;
            if kid == 0 || !rec.descends(self.o, kid) {
                continue;
            }
            let path = rec.path(dir, kid);
            prefix.push_str(if last { "    " } else { "│   " });
            self.print(rec, ahead, &path, &child_rel, depth + 1, kid, prefix, out)?;
            prefix.truncate(base);
        }
        self.rules.pop_to(mark);
        Ok(())
    }
}

/// Failures in the order a depth-first walk meets them, whichever worker met them first.
fn in_walk_order(rec: &Records, messages: Vec<(u32, String)>) -> Vec<String> {
    if messages.is_empty() {
        return Vec::new();
    }
    let mut by_node: HashMap<u32, String> = messages.into_iter().collect();
    let mut sorted = Vec::with_capacity(by_node.len());
    let mut stack = vec![0u32];
    while let Some(node) = stack.pop() {
        sorted.extend(by_node.remove(&node));
        stack.extend(rec.kids(node).iter().rev());
    }
    sorted
}

/// Whether the walk may report one entry: the hidden rule, then the ignore layers, then the
/// `-g` globs. The same three steps, in the same order, as the `find` walk.
fn allow(
    rules: &IgnoreRules,
    o: &Options,
    rel: &str,
    name: &str,
    is_dir: bool,
    dir_hit: bool,
) -> bool {
    if !o.all && name.starts_with('.') {
        // A positive glob re-includes a dotfile it names; a dot directory still needs -a, so
        // the walk never wanders into `.git`.
        if is_dir || !rules.glob_named(rel) {
            return false;
        }
    }
    let globs_win = rules.whitelisted() || o.no_ignore;
    if !globs_win && rules.is_ignored_under(dir_hit, name, rel, is_dir) {
        return false;
    }
    rules.glob_allows(rel, is_dir)
}

/// An entry's own two sizes: the bytes it occupies and the bytes it claims. A backend that
/// cannot report allocations (`readdir` on Windows) charges apparent bytes instead, the way
/// `du` does there; a reported 0 — a hole, an empty file — stays 0.
fn own_sizes(e: &Entry, plain: bool) -> (u64, u64) {
    let disk = if allocs_known(plain) { e.alloc } else { e.size };
    // A directory contributes no apparent bytes of its own: GNU's rule for `-b`.
    let apparent = if e.is_dir() { 0 } else { e.size };
    (disk, apparent)
}

/// Whether this backend reports allocated sizes at all. The portable `readdir` reader does
/// not on Windows; on Linux every backend reads `st_blocks`.
fn allocs_known(plain: bool) -> bool {
    !plain || cfg!(target_os = "linux")
}

fn parse_level(s: &str) -> Result<usize, Fail> {
    s.trim()
        .parse::<usize>()
        .map_err(|_| Fail(2, format!("--level {s:?} is not a whole number")))
}

fn options(a: &Args) -> Result<Options, Fail> {
    let by_size = match a.value("--sort").unwrap_or("name") {
        "name" => false,
        "size" => true,
        other => {
            return Err(Fail(
                2,
                format!("--sort {other:?} is not one of: name, size"),
            ))
        }
    };
    let human = if a.flag("-h") || a.flag("--human-readable") {
        Some(1024u64)
    } else if a.flag("--si") {
        Some(1000u64)
    } else {
        None
    };
    let mut globs: Vec<String> = a.values("--glob").to_vec();
    globs.extend(a.values("-g").iter().cloned());
    Ok(Options {
        all: a.flag("-a") || a.flag("--all"),
        dirs_only: a.flag("-d") || a.flag("--dirs-only"),
        level: match a.value("--level").or(a.value("-L")) {
            Some(v) => parse_level(v)?,
            None => usize::MAX,
        },
        human,
        by_size,
        json: a.flag("--json"),
        no_ignore: a.flag("--no-ignore"),
        globs,
        one_filesystem: a.flag("-x") || a.flag("--one-file-system"),
    })
}

/// The rules one start point begins with: the shared layers plus its ancestors' ignore
/// files, exactly as `find` builds them.
fn root_rules(o: &Options, root: &Path) -> Result<IgnoreRules, Fail> {
    let mut rules = IgnoreRules::new(!o.no_ignore);
    if !o.no_ignore {
        rules.push_global();
        rules.push_ancestors(root);
    }
    rules
        .add_globs(&o.globs)
        .map_err(|e| Fail(2, format!("--glob: {e}")))?;
    Ok(rules)
}

/// One JSON string, quotes included: `report::json_escape` writes the contents only.
fn push_json_str(v: &str, out: &mut Vec<u8>) {
    let mut buf = String::with_capacity(v.len() + 2);
    buf.push('"');
    crate::report::json_escape(v, &mut buf);
    buf.push('"');
    out.extend_from_slice(buf.as_bytes());
}

/// The printed width of a size, without building the text for a plain byte count.
fn size_width(v: u64, human: Option<u64>) -> usize {
    match human {
        Some(base) => human_bytes(v, base).len(),
        None => v.checked_ilog10().map_or(1, |d| d as usize + 1),
    }
}

fn size_text(v: u64, human: Option<u64>) -> String {
    match human {
        Some(base) => human_bytes(v, base),
        None => v.to_string(),
    }
}

/// Powers of `base`, rounded up at the printed precision the way `du -h` prints: `4.0K`,
/// `13K`, `4.1k` for `--si`. The same rule as du's private `human`, kept next to the command
/// that prints it for the same reason du keeps its copy there.
fn human_bytes(bytes: u64, base: u64) -> String {
    const BIN: [&str; 7] = ["", "K", "M", "G", "T", "P", "E"];
    const SI: [&str; 7] = ["", "k", "M", "G", "T", "P", "E"];
    let units = if base == 1000 { SI } else { BIN };
    if bytes < base {
        return bytes.to_string();
    }
    let mut idx = 0;
    let mut v = bytes as f64;
    while v >= base as f64 && idx < units.len() - 1 {
        v /= base as f64;
        idx += 1;
    }
    let mut left = if v < 10.0 {
        (v * 10.0).ceil() / 10.0
    } else {
        v.ceil()
    };
    if left >= base as f64 && idx < units.len() - 1 {
        left /= base as f64;
        idx += 1;
    }
    if left < 10.0 {
        format!("{left:.1}{}", units[idx])
    } else {
        format!("{left:.0}{}", units[idx])
    }
}

/// Allocated bytes of a path whose metadata is already in hand: `st_blocks * 512` on Linux
/// and macOS. Windows' `std` metadata carries the EndOfFile size and not AllocationSize, so a
/// start point's own blocks are `None` there and count 0 — the limitation `du` documents too.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn path_alloc(md: &fs::Metadata) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    Some(md.blocks() * 512)
}

#[cfg(windows)]
fn path_alloc(_md: &fs::Metadata) -> Option<u64> {
    None
}

/// The exit status of the whole command, and the stream every start point writes to.
struct Run {
    failed: bool,
}

impl Run {
    fn one(&mut self, spec: &str, o: &Options, out: &mut dyn Write) -> io::Result<()> {
        let path = Path::new(spec);
        let md = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("dusage tree: cannot access '{spec}': {e}");
                self.failed = true;
                return Ok(());
            }
        };
        if let Err(e) = enumerate::refuse_reparse_root(path) {
            eprintln!("dusage tree: {e}");
            self.failed = true;
            return Ok(());
        }
        let rules = match root_rules(o, path) {
            Ok(r) => r,
            Err(f) => {
                eprintln!("dusage tree: {}", f.1);
                self.failed = true;
                return Ok(());
            }
        };
        let mut tree = Tree::new(o, rules);
        if o.one_filesystem {
            tree.root_dev = enumerate::dev_of(path).unwrap_or(0);
        }
        let root_dir = md.is_dir();
        let own_disk = path_alloc(&md).unwrap_or(0);
        let own_apparent = if root_dir { 0 } else { md.len() };
        let mut rec = Records::default();
        rec.add(spec, own_disk, own_apparent, 0);
        if root_dir && o.level > 0 {
            rec = tree.walk(path, rec);
        }
        for m in &tree.messages {
            eprintln!("dusage tree: {m}");
        }
        if !root_dir {
            tree.files = 1;
        }
        let rendered = if o.level == 0 && root_dir {
            Ok(())
        } else if o.json {
            json_render(&mut tree, &rec, path, root_dir, out)
        } else {
            text_render(&mut tree, &rec, path, out)
        };
        if tree.errs.total() > 0 || tree.late_failure {
            self.failed = true;
        }
        rendered
    }
}

fn text_render(
    tree: &mut Tree<'_>,
    rec: &Records,
    path: &Path,
    out: &mut dyn Write,
) -> io::Result<()> {
    let o = tree.o;
    let disk = size_text(rec.nodes[0].total_disk, o.human);
    let apparent = size_text(rec.nodes[0].total_apparent, o.human);
    let line = format!("[ {disk} {apparent}]  {}", rec.text(0));
    writeln!(out, "{line}")?;
    tree.print_all(rec, path, out)?;
    let counts = if o.dirs_only {
        format!("{} directories", tree.dirs)
    } else {
        format!("{} directories, {} files", tree.dirs, tree.files)
    };
    let footer = format!(
        "\n{counts} ({disk} on disk, {apparent} apparent{})\n",
        if tree.skipped_mounts > 0 {
            format!(", {} mount points not entered", tree.skipped_mounts)
        } else {
            String::new()
        }
    );
    out.write_all(footer.as_bytes())
}

fn json_render(
    tree: &mut Tree<'_>,
    rec: &Records,
    path: &Path,
    root_dir: bool,
    out: &mut dyn Write,
) -> io::Result<()> {
    let (total_disk, total_apparent) = (rec.nodes[0].total_disk, rec.nodes[0].total_apparent);
    let name = quote(rec.text(0));
    write!(
        out,
        "{{\"root\":{name},\"entries\":[{{\"depth\":0,\"name\":{name},\"rel\":\"\",\
             \"is_dir\":{root_dir},\"is_link\":false,\"on_disk\":{total_disk},\
             \"apparent\":{total_apparent}}}"
    )?;
    tree.print_all(rec, path, out)?;
    writeln!(
        out,
        "],\"dirs\":{},\"files\":{},\"links\":{},\"on_disk\":{total_disk},\
             \"apparent\":{total_apparent},\"skipped_mounts\":{}}}",
        tree.dirs, tree.files, tree.links, tree.skipped_mounts
    )
}

fn quote(v: &str) -> String {
    let mut s = Vec::new();
    push_json_str(v, &mut s);
    String::from_utf8(s).unwrap_or_default()
}

pub fn run(raw: Vec<String>) -> Result<(), Fail> {
    let a = Args::parse(raw, VALUE_FLAGS, BOOL_FLAGS)?;
    if a.flag("--help") {
        print!("{TREE_HELP}");
        return Ok(());
    }
    if a.flag("-V") || a.flag("--version") {
        println!("dusage {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    let o = options(&a)?;
    let roots: Vec<String> = if a.positionals().is_empty() {
        vec![".".to_string()]
    } else {
        a.positionals().to_vec()
    };
    let mut run = Run { failed: false };
    let stdout = io::stdout();
    let mut out = BufWriter::new(stdout.lock());
    for spec in &roots {
        run.one(spec, &o, &mut out).map_err(Fail::output)?;
    }
    out.flush().map_err(Fail::output)?;
    if run.failed {
        return Err(Fail(1, String::new()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_units_follow_du() {
        assert_eq!(human_bytes(4096, 1024), "4.0K");
        assert_eq!(human_bytes(13000, 1024), "13K");
        assert_eq!(human_bytes(7095, 1024), "7.0K");
        assert_eq!(human_bytes(4100, 1000), "4.1k");
        assert_eq!(human_bytes(0, 1024), "0");
        assert_eq!(human_bytes(1048575, 1024), "1.0M");
    }

    #[test]
    fn flags_parse_and_misuse_is_exit_2() {
        let a = Args::parse(
            vec!["--level".into(), "2".into(), "--sort".into(), "size".into()],
            VALUE_FLAGS,
            BOOL_FLAGS,
        )
        .unwrap();
        let o = options(&a).unwrap();
        assert_eq!(o.level, 2);
        assert!(o.by_size);
        let bad = Args::parse(
            vec!["--sort".into(), "mtime".into()],
            VALUE_FLAGS,
            BOOL_FLAGS,
        )
        .unwrap();
        assert_eq!(options(&bad).err().map(|f| f.0), Some(2));
    }

    #[test]
    fn failures_are_reported_in_depth_first_order() {
        // 0 -> (1 -> 3, 2 -> 4), recorded the way parallel workers might finish.
        let mut rec = Records::default();
        for parent in [0, 0, 0, 1, 2] {
            rec.add("n", 0, 0, parent);
        }
        rec.nodes[0].first_kid = 1;
        rec.nodes[1].next = 2;
        rec.nodes[1].first_kid = 3;
        rec.nodes[2].first_kid = 4;
        let found = [4, 2, 3, 1].map(|n| (n, n.to_string())).to_vec();
        assert_eq!(in_walk_order(&rec, found), ["1", "3", "2", "4"]);
    }

    #[test]
    fn json_strings_are_quoted_and_escaped() {
        assert_eq!(quote("plain"), "\"plain\"");
        assert_eq!(quote("a\"b"), "\"a\\\"b\"");
    }
}
