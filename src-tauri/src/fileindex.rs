//! In-memory file-name index.
//!
//! Every file/folder is a fixed-size [`Node`] that points at its parent; names live in two
//! contiguous string arenas (original and case-folded), so a million entries cost roughly
//! 80 MB and a substring scan over all of them takes a few milliseconds with rayon.

use crate::query::Query;
use crate::util::{fold, is_sep, join_path, rel_start, time_secs, SEP};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

pub const NONE: u32 = u32::MAX;
pub const F_DIR: u8 = 1;
pub const F_DELETED: u8 = 2;
pub const F_LINK: u8 = 4;
pub const F_ROOT: u8 = 8;

const MAGIC: &[u8; 8] = b"OMFIDX01";
const NODE_BYTES: usize = 4 + 4 + 4 + 2 + 2 + 1 + 8 + 8;
const MAX_NAME: usize = 60_000;

#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub parent: u32,
    name_off: u32,
    lower_off: u32,
    name_len: u16,
    lower_len: u16,
    pub flags: u8,
    pub size: u64,
    pub mtime: i64,
}

/// Result of walking a directory tree, before it is flattened into the index.
#[derive(Debug, Default)]
pub struct ScanNode {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    /// Cloud placeholder (OneDrive "online-only"): reading it would trigger a download.
    pub cloud: bool,
    pub size: u64,
    pub mtime: i64,
    pub children: Vec<ScanNode>,
}

/// Exclusion rules + progress/cancel state shared by all scanning threads.
pub struct ScanCtx {
    names: HashSet<String>,
    paths: Vec<String>,
    pub counter: AtomicUsize,
    pub cancel: AtomicBool,
}

impl ScanCtx {
    pub fn new(exclude: &[String]) -> Self {
        let mut names = HashSet::new();
        let mut paths = Vec::new();
        for e in exclude {
            let e = e.trim();
            if e.is_empty() {
                continue;
            }
            if e.contains(is_sep) {
                paths.push(fold(e.trim_end_matches(is_sep)));
            } else {
                names.insert(fold(e));
            }
        }
        ScanCtx { names, paths, counter: AtomicUsize::new(0), cancel: AtomicBool::new(false) }
    }

    #[inline]
    pub fn excluded_name(&self, name: &str) -> bool {
        !self.names.is_empty() && self.names.contains(&fold(name))
    }

    pub fn excluded_path(&self, path: &str) -> bool {
        if self.paths.is_empty() {
            return false;
        }
        let p = fold(path);
        self.paths.iter().any(|e| rel_start(&p, e).is_some())
    }

    #[inline]
    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

#[cfg(windows)]
pub fn is_cloud_placeholder(md: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const OFFLINE: u32 = 0x1000;
    const RECALL_ON_OPEN: u32 = 0x40000;
    const RECALL_ON_DATA_ACCESS: u32 = 0x400000;
    md.file_attributes() & (OFFLINE | RECALL_ON_OPEN | RECALL_ON_DATA_ACCESS) != 0
}

#[cfg(not(windows))]
pub fn is_cloud_placeholder(_md: &std::fs::Metadata) -> bool {
    false
}

/// Recursively list `dir` in parallel. Symlinks/junctions are recorded but never followed.
pub fn scan_dir(dir: &Path, ctx: &ScanCtx) -> Vec<ScanNode> {
    if ctx.cancelled() {
        return Vec::new();
    }
    let rd = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for de in rd {
        let Ok(de) = de else { continue };
        let name = de.file_name().to_string_lossy().into_owned();
        if ctx.excluded_name(&name) {
            continue;
        }
        let Ok(ft) = de.file_type() else { continue };
        let is_link = ft.is_symlink();
        let is_dir = ft.is_dir() && !is_link;
        let mut node = ScanNode { name, is_dir, is_link, ..Default::default() };
        if let Ok(md) = de.metadata() {
            if !is_dir {
                node.size = md.len();
            }
            node.mtime = time_secs(md.modified());
            node.cloud = is_cloud_placeholder(&md);
        }
        out.push(node);
    }
    if !ctx.paths.is_empty() {
        out.retain(|n| !(n.is_dir && ctx.excluded_path(&dir.join(&n.name).to_string_lossy())));
    }
    ctx.counter.fetch_add(out.len(), Ordering::Relaxed);
    out.par_iter_mut().filter(|n| n.is_dir).for_each(|n| {
        n.children = scan_dir(&dir.join(&n.name), ctx);
    });
    out
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SortKey {
    Name,
    Path,
    Size,
    Modified,
}

impl SortKey {
    pub fn parse(s: &str) -> Self {
        match s {
            "path" => SortKey::Path,
            "size" => SortKey::Size,
            "mtime" | "modified" => SortKey::Modified,
            _ => SortKey::Name,
        }
    }
}

#[derive(Serialize, Debug, Clone)]
pub struct Row {
    pub name: String,
    pub dir: String,
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime: i64,
}

#[derive(Default)]
pub struct FileIndex {
    nodes: Vec<Node>,
    names: String,
    lowers: String,
    children: HashMap<u32, Vec<u32>>,
    roots: Vec<u32>,
    root_paths: Vec<String>,
    root_folds: Vec<String>,
    /// Alive, non-root nodes sorted by folded name: lets name-sorted searches skip sorting.
    name_order: Vec<u32>,
    /// Full re-sort needed (renames).
    order_dirty: bool,
    /// Nodes added since the last sort; merged in on the next search.
    order_pending: Vec<u32>,
    /// Deleted ids still sitting in `name_order`.
    order_stale: usize,
    /// Bumped when an existing node changes its name in place (case-only renames).
    rename_gen: u64,
    files: usize,
    dirs: usize,
}

impl FileIndex {
    pub fn new() -> Self {
        Self::default()
    }

    /// Flatten scanned trees: `roots` is (root path, root mtime, children).
    pub fn build(roots: Vec<(String, i64, Vec<ScanNode>)>) -> Self {
        let mut ix = FileIndex::new();
        for (root_path, mtime, kids) in roots {
            let r = ix.push_node(NONE, &root_path, F_DIR | F_ROOT, 0, mtime);
            ix.roots.push(r);
            ix.root_folds.push(fold(&root_path));
            ix.root_paths.push(root_path);
            ix.push_children(r, kids);
        }
        ix.rebuild_name_order();
        ix
    }

    fn push_children(&mut self, parent: u32, kids: Vec<ScanNode>) {
        let mut stack = vec![(parent, kids)];
        while let Some((p, kids)) = stack.pop() {
            for mut k in kids {
                let idx = self.push_scan(p, &k);
                if !k.children.is_empty() {
                    stack.push((idx, std::mem::take(&mut k.children)));
                }
            }
        }
    }

    fn push_scan(&mut self, parent: u32, k: &ScanNode) -> u32 {
        let mut fl = 0;
        if k.is_dir {
            fl |= F_DIR;
        }
        if k.is_link {
            fl |= F_LINK;
        }
        self.push_node(parent, &k.name, fl, k.size, k.mtime)
    }

    fn push_node(&mut self, parent: u32, name: &str, flags: u8, size: u64, mtime: i64) -> u32 {
        let name = clamp_name(name);
        let lower = fold(name);
        let lower = clamp_name(&lower);
        let node = Node {
            parent,
            name_off: self.names.len() as u32,
            lower_off: self.lowers.len() as u32,
            name_len: name.len() as u16,
            lower_len: lower.len() as u16,
            flags,
            size,
            mtime,
        };
        self.names.push_str(name);
        self.lowers.push_str(lower);
        let idx = self.nodes.len() as u32;
        self.nodes.push(node);
        if parent != NONE {
            self.children.entry(parent).or_default().push(idx);
        }
        if flags & F_ROOT == 0 {
            if flags & F_DIR != 0 {
                self.dirs += 1;
            } else {
                self.files += 1;
            }
        }
        if flags & F_ROOT == 0 {
            self.order_pending.push(idx);
        }
        idx
    }

    // ---- accessors -------------------------------------------------------------------------

    pub fn root_paths(&self) -> &[String] {
        &self.root_paths
    }
    pub fn counts(&self) -> (usize, usize) {
        (self.files, self.dirs)
    }
    pub fn order_needs_update(&self) -> bool {
        self.order_dirty || !self.order_pending.is_empty()
    }
    /// Number of nodes ever added; ids are handed out in order and never reused.
    pub fn node_count(&self) -> usize {
        self.nodes.len()
    }
    pub fn rename_gen(&self) -> u64 {
        self.rename_gen
    }
    #[inline]
    pub fn name(&self, i: u32) -> &str {
        let n = &self.nodes[i as usize];
        &self.names[n.name_off as usize..n.name_off as usize + n.name_len as usize]
    }
    #[inline]
    pub fn lower(&self, i: u32) -> &str {
        let n = &self.nodes[i as usize];
        &self.lowers[n.lower_off as usize..n.lower_off as usize + n.lower_len as usize]
    }
    #[inline]
    pub fn is_dir(&self, i: u32) -> bool {
        self.nodes[i as usize].flags & F_DIR != 0
    }
    #[inline]
    pub fn is_root(&self, i: u32) -> bool {
        self.nodes[i as usize].flags & F_ROOT != 0
    }
    #[inline]
    pub fn alive(&self, i: u32) -> bool {
        self.nodes[i as usize].flags & F_DELETED == 0
    }
    #[inline]
    pub fn size(&self, i: u32) -> u64 {
        self.nodes[i as usize].size
    }
    #[inline]
    pub fn mtime(&self, i: u32) -> i64 {
        self.nodes[i as usize].mtime
    }

    /// Build a full path without an intermediate chain allocation.
    fn build_path(&self, i: u32, lower: bool) -> String {
        let seg = |n: u32| if lower { self.lower(n) } else { self.name(n) };
        let needs_sep = |p: u32| !seg(p).ends_with(is_sep);
        let mut len = 0usize;
        let mut c = i;
        while c != NONE {
            len += seg(c).len();
            let p = self.nodes[c as usize].parent;
            if p != NONE && needs_sep(p) {
                len += SEP.len_utf8();
            }
            c = p;
        }
        let mut buf = vec![0u8; len];
        let mut end = len;
        c = i;
        while c != NONE {
            let s = seg(c).as_bytes();
            buf[end - s.len()..end].copy_from_slice(s);
            end -= s.len();
            let p = self.nodes[c as usize].parent;
            if p != NONE && needs_sep(p) {
                end -= 1;
                buf[end] = SEP as u8;
            }
            c = p;
        }
        String::from_utf8(buf).unwrap_or_default()
    }

    pub fn full_path(&self, i: u32) -> String {
        self.build_path(i, false)
    }

    pub fn full_path_lower(&self, i: u32) -> String {
        self.build_path(i, true)
    }

    pub fn row(&self, i: u32) -> Row {
        let n = self.nodes[i as usize];
        let dir = if n.parent != NONE { self.full_path(n.parent) } else { String::new() };
        let name = self.name(i).to_string();
        let path = join_path(&dir, &name);
        Row { name, dir, path, is_dir: n.flags & F_DIR != 0, size: n.size, mtime: n.mtime }
    }

    // ---- search ----------------------------------------------------------------------------

    pub fn rebuild_name_order(&mut self) {
        let mut order: Vec<u32> = (0..self.nodes.len() as u32)
            .into_par_iter()
            .filter(|&i| self.nodes[i as usize].flags & (F_DELETED | F_ROOT) == 0)
            .collect();
        order.par_sort_unstable_by(|&a, &b| self.name_cmp(a, b));
        self.name_order = order;
        self.order_dirty = false;
        self.order_pending.clear();
        self.order_stale = 0;
    }

    /// Ids break ties, so the order does not depend on how it was built.
    #[inline]
    fn name_cmp(&self, a: u32, b: u32) -> std::cmp::Ordering {
        self.lower(a).cmp(self.lower(b)).then_with(|| self.name(a).cmp(self.name(b))).then(a.cmp(&b))
    }

    /// Bring `name_order` up to date: merge newly added nodes (binary-search insertion, one
    /// memcpy pass) instead of re-sorting millions of names after every live change.
    pub fn update_name_order(&mut self) {
        if self.order_dirty || self.order_stale > self.name_order.len() / 4 + 1024 {
            self.rebuild_name_order();
            return;
        }
        if self.order_pending.is_empty() {
            return;
        }
        let mut add = std::mem::take(&mut self.order_pending);
        add.retain(|&i| self.alive(i));
        self.name_order = self.merge_by_name(&self.name_order, add);
    }

    /// Insert `add` (any order) into `old` (in name order).
    fn merge_by_name(&self, old: &[u32], mut add: Vec<u32>) -> Vec<u32> {
        add.sort_unstable_by(|&a, &b| self.name_cmp(a, b));
        let mut out = Vec::with_capacity(old.len() + add.len());
        let mut start = 0;
        for &n in &add {
            let pos = start + old[start..].partition_point(|&o| self.name_cmp(o, n) == std::cmp::Ordering::Less);
            out.extend_from_slice(&old[start..pos]);
            out.push(n);
            start = pos;
        }
        out.extend_from_slice(&old[start..]);
        out
    }

    /// Sort ids (already in name order) by a numeric key, keeping name order among equal keys.
    /// Sorting compact (key, position) pairs avoids random node lookups inside the comparator,
    /// which dominated the time for millions of rows.
    fn sort_by_u64(&self, ids: &[u32], desc: bool, key: impl Fn(u32) -> u64 + Sync) -> Vec<u32> {
        let mut keyed: Vec<(u64, u32)> = ids
            .par_iter()
            .enumerate()
            .map(|(pos, &i)| (if desc { !key(i) } else { key(i) }, pos as u32))
            .collect();
        keyed.par_sort_unstable();
        keyed.into_par_iter().map(|(_, pos)| ids[pos as usize]).collect()
    }

    /// Matching node ids in name order. Call `update_name_order` first if needed.
    pub fn find_all(&self, q: &Query) -> Vec<u32> {
        if q.is_empty() {
            return self.name_order.par_iter().copied().filter(|&i| self.alive(i)).collect();
        }
        // Test nodes in memory order (names are laid out the same way, so this streams through
        // RAM), then pick the hits in name order from a bitmap small enough for the CPU cache.
        let n = self.nodes.len();
        let hits: Vec<u64> = (0..n.div_ceil(64))
            .into_par_iter()
            .with_min_len(128)
            .map(|w| {
                let from = w * 64;
                (from..(from + 64).min(n)).fold(0u64, |bits, i| {
                    let hit = self.alive(i as u32) && q.matches(self, i as u32);
                    bits | (hit as u64) << (i - from)
                })
            })
            .collect();
        self.name_order.par_iter().copied().filter(|&i| hits[i as usize / 64] >> (i % 64) & 1 == 1).collect()
    }

    /// Same result as `find_all(q)`, from the results of a query that `q` refines: `base` was
    /// `find_all` of that query when the index had `covered` nodes. Needs no up-to-date name order.
    pub fn find_within(&self, q: &Query, base: &[u32], covered: usize) -> Vec<u32> {
        let hit = |i: &u32| self.alive(*i) && q.matches(self, *i);
        let kept: Vec<u32> = base.par_iter().copied().filter(hit).collect();
        let added: Vec<u32> =
            (covered as u32..self.nodes.len() as u32).into_par_iter().filter(|i| !self.is_root(*i) && hit(i)).collect();
        if added.is_empty() {
            kept
        } else {
            self.merge_by_name(&kept, added)
        }
    }

    /// Reorder ids that are in name order; names stay ordered within equal keys.
    pub fn sorted(&self, ids: &[u32], sort: SortKey, desc: bool) -> Vec<u32> {
        match sort {
            SortKey::Name if desc => ids.iter().rev().copied().collect(),
            SortKey::Name => ids.to_vec(),
            SortKey::Size => self.sort_by_u64(ids, desc, |i| if self.is_dir(i) { 0 } else { self.size(i) }),
            // Order-preserving map of i64 onto u64.
            SortKey::Modified => self.sort_by_u64(ids, desc, |i| (self.mtime(i) as u64) ^ (1 << 63)),
            SortKey::Path => {
                let mut keyed: Vec<(String, u32)> = ids
                    .par_iter()
                    .map(|&i| {
                        let p = self.nodes[i as usize].parent;
                        (if p == NONE { String::new() } else { self.full_path_lower(p) }, i)
                    })
                    .collect();
                keyed.par_sort_by(|a, b| a.0.cmp(&b.0));
                let mut res: Vec<u32> = keyed.into_iter().map(|(_, i)| i).collect();
                if desc {
                    res.reverse();
                }
                res
            }
        }
    }

    // ---- live updates ----------------------------------------------------------------------

    /// Resolve a folded absolute path to a node.
    pub fn lookup(&self, path_fold: &str) -> Option<u32> {
        let mut best: Option<(usize, u32)> = None;
        for (k, rf) in self.root_folds.iter().enumerate() {
            if let Some(st) = rel_start(path_fold, rf) {
                if best.map_or(true, |(b, _)| st > b) {
                    best = Some((st, self.roots[k]));
                }
            }
        }
        let (st, mut cur) = best?;
        for comp in path_fold[st..].split(is_sep).filter(|c| !c.is_empty()) {
            cur = self.child_by_lower(cur, comp)?;
        }
        Some(cur)
    }

    fn child_by_lower(&self, parent: u32, lower: &str) -> Option<u32> {
        self.children.get(&parent)?.iter().copied().find(|&c| self.alive(c) && self.lower(c) == lower)
    }

    pub fn remove_subtree(&mut self, idx: u32) {
        if self.is_root(idx) {
            return;
        }
        let parent = self.nodes[idx as usize].parent;
        if let Some(v) = self.children.get_mut(&parent) {
            v.retain(|&c| c != idx);
        }
        let mut stack = vec![idx];
        while let Some(n) = stack.pop() {
            let node = &mut self.nodes[n as usize];
            if node.flags & F_DELETED != 0 {
                continue;
            }
            node.flags |= F_DELETED;
            self.order_stale += 1;
            if node.flags & F_DIR != 0 {
                self.dirs -= 1;
            } else {
                self.files -= 1;
            }
            if let Some(kids) = self.children.remove(&n) {
                stack.extend(kids);
            }
        }
    }

    /// Add a node (with an optional pre-scanned subtree) under `parent`.
    pub fn insert_subtree(&mut self, parent: u32, mut node: ScanNode) -> u32 {
        let idx = self.push_scan(parent, &node);
        let kids = std::mem::take(&mut node.children);
        if !kids.is_empty() {
            self.push_children(idx, kids);
        }
        idx
    }

    /// Refresh metadata of an existing node; handles case-only renames.
    pub fn update_entry(&mut self, idx: u32, name: &str, size: u64, mtime: i64) {
        if self.name(idx) != name {
            let name = clamp_name(name);
            let lower = fold(name);
            let lower = clamp_name(&lower);
            let n = &mut self.nodes[idx as usize];
            n.name_off = self.names.len() as u32;
            n.name_len = name.len() as u16;
            n.lower_off = self.lowers.len() as u32;
            n.lower_len = lower.len() as u16;
            self.names.push_str(name);
            self.lowers.push_str(lower);
            self.order_dirty = true;
            self.rename_gen += 1;
        }
        let n = &mut self.nodes[idx as usize];
        if n.flags & F_DIR == 0 {
            n.size = size;
        }
        n.mtime = mtime;
    }

    // ---- persistence -----------------------------------------------------------------------

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let tmp = path.with_extension("tmp");
        {
            let mut w = BufWriter::with_capacity(1 << 20, File::create(&tmp)?);
            w.write_all(MAGIC)?;
            w.write_all(&(self.roots.len() as u32).to_le_bytes())?;
            for (k, r) in self.roots.iter().enumerate() {
                write_bytes(&mut w, self.root_paths[k].as_bytes())?;
                w.write_all(&r.to_le_bytes())?;
            }
            write_bytes(&mut w, self.names.as_bytes())?;
            write_bytes(&mut w, self.lowers.as_bytes())?;
            w.write_all(&(self.nodes.len() as u64).to_le_bytes())?;
            let mut buf = Vec::with_capacity(NODE_BYTES * 4096);
            for n in &self.nodes {
                buf.extend_from_slice(&n.parent.to_le_bytes());
                buf.extend_from_slice(&n.name_off.to_le_bytes());
                buf.extend_from_slice(&n.lower_off.to_le_bytes());
                buf.extend_from_slice(&n.name_len.to_le_bytes());
                buf.extend_from_slice(&n.lower_len.to_le_bytes());
                buf.push(n.flags);
                buf.extend_from_slice(&n.size.to_le_bytes());
                buf.extend_from_slice(&n.mtime.to_le_bytes());
                if buf.len() >= NODE_BYTES * 4096 {
                    w.write_all(&buf)?;
                    buf.clear();
                }
            }
            w.write_all(&buf)?;
            w.flush()?;
        }
        std::fs::rename(&tmp, path)
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
        let mut r = BufReader::with_capacity(1 << 20, File::open(path)?);
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic)?;
        if &magic != MAGIC {
            return Err(bad("bad magic"));
        }
        let nroots = read_u32(&mut r)? as usize;
        if nroots > 4096 {
            return Err(bad("too many roots"));
        }
        let mut roots = Vec::with_capacity(nroots);
        let mut root_paths = Vec::with_capacity(nroots);
        for _ in 0..nroots {
            root_paths.push(String::from_utf8(read_bytes(&mut r)?).map_err(|_| bad("utf8"))?);
            roots.push(read_u32(&mut r)?);
        }
        let names = String::from_utf8(read_bytes(&mut r)?).map_err(|_| bad("utf8"))?;
        let lowers = String::from_utf8(read_bytes(&mut r)?).map_err(|_| bad("utf8"))?;
        let count = read_u64(&mut r)? as usize;
        if count > 1_000_000_000 {
            return Err(bad("too many nodes"));
        }
        let mut nodes = Vec::with_capacity(count);
        let mut raw = [0u8; NODE_BYTES];
        for _ in 0..count {
            r.read_exact(&mut raw)?;
            let u32_at = |o: usize| u32::from_le_bytes(raw[o..o + 4].try_into().unwrap());
            let u16_at = |o: usize| u16::from_le_bytes(raw[o..o + 2].try_into().unwrap());
            let n = Node {
                parent: u32_at(0),
                name_off: u32_at(4),
                lower_off: u32_at(8),
                name_len: u16_at(12),
                lower_len: u16_at(14),
                flags: raw[16],
                size: u64::from_le_bytes(raw[17..25].try_into().unwrap()),
                mtime: i64::from_le_bytes(raw[25..33].try_into().unwrap()),
            };
            let (no, nl) = (n.name_off as usize, n.name_len as usize);
            let (lo, ll) = (n.lower_off as usize, n.lower_len as usize);
            if names.get(no..no + nl).is_none() || lowers.get(lo..lo + ll).is_none() {
                return Err(bad("bad offsets"));
            }
            if n.parent != NONE && n.parent as usize >= count {
                return Err(bad("bad parent"));
            }
            nodes.push(n);
        }
        if roots.iter().any(|&r| r as usize >= count) {
            return Err(bad("bad root"));
        }
        let mut ix = FileIndex { nodes, names, lowers, roots, root_paths, ..Default::default() };
        ix.root_folds = ix.root_paths.iter().map(|p| fold(p)).collect();
        for i in 0..ix.nodes.len() {
            let n = ix.nodes[i];
            if n.flags & F_DELETED != 0 {
                continue;
            }
            if n.parent != NONE {
                ix.children.entry(n.parent).or_default().push(i as u32);
            }
            if n.flags & F_ROOT == 0 {
                if n.flags & F_DIR != 0 {
                    ix.dirs += 1;
                } else {
                    ix.files += 1;
                }
            }
        }
        ix.rebuild_name_order();
        Ok(ix)
    }
}

fn clamp_name(s: &str) -> &str {
    if s.len() <= MAX_NAME {
        return s;
    }
    let mut cut = MAX_NAME;
    while !s.is_char_boundary(cut) {
        cut -= 1;
    }
    &s[..cut]
}

fn write_bytes(w: &mut impl Write, b: &[u8]) -> io::Result<()> {
    w.write_all(&(b.len() as u64).to_le_bytes())?;
    w.write_all(b)
}

fn read_u32(r: &mut impl Read) -> io::Result<u32> {
    let mut b = [0u8; 4];
    r.read_exact(&mut b)?;
    Ok(u32::from_le_bytes(b))
}

fn read_u64(r: &mut impl Read) -> io::Result<u64> {
    let mut b = [0u8; 8];
    r.read_exact(&mut b)?;
    Ok(u64::from_le_bytes(b))
}

fn read_bytes(r: &mut impl Read) -> io::Result<Vec<u8>> {
    let len = read_u64(r)?;
    if len > (1u64 << 36) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "too large"));
    }
    let mut v = vec![0u8; len as usize];
    r.read_exact(&mut v)?;
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leaf(name: &str, size: u64) -> ScanNode {
        ScanNode { name: name.into(), size, mtime: 100, ..Default::default() }
    }
    fn dir(name: &str, children: Vec<ScanNode>) -> ScanNode {
        ScanNode { name: name.into(), is_dir: true, children, ..Default::default() }
    }

    fn sample() -> FileIndex {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        FileIndex::build(vec![(
            root.to_string(),
            0,
            vec![
                dir("Docs", vec![leaf("연간 보고서.hwp", 2048), leaf("Report-2024.PDF", 10 * 1024 * 1024), leaf("notes.txt", 10)]),
                dir("Photos", vec![leaf("IMG_0001.jpg", 500), leaf("IMG_0002.png", 700)]),
                leaf("readme.md", 5),
            ],
        )])
    }

    fn names(ix: &FileIndex, q: &str) -> Vec<String> {
        let q = Query::parse(q);
        ix.find_all(&q).into_iter().map(|i| ix.name(i).to_string()).collect()
    }

    #[test]
    fn substring_and_case_insensitive() {
        let ix = sample();
        assert_eq!(names(&ix, "report"), vec!["Report-2024.PDF"]);
        assert_eq!(names(&ix, "보고서"), vec!["연간 보고서.hwp"]);
        assert_eq!(names(&ix, "img !png"), vec!["IMG_0001.jpg"]);
        assert_eq!(names(&ix, "jpg|png").len(), 2);
    }

    #[test]
    fn modifiers() {
        let ix = sample();
        assert_eq!(names(&ix, "ext:pdf;hwp").len(), 2);
        assert_eq!(names(&ix, "*.md"), vec!["readme.md"]);
        assert_eq!(names(&ix, "size:>1mb"), vec!["Report-2024.PDF"]);
        assert_eq!(names(&ix, "folder:"), vec!["Docs", "Photos"]);
        assert_eq!(names(&ix, r"regex:^img_\d+\.jpg$"), vec!["IMG_0001.jpg"]);
        let sep = SEP;
        assert_eq!(names(&ix, &format!("docs{sep}notes")), vec!["notes.txt"]);
        assert_eq!(names(&ix, "path:photos file:").len(), 2);
    }

    #[test]
    fn paths_and_sorting() {
        let ix = sample();
        let q = Query::parse("notes");
        let hit = ix.find_all(&q)[0];
        let row = ix.row(hit);
        assert_eq!(row.path, format!("{}Docs{}notes.txt", if cfg!(windows) { "C:\\" } else { "/" }, SEP));
        let q = Query::parse("file:");
        let by_size: Vec<u64> = ix.sorted(&ix.find_all(&q), SortKey::Size, true).into_iter().map(|i| ix.size(i)).collect();
        assert!(by_size.windows(2).all(|w| w[0] >= w[1]));
    }

    #[test]
    fn live_updates_and_persistence() {
        let mut ix = sample();
        let root = ix.root_paths()[0].clone();
        let docs = fold(&join_path(&root, "Docs"));
        let d = ix.lookup(&docs).expect("docs");
        ix.insert_subtree(d, leaf("new.txt", 1));
        ix.insert_subtree(d, leaf("aaa-first.txt", 1));
        ix.update_name_order();
        let all: Vec<String> = names(&ix, "");
        let mut sorted = all.clone();
        sorted.sort_by_key(|n| fold(n));
        assert_eq!(all, sorted, "incremental merge keeps name order");
        assert_eq!(names(&ix, "new.txt"), vec!["new.txt"]);
        ix.remove_subtree(ix.lookup(&fold(&join_path(&root, "Photos"))).unwrap());
        ix.update_name_order();
        assert!(names(&ix, "img").is_empty());
        assert_eq!(ix.counts(), (6, 1));

        let tmp = std::env::temp_dir().join(format!("omf_idx_test_{}.bin", std::process::id()));
        ix.save(&tmp).unwrap();
        let back = FileIndex::load(&tmp).unwrap();
        std::fs::remove_file(&tmp).ok();
        assert_eq!(back.counts(), (6, 1));
        assert_eq!(names(&back, "보고서"), vec!["연간 보고서.hwp"]);
        assert!(names(&back, "img").is_empty());
    }

    /// Deterministic pseudo-random names built from a few fragments, so queries overlap a lot.
    fn mixed(n: usize, seed: u64) -> Vec<ScanNode> {
        const PARTS: [&str; 12] = ["보고", "보고서", "복사", "계획", "Report", "rep", "2026", "임시", "IMG_", "a", "B", " "];
        const EXTS: [&str; 5] = ["hwp", "pdf", "PDF", "jpg", "txt"];
        let mut x = seed;
        let mut rnd = |m: usize| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) as usize % m
        };
        (0..n)
            .map(|_| {
                let name: String = (0..1 + rnd(4)).map(|_| PARTS[rnd(PARTS.len())]).collect();
                let mut node = leaf(&format!("{name}.{}", EXTS[rnd(EXTS.len())]), rnd(4_000_000) as u64);
                if rnd(10) == 0 {
                    node = dir(&name, vec![leaf("보고서 report.hwp", 1), leaf("inner.txt", 2)]);
                }
                node
            })
            .collect()
    }

    #[test]
    fn narrowing_gives_the_same_result_as_a_full_search() {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let mut ix = FileIndex::build(vec![(root.to_string(), 0, mixed(3000, 1))]);
        let path_q = format!("path:보고{SEP}");
        let queries = [
            "보", "보고", "보고서", "복", "보고서 2026", "보고서 !임시", "보고 !임", "r", "rep", "report", "report ext:pdf",
            "rep|보고", "report|보고서", "rep|보", "*.hwp", "*.hwp 보고", "보고*", "보고*.pdf", "ext:pdf", "ext:pdf;hwp",
            "file:", "file:rep", "folder:", "folder:보고", "보고서 size:>1mb", "regex:^보고", "regex:^보고 ext:pdf", "path:보고",
            path_q.as_str(), "a?b", "a", "없는이름",
        ]
        .map(Query::parse);
        // Plain per-entry check, independent of the bitmap and of narrowing.
        let reference = |ix: &FileIndex, q: &Query| -> Vec<u32> {
            ix.name_order.iter().copied().filter(|&i| ix.alive(i) && q.matches(ix, i)).collect()
        };

        let covered = ix.node_count();
        let bases: Vec<Vec<u32>> = queries.iter().map(|q| ix.find_all(q)).collect();
        for (q, b) in queries.iter().zip(&bases) {
            assert_eq!(*b, reference(&ix, q));
        }

        // Live changes after those searches: files come, go and grow.
        let r = ix.roots[0];
        for node in mixed(200, 2) {
            ix.insert_subtree(r, node);
        }
        for i in (1..covered as u32).step_by(17) {
            if ix.alive(i) {
                ix.remove_subtree(i);
            }
        }
        for i in (2..covered as u32).step_by(13) {
            if ix.alive(i) {
                let name = ix.name(i).to_string();
                ix.update_entry(i, &name, 9_000_000, 5);
            }
        }
        assert!(ix.order_needs_update());

        let mut pairs = 0;
        let mut narrowed = Vec::new();
        for (a, q) in queries.iter().enumerate() {
            for (b, base) in queries.iter().enumerate() {
                if q.refines(base) && !base.depends_on_size() {
                    narrowed.push((a, b, ix.find_within(q, &bases[b], covered)));
                    pairs += 1;
                }
            }
        }
        ix.update_name_order();
        for (a, b, got) in narrowed {
            assert_eq!(got, reference(&ix, &queries[a]), "query {a} from base {b}");
        }
        assert!(pairs > 60, "only {pairs} pairs narrowed");
    }

    #[test]
    fn scans_real_directory() {
        let base = std::env::temp_dir().join(format!("omf_scan_test_{}", std::process::id()));
        std::fs::create_dir_all(base.join("a").join("node_modules")).unwrap();
        std::fs::write(base.join("a").join("hello.txt"), b"hi").unwrap();
        std::fs::write(base.join("a").join("node_modules").join("skip.js"), b"x").unwrap();
        let ctx = ScanCtx::new(&["node_modules".to_string()]);
        let kids = scan_dir(&base, &ctx);
        let ix = FileIndex::build(vec![(base.to_string_lossy().into_owned(), 0, kids)]);
        std::fs::remove_dir_all(&base).ok();
        assert_eq!(names(&ix, "hello"), vec!["hello.txt"]);
        assert!(names(&ix, "skip").is_empty());
        assert_eq!(ix.counts(), (1, 1));
    }
}
