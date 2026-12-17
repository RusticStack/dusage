//! Turns `$MFT` records into the totals a directory walk would have produced.
//!
//! The table lists files in no useful order and names each one's parent by record number, so
//! the tree is resolved upwards: workers keep one entry per directory and one running total
//! per stretch of files that share a parent, and a single pass then finds which top-level
//! entry every directory belongs to. A file's name is decoded only when something prints it.

use super::{count_file, key, trim_big, Dedup, FileInfo, ScanOptions, Scanned, TopData};
use crate::model::{Source, Totals};
use crate::win::mft::Record;
use std::collections::HashSet;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

pub(super) const INDEX_MASK: u64 = 0xFFFF_FFFF_FFFF;

/// Not in a table: no such directory record, or no way up to the scan root.
const NONE: u32 = u32::MAX;

struct DirRec {
    index: u64,
    parent: u64,
    reparse: bool,
    name: OsString,
}

/// A file that is more than a number: it has a row of its own, is big enough to report, is
/// grouped by extension, or must be looked up as a hardlink.
struct Named {
    index: u64,
    link: u32,
    parent: u64,
    /// Empty when only the hardlink identity matters.
    name: OsString,
    size: u64,
    alloc: u64,
    linked: bool,
}

/// What one worker keeps of the records it parsed.
#[derive(Default)]
pub(super) struct Part {
    dirs: Vec<DirRec>,
    /// Totals of files by parent. Neighbouring records tend to share one, so a run of them
    /// is one element; a parent may still appear many times.
    runs: Vec<(u64, Totals)>,
    named: Vec<Named>,
    pub(super) approx: u64,
}

impl Part {
    /// Fold one record in: every link of a file counts under the directory naming it, the
    /// way a directory walk meets it.
    pub(super) fn add(&mut self, o: &ScanOptions, root: u64, r: &Record<'_>) {
        self.approx += u64::from(r.approx);
        let index = r.index & INDEX_MASK;
        let linked = r.links.len() > 1;
        for (i, l) in r.links.iter().enumerate() {
            let parent = l.parent & INDEX_MASK;
            if parent == index {
                continue; // the volume's root record is its own parent
            }
            if r.is_dir {
                self.dirs.push(DirRec {
                    index,
                    parent,
                    reparse: r.reparse,
                    name: l.name(),
                });
                continue;
            }
            let shown = parent == root || r.size >= o.min_big || o.by_ext;
            if shown || (o.dedup_hardlinks && linked) {
                self.named.push(Named {
                    index,
                    link: i as u32,
                    parent,
                    name: if shown { l.name() } else { OsString::new() },
                    size: r.size,
                    alloc: r.alloc,
                    linked,
                });
                continue;
            }
            let one = Totals {
                bytes: r.size,
                alloc: r.alloc,
                files: 1,
                dirs: 0,
            };
            match self.runs.last_mut() {
                Some((p, t)) if *p == parent => t.add(&one),
                _ => self.runs.push((parent, one)),
            }
        }
    }
}

/// The directories of the volume, found by record number.
struct Dirs {
    recs: Vec<DirRec>,
    /// Position in `recs` by record number.
    slot: Vec<u32>,
    /// The top-level entry each of `recs` lies under, or `NONE`.
    top: Vec<u32>,
}

impl Dirs {
    fn slot(&self, index: u64) -> Option<usize> {
        let s = *self.slot.get(usize::try_from(index).ok()?)?;
        (s != NONE).then_some(s as usize)
    }

    /// The top-level entry directory `index` lies under, `None` when it is not below the
    /// scan root or a reparse point is in between.
    fn top(&self, index: u64) -> Option<usize> {
        let t = self.top[self.slot(index)?];
        (t != NONE).then_some(t as usize)
    }

    /// The path of directory `index`, which lies under `root`.
    fn path(&self, root: &Path, root_index: u64, mut index: u64) -> PathBuf {
        let mut names = Vec::new();
        while index != root_index {
            let Some(s) = self.slot(index) else { break };
            names.push(&self.recs[s].name);
            index = self.recs[s].parent;
        }
        let mut p = root.to_path_buf();
        p.extend(names.into_iter().rev());
        p
    }
}

/// Number the top-level directories, then give every other directory its parent's number.
fn resolve(recs: Vec<DirRec>, root: u64, tops: &mut Vec<TopData>) -> Dirs {
    const UNKNOWN: u32 = u32::MAX - 1;
    let len = recs.iter().map(|d| d.index + 1).max().unwrap_or(0);
    let mut d = Dirs {
        slot: vec![NONE; len as usize],
        top: vec![UNKNOWN; recs.len()],
        recs,
    };
    for (i, r) in d.recs.iter().enumerate() {
        d.slot[r.index as usize] = i as u32;
        if r.reparse {
            d.top[i] = NONE; // nothing below a link is counted
        } else if r.parent == root {
            d.top[i] = tops.len() as u32;
            tops.push(TopData {
                name: r.name.clone(),
                is_dir: true,
                ..Default::default()
            });
        }
    }
    let mut chain = Vec::new();
    for i in 0..d.recs.len() {
        let mut at = i;
        let found = loop {
            if d.top[at] != UNKNOWN {
                break d.top[at];
            }
            // Visited once: a loop of parents runs into this and belongs nowhere.
            d.top[at] = NONE;
            chain.push(at);
            match d.slot(d.recs[at].parent) {
                Some(up) => at = up,
                None => break NONE,
            }
        };
        for at in chain.drain(..) {
            d.top[at] = found;
        }
    }
    d
}

/// Join the workers' parts into the same per-top totals `walk` builds.
pub(super) fn tally(o: &ScanOptions, root: u64, parts: Vec<Part>) -> Scanned {
    let mut tops = vec![TopData::default()];
    let (mut recs, mut runs, mut named) = (Vec::new(), Vec::new(), Vec::new());
    for p in parts {
        recs.extend(p.dirs);
        runs.push(p.runs);
        named.extend(p.named);
    }
    let dirs = resolve(recs, root, &mut tops);
    for (r, &top) in dirs.recs.iter().zip(&dirs.top) {
        if r.reparse {
            if r.parent == root || dirs.top(r.parent).is_some() {
                tops[0].skipped += 1;
            }
        } else if top != NONE {
            tops[top as usize].totals.dirs += 1;
        }
    }
    for (parent, t) in runs.into_iter().flatten() {
        if let Some(top) = dirs.top(parent) {
            tops[top].totals.add(&t);
        }
    }
    let dedup = o.dedup_hardlinks.then(Dedup::new);
    if dedup.is_some() {
        // Which name of a hardlinked file is counted must not depend on the workers.
        named.sort_unstable_by_key(|n: &Named| (n.index, n.link));
    }
    for n in &named {
        let top = if n.parent == root {
            tops.push(TopData {
                name: n.name.clone(),
                ..Default::default()
            });
            tops.len() - 1
        } else if let Some(top) = dirs.top(n.parent) {
            top
        } else {
            continue;
        };
        // Only a reported file needs the directory it is in.
        let dir = if n.size >= o.min_big {
            dirs.path(&o.root, root, n.parent)
        } else {
            PathBuf::new()
        };
        let info = FileInfo {
            name: &n.name,
            size: n.size,
            alloc: n.alloc,
            id: if n.linked { n.index as u128 + 1 } else { 0 },
            plain: false,
        };
        count_file(o, dedup.as_ref(), &mut tops[top], &dir, &info);
        if tops[top].big.len() > o.top_n * 2 + 64 {
            trim_big(&mut tops[top].big, o.top_n);
        }
    }
    let listed: HashSet<String> = tops[1..].iter().map(|t| key(&t.name)).collect();
    Scanned {
        tops,
        src: Source::Mft,
        listed,
    }
}

#[cfg(test)]
mod tests {
    use super::super::{assemble, Dedup};
    use super::*;
    use crate::model::ScanResult;
    use crate::win::mft::Link;
    use std::ffi::OsStr;
    use std::time::Duration;

    #[derive(Clone)]
    struct Rec {
        index: u64,
        is_dir: bool,
        reparse: bool,
        size: u64,
        links: Vec<(u64, String)>,
    }

    /// The straightforward version: one list of links sorted by parent, walked down from the
    /// root with every name and path built.
    fn reference(o: &ScanOptions, root: u64, recs: &[Rec]) -> Scanned {
        let mut links: Vec<(u64, &str, &Rec)> = recs
            .iter()
            .flat_map(|r| r.links.iter().map(move |(p, n)| (*p, n.as_str(), r)))
            .collect();
        links.sort_by_key(|l| l.0);
        let children = |r: u64| {
            let lo = links.partition_point(|l| l.0 < r);
            let hi = links.partition_point(|l| l.0 <= r);
            &links[lo..hi]
        };
        let dedup = o.dedup_hardlinks.then(Dedup::new);
        let mut tops = vec![TopData::default()];
        let mut listed = HashSet::new();
        let mut stack = vec![(root, o.root.clone(), None::<usize>)];
        while let Some((r, dir, top)) = stack.pop() {
            if let Some(t) = top {
                tops[t].totals.dirs += 1;
            }
            for &(parent, name, e) in children(r) {
                if e.index == parent {
                    continue;
                }
                if e.is_dir && e.reparse {
                    tops[0].skipped += 1;
                    continue;
                }
                let t = top.unwrap_or(tops.len());
                if top.is_none() {
                    listed.insert(key(OsStr::new(name)));
                    tops.push(TopData {
                        name: name.into(),
                        is_dir: e.is_dir,
                        ..Default::default()
                    });
                }
                if e.is_dir {
                    stack.push((e.index, dir.join(name), Some(t)));
                } else {
                    let info = FileInfo {
                        name: OsStr::new(name),
                        size: e.size,
                        alloc: e.size / 2,
                        id: if e.links.len() > 1 {
                            e.index as u128 + 1
                        } else {
                            0
                        },
                        plain: false,
                    };
                    count_file(o, dedup.as_ref(), &mut tops[t], &dir, &info);
                }
            }
        }
        Scanned {
            tops,
            src: Source::Mft,
            listed,
        }
    }

    fn fold(o: &ScanOptions, root: u64, recs: &[Rec], workers: usize) -> Scanned {
        let mut parts: Vec<Part> = (0..workers).map(|_| Part::default()).collect();
        for (i, r) in recs.iter().enumerate() {
            let names: Vec<Vec<u8>> = r
                .links
                .iter()
                .map(|(_, n)| n.encode_utf16().flat_map(u16::to_le_bytes).collect())
                .collect();
            let links = r.links.iter().zip(&names);
            parts[i / 5 % workers].add(
                o,
                root,
                &Record {
                    index: r.index,
                    seq: 1,
                    is_dir: r.is_dir,
                    size: r.size,
                    alloc: r.size / 2,
                    reparse: r.reparse,
                    reparse_tag: 0,
                    modified: 0,
                    resident: false,
                    approx: false,
                    links: links
                        .map(|((p, _), utf16)| Link {
                            parent: p | 7 << 48,
                            utf16,
                        })
                        .collect(),
                },
            );
        }
        tally(o, root, parts)
    }

    fn shown(o: &ScanOptions, s: &Scanned) -> ScanResult {
        assemble(o, &s.tops, s.src, Duration::ZERO)
    }

    /// A volume with everything the table can hold: files and directories whose parents are
    /// missing, are files, or form a loop; links; hardlinks in one and in several places.
    fn volume(seed: u64) -> Vec<Rec> {
        let mut x = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
        let mut rnd = move |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 11) % n
        };
        let count = 40 + rnd(400);
        let mut recs = vec![Rec {
            index: 5,
            is_dir: true,
            reparse: false,
            size: 0,
            links: vec![(5, ".".into())],
        }];
        for index in 6..6 + count {
            let is_dir = rnd(3) == 0;
            let near = |r: u64| if r < 2 { 5 } else { 5 + r };
            let links = if !is_dir && rnd(3) == 0 {
                1 + rnd(3)
            } else {
                1
            };
            recs.push(Rec {
                index,
                is_dir,
                reparse: rnd(12) == 0,
                size: rnd(2000),
                links: (0..links)
                    .map(|l| {
                        let reach = if rnd(5) == 0 { count + 20 } else { 12 };
                        let parent = near(rnd(reach));
                        (
                            parent,
                            format!("n{index}_{l}.{}", ["Txt", "é", "bin"][l as usize]),
                        )
                    })
                    .filter(|(p, _)| *p != index)
                    .collect(),
            });
        }
        recs.retain(|r| !r.links.is_empty());
        recs
    }

    #[test]
    fn tally_matches_a_walk_down_the_tree() {
        let mut seen = (0, 0);
        for seed in 1..=200 {
            let recs = volume(seed);
            // A directory one can scan has a way up to the volume's root; one in a loop does not.
            let parent = |i: u64| recs.iter().find(|r| r.index == i).map(|r| r.links[0].0);
            let rooted = |i: u64| {
                let up = std::iter::successors(Some(i), |&i| parent(i));
                up.take(recs.len() + 1).any(|i| i == 5)
            };
            let sub = recs
                .iter()
                .find(|r| r.is_dir && !r.reparse && r.index > 5 && rooted(r.index));
            for root in [5, sub.map_or(5, |r| r.index)] {
                for (by_ext, dedup) in [(false, false), (true, false), (false, true)] {
                    let o = ScanOptions {
                        min_big: 1500,
                        top_n: 10_000,
                        by_ext,
                        dedup_hardlinks: dedup,
                        ..ScanOptions::new(r"X:\root")
                    };
                    let want = reference(&o, root, &recs);
                    let got = fold(&o, root, &recs, 1 + seed as usize % 4);
                    assert_eq!(got.listed, want.listed, "seed {seed}");
                    let (mut g, mut w) = (shown(&o, &got), shown(&o, &want));
                    seen = (seen.0 + w.total.files, seen.1 + w.hardlink_dupes);
                    if dedup {
                        // Which name of a file counts is arbitrary; what it adds up to is not.
                        for r in [&mut g, &mut w] {
                            r.tops.clear();
                            r.big_files.iter_mut().for_each(|b| b.path.clear());
                        }
                    }
                    assert_eq!(
                        format!("{g:?}"),
                        format!("{w:?}"),
                        "seed {seed} root {root}"
                    );
                }
            }
        }
        assert!(seen.0 > 10_000 && seen.1 > 100, "{seen:?}");
    }

    #[test]
    fn an_empty_table_has_no_tops() {
        let o = ScanOptions::new(r"X:\");
        let s = tally(&o, 5, vec![Part::default()]);
        assert_eq!((s.tops.len(), s.listed.len()), (1, 0));
    }
}
