//! File-name search service: owns the [`FileIndex`], scans, live updates and paging.

use crate::fileindex::{scan_dir, FileIndex, Row, ScanCtx, ScanNode, SortKey};
use crate::logln;
use crate::query::Query;
use crate::util::{fold, resolve_under_roots, time_secs};
use parking_lot::{Mutex, RwLock, RwLockWriteGuard};
use rayon::prelude::*;
use serde::Serialize;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct FileCfg {
    pub roots: Vec<String>,
    pub exclude: Vec<String>,
}

#[derive(Serialize, Debug)]
pub struct SearchResp {
    pub id: u64,
    pub total: usize,
    pub elapsed_ms: f64,
    pub highlight: Vec<String>,
    pub epoch: u64,
    pub version: u64,
}

#[derive(Serialize, Debug)]
pub struct RowsResp {
    pub rows: Vec<Row>,
    pub stale: bool,
}

struct LastResult {
    id: u64,
    epoch: u64,
    items: Arc<Vec<u32>>,
}

/// Results of an earlier search, kept so that typing on only has to look at what already matched.
struct Base {
    query: Arc<Query>,
    epoch: u64,
    rename_gen: u64,
    /// Nodes the index had at the time; later ones are checked separately.
    covered: usize,
    /// Matching ids in name order.
    items: Arc<Vec<u32>>,
}

/// Several are kept because a step often builds on an older one: composing 보고 goes
/// 보 → 복 → 보고, and backspace returns to a shorter query.
const MAX_BASES: usize = 8;
/// Total ids held by all of them (4 bytes each).
const MAX_BASE_ITEMS: usize = 2_000_000;

pub struct FileService {
    index: RwLock<FileIndex>,
    cfg: RwLock<FileCfg>,
    cache_path: PathBuf,
    scanning: AtomicBool,
    scan_lock: Mutex<()>,
    scan_ctx: Mutex<Option<Arc<ScanCtx>>>,
    /// Bumped whenever node ids change meaning (index swapped).
    epoch: AtomicU64,
    /// Bumped on any content change (swap or live update).
    version: AtomicU64,
    dirty: AtomicBool,
    last: Mutex<Option<LastResult>>,
    /// Oldest first.
    bases: Mutex<Vec<Base>>,
    next_id: AtomicU64,
    pending: Mutex<Vec<PathBuf>>,
    pool: rayon::ThreadPool,
}

impl FileService {
    pub fn new(cache_path: PathBuf, cfg: FileCfg) -> Arc<Self> {
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(2, 16);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .stack_size(16 << 20)
            .thread_name(|i| format!("omf-scan-{i}"))
            .build()
            .expect("scan pool");
        Arc::new(FileService {
            index: RwLock::new(FileIndex::new()),
            cfg: RwLock::new(cfg),
            cache_path,
            scanning: AtomicBool::new(false),
            scan_lock: Mutex::new(()),
            scan_ctx: Mutex::new(None),
            epoch: AtomicU64::new(1),
            version: AtomicU64::new(1),
            dirty: AtomicBool::new(false),
            last: Mutex::new(None),
            bases: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(0),
            pending: Mutex::new(Vec::new()),
            pool,
        })
    }

    pub fn set_cfg(&self, cfg: FileCfg) {
        *self.cfg.write() = cfg;
    }

    pub fn is_scanning(&self) -> bool {
        self.scanning.load(Ordering::SeqCst)
    }
    pub fn scanned(&self) -> usize {
        self.scan_ctx.lock().as_ref().map(|c| c.counter.load(Ordering::Relaxed)).unwrap_or(0)
    }
    pub fn counts(&self) -> (usize, usize) {
        self.index.read().counts()
    }
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::SeqCst)
    }
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }

    fn swap_index(&self, ix: FileIndex) {
        let mut g = self.index.write();
        *g = ix;
        // Changed while holding the write lock so readers see index and epoch consistently.
        self.epoch.fetch_add(1, Ordering::SeqCst);
        self.version.fetch_add(1, Ordering::SeqCst);
        self.bases.lock().clear();
    }

    /// Load the on-disk cache if it was built for the same roots.
    pub fn load_cache(&self) -> bool {
        let t0 = Instant::now();
        match FileIndex::load(&self.cache_path) {
            Ok(ix) => {
                if ix.root_paths() != self.cfg.read().roots.as_slice() {
                    logln!("파일 색인 캐시의 대상 폴더가 달라 무시합니다");
                    return false;
                }
                let (f, d) = ix.counts();
                self.swap_index(ix);
                logln!("파일 색인 캐시 로드: 파일 {f} / 폴더 {d} ({:.0} ms)", t0.elapsed().as_secs_f64() * 1000.0);
                true
            }
            Err(e) => {
                if self.cache_path.exists() {
                    logln!("파일 색인 캐시를 읽지 못했습니다: {e}");
                }
                false
            }
        }
    }

    /// Startup: cache first (instant results), then optionally a fresh scan.
    pub fn start_async(self: &Arc<Self>, rescan: bool) {
        let me = self.clone();
        std::thread::Builder::new()
            .name("omf-files-start".into())
            .spawn(move || {
                let loaded = me.load_cache();
                if !loaded || rescan {
                    me.rescan_blocking();
                }
            })
            .ok();
    }

    pub fn rescan_async(self: &Arc<Self>) {
        self.cancel_scan();
        let me = self.clone();
        std::thread::Builder::new().name("omf-files-scan".into()).spawn(move || me.rescan_blocking()).ok();
    }

    pub fn cancel_scan(&self) {
        if let Some(c) = self.scan_ctx.lock().as_ref() {
            c.cancel.store(true, Ordering::SeqCst);
        }
    }

    pub fn rescan_blocking(&self) {
        let _guard = self.scan_lock.lock();
        let cfg = self.cfg.read().clone();
        let ctx = Arc::new(ScanCtx::new(&cfg.exclude));
        *self.scan_ctx.lock() = Some(ctx.clone());
        self.scanning.store(true, Ordering::SeqCst);
        let t0 = Instant::now();
        let mut roots = Vec::new();
        for r in &cfg.roots {
            let mtime = std::fs::metadata(r).map(|m| time_secs(m.modified())).unwrap_or(0);
            let kids = self.pool.install(|| scan_dir(Path::new(r), &ctx));
            roots.push((r.clone(), mtime, kids));
        }
        if ctx.cancelled() {
            logln!("파일 스캔이 취소되었습니다");
            self.scanning.store(false, Ordering::SeqCst);
            return;
        }
        let ix = FileIndex::build(roots);
        let (f, d) = ix.counts();
        self.swap_index(ix);
        *self.last.lock() = None;
        self.scanning.store(false, Ordering::SeqCst);
        logln!("파일 스캔 완료: 파일 {f} / 폴더 {d} ({:.1} s)", t0.elapsed().as_secs_f64());
        self.save();
        let pend = std::mem::take(&mut *self.pending.lock());
        if !pend.is_empty() {
            self.apply_changes(pend);
        }
    }

    pub fn save(&self) {
        let t0 = Instant::now();
        let ix = self.index.read();
        match ix.save(&self.cache_path) {
            Ok(()) => {
                self.dirty.store(false, Ordering::SeqCst);
                logln!("파일 색인 저장 ({:.0} ms)", t0.elapsed().as_secs_f64() * 1000.0);
            }
            Err(e) => logln!("파일 색인 저장 실패: {e}"), // still dirty, so the next save retries
        }
    }

    pub fn save_if_dirty(&self) {
        if self.dirty.load(Ordering::SeqCst) && !self.is_scanning() {
            self.save();
        }
    }

    pub fn search(&self, query: &str, sort: &str, desc: bool) -> SearchResp {
        let t0 = Instant::now();
        let q = Arc::new(Query::parse(query));
        let sort = SortKey::parse(sort);
        let (items, epoch) = {
            let mut ix = self.index.read();
            let base = self.find_base(&q, &ix);
            if base.is_none() && ix.order_needs_update() {
                drop(ix);
                let mut w = self.index.write();
                w.update_name_order();
                ix = RwLockWriteGuard::downgrade(w);
            }
            let by_name = Arc::new(match base {
                Some((items, covered)) => ix.find_within(&q, &items, covered),
                None => ix.find_all(&q),
            });
            self.keep_base(&q, &ix, &by_name);
            let items = if sort == SortKey::Name && !desc { by_name } else { Arc::new(ix.sorted(&by_name, sort, desc)) };
            (items, self.epoch())
        };
        let total = items.len();
        let id = self.next_id.fetch_add(1, Ordering::SeqCst) + 1;
        *self.last.lock() = Some(LastResult { id, epoch, items });
        SearchResp {
            id,
            total,
            elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0,
            highlight: q.highlight.clone(),
            epoch,
            version: self.version(),
        }
    }

    /// The smallest earlier result that is certain to contain every match of `q`.
    fn find_base(&self, q: &Query, ix: &FileIndex) -> Option<(Arc<Vec<u32>>, usize)> {
        let epoch = self.epoch();
        let mut bases = self.bases.lock();
        bases.retain(|b| b.epoch == epoch && b.rename_gen == ix.rename_gen());
        bases.iter().filter(|b| q.refines(&b.query)).min_by_key(|b| b.items.len()).map(|b| (b.items.clone(), b.covered))
    }

    fn keep_base(&self, q: &Arc<Query>, ix: &FileIndex, items: &Arc<Vec<u32>>) {
        // Filtering a large part of the index costs as much as searching all of it.
        if q.is_empty() || q.depends_on_size() || items.len() > ix.node_count() / 8 {
            return;
        }
        let mut bases = self.bases.lock();
        bases.retain(|b| !(q.refines(&b.query) && b.query.refines(q)));
        bases.push(Base {
            query: q.clone(),
            epoch: self.epoch(),
            rename_gen: ix.rename_gen(),
            covered: ix.node_count(),
            items: items.clone(),
        });
        while bases.len() > MAX_BASES || bases.iter().map(|b| b.items.len()).sum::<usize>() > MAX_BASE_ITEMS {
            bases.remove(0);
        }
    }

    pub fn rows(&self, id: u64, offset: usize, limit: usize) -> RowsResp {
        let (items, epoch) = match &*self.last.lock() {
            Some(l) if l.id == id => (l.items.clone(), l.epoch),
            _ => return RowsResp { rows: Vec::new(), stale: true },
        };
        let ix = self.index.read();
        if epoch != self.epoch() {
            return RowsResp { rows: Vec::new(), stale: true };
        }
        let end = items.len().min(offset.saturating_add(limit));
        let rows = if offset < end { items[offset..end].iter().map(|&i| ix.row(i)).collect() } else { Vec::new() };
        RowsResp { rows, stale: false }
    }

    /// Reconcile the index with the current state of the given paths (from the watcher).
    pub fn apply_changes(&self, paths: Vec<PathBuf>) {
        if paths.is_empty() {
            return;
        }
        if self.is_scanning() {
            self.pending.lock().extend(paths);
            return;
        }
        let cfg = self.cfg.read().clone();
        let roots: Vec<String> = cfg.roots.iter().map(|r| fold(r)).collect();
        let mut paths: Vec<PathBuf> = paths.iter().filter_map(|p| resolve_under_roots(p, &roots)).collect();
        paths.sort_by_key(|p| p.components().count());
        paths.dedup();
        let ctx = ScanCtx::new(&cfg.exclude);

        enum St {
            Gone,
            Here(ScanNode),
        }
        struct Op {
            path: PathBuf,
            fp: String,
            parent_fp: String,
            st: St,
        }
        let mut ops: Vec<Op> = Vec::with_capacity(paths.len());
        for p in paths {
            let Some(name) = p.file_name().map(|n| n.to_string_lossy().into_owned()) else { continue };
            let Some(parent) = p.parent().map(|x| fold(&x.to_string_lossy())) else { continue };
            let ps = p.to_string_lossy().into_owned();
            if ctx.excluded_name(&name) || ctx.excluded_path(&ps) {
                continue;
            }
            let st = match std::fs::symlink_metadata(&p) {
                Ok(md) => {
                    let ft = md.file_type();
                    let is_link = ft.is_symlink();
                    let is_dir = ft.is_dir() && !is_link;
                    St::Here(ScanNode {
                        name,
                        is_dir,
                        is_link,
                        size: if is_dir { 0 } else { md.len() },
                        mtime: time_secs(md.modified()),
                        ..Default::default()
                    })
                }
                Err(_) => St::Gone,
            };
            ops.push(Op { fp: fold(&ps), path: p, parent_fp: parent, st });
        }

        // New directories (e.g. moved in) need their whole subtree scanned, outside the lock.
        let new_dirs: Vec<usize> = {
            let ix = self.index.read();
            ops.iter()
                .enumerate()
                .filter(|(_, op)| matches!(&op.st, St::Here(n) if n.is_dir) && ix.lookup(&op.fp).is_none())
                .map(|(k, _)| k)
                .collect()
        };
        let mut subs: HashMap<usize, Vec<ScanNode>> = if new_dirs.is_empty() {
            HashMap::new()
        } else {
            self.pool.install(|| new_dirs.par_iter().map(|&k| (k, scan_dir(&ops[k].path, &ctx))).collect())
        };

        let mut changed = false;
        {
            let mut ix = self.index.write();
            for (k, op) in ops.into_iter().enumerate() {
                match op.st {
                    St::Gone => {
                        if let Some(i) = ix.lookup(&op.fp) {
                            if !ix.is_root(i) {
                                ix.remove_subtree(i);
                                changed = true;
                            }
                        }
                    }
                    St::Here(mut node) => {
                        if let Some(i) = ix.lookup(&op.fp) {
                            if ix.is_root(i) {
                                continue;
                            }
                            if ix.is_dir(i) != node.is_dir {
                                // Replaced by a different kind of entry.
                                let parent = ix.lookup(&op.parent_fp);
                                ix.remove_subtree(i);
                                if let Some(p) = parent {
                                    node.children = subs.remove(&k).unwrap_or_default();
                                    ix.insert_subtree(p, node);
                                }
                            } else {
                                ix.update_entry(i, &node.name, node.size, node.mtime);
                            }
                            changed = true;
                        } else if let Some(p) = ix.lookup(&op.parent_fp) {
                            if ix.is_dir(p) {
                                node.children = subs.remove(&k).unwrap_or_default();
                                ix.insert_subtree(p, node);
                                changed = true;
                            }
                        }
                    }
                }
            }
        }
        if changed {
            self.version.fetch_add(1, Ordering::SeqCst);
            self.dirty.store(true, Ordering::SeqCst);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_search_page_and_live_update() {
        let base = std::env::temp_dir().join(format!("omf_files_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("프로젝트")).unwrap();
        for i in 0..250 {
            std::fs::write(base.join("프로젝트").join(format!("문서_{i:03}.txt")), b"x").unwrap();
        }
        let root = crate::util::normalize_root(&base.to_string_lossy()).unwrap();
        let svc = FileService::new(base.join("cache.idx"), FileCfg { roots: vec![root.clone()], exclude: vec![] });
        svc.rescan_blocking();
        assert_eq!(svc.counts(), (250, 1));

        let r = svc.search("문서", "name", false);
        assert_eq!(r.total, 250);
        let page = svc.rows(r.id, 200, 100);
        assert!(!page.stale);
        assert_eq!(page.rows.len(), 50);
        assert_eq!(page.rows[0].name, "문서_200.txt");

        // Live: add a folder with a file inside (moved-in tree) and delete a file.
        let moved = base.join("새폴더");
        std::fs::create_dir_all(moved.join("하위")).unwrap();
        std::fs::write(moved.join("하위").join("계획서.hwp"), b"x").unwrap();
        std::fs::remove_file(base.join("프로젝트").join("문서_000.txt")).unwrap();
        svc.apply_changes(vec![moved.clone(), base.join("프로젝트").join("문서_000.txt")]);
        assert_eq!(svc.search("계획서", "name", false).total, 1);
        assert_eq!(svc.search("문서_000", "name", false).total, 0);
        assert_eq!(svc.search("ext:txt", "name", false).total, 249);

        // Delete the moved folder entirely.
        std::fs::remove_dir_all(&moved).unwrap();
        svc.apply_changes(vec![moved]);
        assert_eq!(svc.search("계획서", "name", false).total, 0);

        // Cache round trip.
        svc.save();
        let svc2 = FileService::new(base.join("cache.idx"), FileCfg { roots: vec![root], exclude: vec![] });
        assert!(svc2.load_cache());
        assert_eq!(svc2.search("문서", "name", false).total, 249);
        drop(svc2);
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn typing_reuses_results_and_sees_live_changes() {
        let base = std::env::temp_dir().join(format!("omf_typing_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let data = base.join("data");
        std::fs::create_dir_all(&data).unwrap();
        for i in 0..400 {
            std::fs::write(data.join(format!("기타_{i:03}.txt")), b"x").unwrap();
        }
        for n in ["보고서 1.hwp", "보고서 2.hwp", "보고.txt", "복사본.txt"] {
            std::fs::write(data.join(n), b"x").unwrap();
        }
        let root = crate::util::normalize_root(&data.to_string_lossy()).unwrap();
        let svc = FileService::new(base.join("cache.idx"), FileCfg { roots: vec![root], exclude: vec![] });
        svc.rescan_blocking();
        let names = |q: &str, desc: bool| -> Vec<String> {
            let r = svc.search(q, "name", desc);
            svc.rows(r.id, 0, 100).rows.into_iter().map(|r| r.name).collect()
        };
        assert_eq!(names("보", false).len(), 3);
        assert_eq!(names("복", false), ["복사본.txt"]);
        // 보 is still remembered although 복 came in between.
        let q = Query::parse("보고");
        assert!(svc.find_base(&q, &svc.index.read()).is_some_and(|(items, _)| items.len() == 3));
        assert_eq!(names("보고", false).len(), 3);

        // Changes between two keystrokes are in the next result, in order.
        std::fs::write(data.join("보고서 0.hwp"), b"x").unwrap();
        std::fs::remove_file(data.join("보고서 2.hwp")).unwrap();
        svc.apply_changes(vec![data.join("보고서 0.hwp"), data.join("보고서 2.hwp")]);
        assert_eq!(names("보고서", false), ["보고서 0.hwp", "보고서 1.hwp"]);
        assert_eq!(names("보고서", true), ["보고서 1.hwp", "보고서 0.hwp"]);
        assert_eq!(names("보고", false).len(), 3);

        // A rescan renumbers everything: earlier results are dropped.
        svc.rescan_blocking();
        assert!(svc.find_base(&q, &svc.index.read()).is_none());
        assert_eq!(names("보고서", false), ["보고서 0.hwp", "보고서 1.hwp"]);
        std::fs::remove_dir_all(&base).ok();
    }

    #[test]
    fn saves_only_when_changed() {
        let base = std::env::temp_dir().join(format!("omf_save_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let data = base.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("a.txt"), b"x").unwrap();
        let root = crate::util::normalize_root(&data.to_string_lossy()).unwrap();
        let cache = base.join("cache.idx");
        let cfg = || FileCfg { roots: vec![root.clone()], exclude: vec![] };
        let svc = FileService::new(cache.clone(), cfg());
        svc.rescan_blocking();
        assert!(cache.exists());

        // Nothing changed since the scan saved: no rewrite.
        std::fs::remove_file(&cache).unwrap();
        svc.save_if_dirty();
        assert!(!cache.exists());

        // A live change is saved once.
        std::fs::write(data.join("b.txt"), b"x").unwrap();
        svc.apply_changes(vec![data.join("b.txt")]);
        svc.save_if_dirty();
        assert!(cache.exists());

        // Closing before the cache has loaded keeps it intact.
        FileService::new(cache.clone(), cfg()).save_if_dirty();
        let again = FileService::new(cache.clone(), cfg());
        assert!(again.load_cache());
        assert_eq!(again.counts(), (2, 0));

        // A failed save stays dirty, so a later one writes it.
        std::fs::write(data.join("c.txt"), b"x").unwrap();
        svc.apply_changes(vec![data.join("c.txt")]);
        std::fs::remove_file(&cache).unwrap();
        let blocker = cache.with_extension("tmp");
        std::fs::create_dir(&blocker).unwrap();
        svc.save_if_dirty();
        assert!(!cache.exists());
        std::fs::remove_dir(&blocker).unwrap();
        svc.save_if_dirty();
        assert!(cache.exists());
        std::fs::remove_dir_all(&base).ok();
    }
}
