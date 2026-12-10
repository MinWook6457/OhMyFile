//! Full-text content index (tantivy) with incremental background indexing.
//!
//! A single indexer thread owns the `IndexWriter` and a manifest (path → mtime, size) that
//! records which files were processed, so restarts only re-extract changed files. Text
//! extraction runs on a small rayon pool and streams into the writer.

use crate::extract;
use crate::fileindex::{is_cloud_placeholder, scan_dir, ScanCtx, ScanNode};
use crate::logln;
use crate::query::split_tokens;
use crate::tokenizer::{is_cjk, tokenize, CjkTokenizer, TOKENIZER_NAME};
use crate::util::{ext_of, fold, is_sep, join_path, rel_start, time_secs};
use parking_lot::{Mutex, RwLock};
use rayon::prelude::*;
use regex::{Regex, RegexBuilder};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use tantivy::collector::{Count, TopDocs};
use tantivy::query::{BooleanQuery, Occur, PhraseQuery, Query as TQuery, RegexQuery, TermQuery};
use tantivy::schema::{Field, IndexRecordOption, Schema, TextFieldIndexing, TextOptions, Value, STORED, STRING};
use tantivy::tokenizer::TextAnalyzer;
use tantivy::{doc, Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term};

const SCHEMA_VERSION: &str = "omf-content-1";
const COMMIT_EVERY: Duration = Duration::from_secs(8);

#[derive(Clone, Copy)]
struct Fields {
    path: Field,
    content: Field,
    ext: Field,
    mtime: Field,
    size: Field,
}

#[derive(Clone, Debug, Default)]
pub struct ContentCfg {
    pub enabled: bool,
    pub roots: Vec<String>,
    pub exclude: Vec<String>,
    pub exts: HashSet<String>,
    pub max_bytes: u64,
}

impl ContentCfg {
    fn roots_folded(&self) -> Vec<String> {
        self.roots.iter().map(|r| fold(r)).collect()
    }
}

#[derive(Clone, Debug, Default, Serialize, PartialEq)]
pub struct Progress {
    pub indexing: bool,
    /// "scan" (listing files), "index" (full sync), "update" (watcher changes)
    pub phase: String,
    pub done: usize,
    pub total: usize,
}

#[derive(Serialize, Debug)]
pub struct Seg {
    pub t: String,
    pub h: bool,
}

#[derive(Serialize, Debug)]
pub struct ContentHit {
    pub path: String,
    pub name: String,
    pub dir: String,
    pub size: u64,
    pub mtime: i64,
    pub score: f32,
    pub snippet: Vec<Seg>,
}

#[derive(Serialize, Debug)]
pub struct ContentResp {
    pub total: usize,
    pub offset: usize,
    pub elapsed_ms: f64,
    pub hits: Vec<ContentHit>,
    pub version: u64,
}

enum Cmd {
    Sync,
    Rebuild,
    Shutdown(mpsc::Sender<()>),
}

struct FileItem {
    path: String,
    ext: String,
    mtime: i64,
    size: u64,
}

pub struct ContentService {
    index: Index,
    reader: IndexReader,
    f: Fields,
    cfg: RwLock<ContentCfg>,
    tx: Mutex<Option<mpsc::Sender<Cmd>>>,
    progress: Mutex<Progress>,
    done: AtomicUsize,
    version: AtomicU64,
    docs: AtomicU64,
    cancel: AtomicBool,
    /// The indexer thread is handling commands or pending changes.
    busy: AtomicBool,
    shutting_down: AtomicBool,
    scan_ctx: Mutex<Option<Arc<ScanCtx>>>,
    pending: Mutex<HashSet<PathBuf>>,
    pool: rayon::ThreadPool,
    manifest_path: PathBuf,
}

fn build_schema() -> Schema {
    let mut sb = Schema::builder();
    sb.add_text_field("path", STRING | STORED);
    let indexing = TextFieldIndexing::default()
        .set_tokenizer(TOKENIZER_NAME)
        .set_index_option(IndexRecordOption::WithFreqsAndPositions);
    sb.add_text_field("content", TextOptions::default().set_indexing_options(indexing).set_stored());
    sb.add_text_field("ext", STRING | STORED);
    sb.add_i64_field("mtime", STORED);
    sb.add_u64_field("size", STORED);
    sb.build()
}

/// Open (or create) the index directory. Returns (index, created_fresh).
fn open_index(dir: &Path) -> anyhow::Result<(Index, bool)> {
    let marker = dir.join("omf_schema.txt");
    let ok_marker = std::fs::read_to_string(&marker).map(|s| s.trim() == SCHEMA_VERSION).unwrap_or(false);
    if dir.exists() && !ok_marker {
        let _ = std::fs::remove_dir_all(dir);
    }
    std::fs::create_dir_all(dir)?;
    let (index, created) = if dir.join("meta.json").exists() {
        (Index::open_in_dir(dir)?, false)
    } else {
        let ix = Index::create_in_dir(dir, build_schema())?;
        std::fs::write(&marker, SCHEMA_VERSION)?;
        (ix, true)
    };
    index.tokenizers().register(TOKENIZER_NAME, TextAnalyzer::from(CjkTokenizer));
    Ok((index, created))
}

impl ContentService {
    pub fn open(dir: &Path, manifest_path: PathBuf, cfg: ContentCfg) -> anyhow::Result<Arc<Self>> {
        let (index, created) = match open_index(dir) {
            Ok(x) => x,
            Err(e) => {
                logln!("본문 색인을 열지 못해 새로 만듭니다: {e}");
                let _ = std::fs::remove_dir_all(dir);
                open_index(dir)?
            }
        };
        if created {
            let _ = std::fs::remove_file(&manifest_path);
        }
        let schema = index.schema();
        let f = Fields {
            path: schema.get_field("path")?,
            content: schema.get_field("content")?,
            ext: schema.get_field("ext")?,
            mtime: schema.get_field("mtime")?,
            size: schema.get_field("size")?,
        };
        let reader: IndexReader = index.reader_builder().reload_policy(ReloadPolicy::Manual).try_into()?;
        let docs = reader.searcher().num_docs();
        let threads = (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) / 2).clamp(1, 6);
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .stack_size(16 << 20)
            .thread_name(|i| format!("omf-extract-{i}"))
            .build()?;
        Ok(Arc::new(ContentService {
            index,
            reader,
            f,
            cfg: RwLock::new(cfg),
            tx: Mutex::new(None),
            progress: Mutex::new(Progress::default()),
            done: AtomicUsize::new(0),
            version: AtomicU64::new(1),
            docs: AtomicU64::new(docs),
            cancel: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            shutting_down: AtomicBool::new(false),
            scan_ctx: Mutex::new(None),
            pending: Mutex::new(HashSet::new()),
            pool,
            manifest_path,
        }))
    }

    /// Start the indexer thread (takes the index write lock).
    pub fn start(self: &Arc<Self>) -> anyhow::Result<()> {
        let writer: IndexWriter = self.index.writer_with_num_threads(2, 96_000_000)?;
        let (tx, rx) = mpsc::channel();
        *self.tx.lock() = Some(tx);
        let me = self.clone();
        std::thread::Builder::new().name("omf-content".into()).spawn(move || me.run(rx, writer))?;
        Ok(())
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = self.tx.lock().as_ref() {
            let _ = tx.send(cmd);
        }
    }

    fn cancel_current(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(c) = self.scan_ctx.lock().as_ref() {
            c.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Re-walk all roots and index what changed (aborts a running pass first).
    pub fn sync(&self) {
        self.cancel_current();
        self.send(Cmd::Sync);
    }

    pub fn rebuild(&self) {
        self.cancel_current();
        self.send(Cmd::Rebuild);
    }

    pub fn set_cfg(&self, cfg: ContentCfg) {
        *self.cfg.write() = cfg;
    }

    pub fn shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        self.cancel_current();
        let (ack_tx, ack_rx) = mpsc::channel();
        self.send(Cmd::Shutdown(ack_tx));
        let _ = ack_rx.recv_timeout(Duration::from_secs(8));
    }

    pub fn progress(&self) -> Progress {
        let mut p = self.progress.lock().clone();
        p.done = self.done.load(Ordering::Relaxed);
        p.indexing |= self.busy.load(Ordering::SeqCst);
        p
    }
    pub fn num_docs(&self) -> u64 {
        self.docs.load(Ordering::Relaxed)
    }
    pub fn version(&self) -> u64 {
        self.version.load(Ordering::SeqCst)
    }
    pub fn enabled(&self) -> bool {
        self.cfg.read().enabled
    }

    /// Queue watcher paths that fall under the content roots.
    pub fn notify_changes(&self, paths: &[PathBuf]) {
        let roots = self.cfg.read().roots_folded();
        if roots.is_empty() {
            return;
        }
        let mut pend = self.pending.lock();
        for p in paths {
            let pf = fold(&p.to_string_lossy());
            if roots.iter().any(|r| rel_start(&pf, r).is_some()) {
                pend.insert(p.clone());
            }
        }
    }

    fn set_progress(&self, indexing: bool, phase: &str, total: usize) {
        *self.progress.lock() = Progress { indexing, phase: phase.to_string(), done: 0, total };
        self.done.store(0, Ordering::Relaxed);
    }

    fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    // ---- indexer thread ----------------------------------------------------------------------

    fn run(self: Arc<Self>, rx: mpsc::Receiver<Cmd>, mut writer: IndexWriter) {
        let mut manifest = Manifest::load(&self.manifest_path);
        loop {
            let first = match rx.recv_timeout(Duration::from_millis(1500)) {
                Ok(c) => Some(c),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            let mut cmds: Vec<Cmd> = first.into_iter().collect();
            while let Ok(c) = rx.try_recv() {
                cmds.push(c);
            }
            if let Some(pos) = cmds.iter().position(|c| matches!(c, Cmd::Shutdown(_))) {
                if let Err(e) = writer.commit() {
                    logln!("본문 색인 커밋 실패: {e}");
                }
                manifest.save();
                if let Cmd::Shutdown(ack) = cmds.swap_remove(pos) {
                    let _ = ack.send(());
                }
                break;
            }
            if self.shutting_down.load(Ordering::SeqCst) {
                continue;
            }
            if cmds.is_empty() && self.pending.lock().is_empty() {
                continue;
            }
            self.busy.store(true, Ordering::SeqCst);
            let rebuild = cmds.iter().any(|c| matches!(c, Cmd::Rebuild));
            let sync = rebuild || cmds.iter().any(|c| matches!(c, Cmd::Sync));
            if rebuild {
                let _ = writer.delete_all_documents();
                manifest.clear();
                self.commit(&mut writer, &mut manifest);
            }
            if sync {
                self.full_sync(&mut writer, &mut manifest);
            }
            self.process_pending(&mut writer, &mut manifest);
            self.busy.store(false, Ordering::SeqCst);
        }
    }

    fn commit(&self, writer: &mut IndexWriter, manifest: &mut Manifest) {
        if let Err(e) = writer.commit() {
            logln!("본문 색인 커밋 실패: {e}");
        }
        manifest.save();
        let _ = self.reader.reload();
        self.docs.store(self.reader.searcher().num_docs(), Ordering::Relaxed);
        self.version.fetch_add(1, Ordering::SeqCst);
    }

    fn delete_path(&self, writer: &IndexWriter, path: &str) {
        writer.delete_term(Term::from_field_text(self.f.path, path));
    }

    fn walk(&self, root: &Path, cfg: &ContentCfg) -> Vec<FileItem> {
        let ctx = Arc::new(ScanCtx::new(&cfg.exclude));
        *self.scan_ctx.lock() = Some(ctx.clone());
        if self.cancelled() {
            return Vec::new();
        }
        let tree = self.pool.install(|| scan_dir(root, &ctx));
        *self.scan_ctx.lock() = None;
        let mut out = Vec::new();
        collect_files(&root.to_string_lossy(), tree, cfg, &mut out);
        out
    }

    fn full_sync(&self, writer: &mut IndexWriter, manifest: &mut Manifest) {
        self.cancel.store(false, Ordering::SeqCst);
        let cfg = self.cfg.read().clone();
        if !cfg.enabled {
            self.set_progress(false, "", 0);
            return;
        }
        let t0 = Instant::now();
        self.set_progress(true, "scan", 0);
        let mut files = Vec::new();
        for root in &cfg.roots {
            files.extend(self.walk(Path::new(root), &cfg));
            if self.cancelled() {
                self.set_progress(false, "", 0);
                return;
            }
        }
        let gone: Vec<String> = {
            let seen: HashSet<&str> = files.iter().map(|f| f.path.as_str()).collect();
            manifest.map.keys().filter(|k| !seen.contains(k.as_str())).cloned().collect()
        };
        for p in &gone {
            self.delete_path(writer, p);
            manifest.remove(p);
        }
        let todo: Vec<FileItem> = files.into_iter().filter(|f| manifest.get(&f.path) != Some((f.mtime, f.size))).collect();
        logln!("본문 색인 동기화: 대상 {}개, 삭제 {}개", todo.len(), gone.len());
        self.set_progress(true, "index", todo.len());
        self.index_files(writer, manifest, &todo);
        self.commit(writer, manifest);
        self.set_progress(false, "", 0);
        logln!("본문 색인 동기화 완료: 문서 {} ({:.1} s)", self.num_docs(), t0.elapsed().as_secs_f64());
    }

    /// Extract in parallel, write sequentially, commit periodically.
    fn index_files(&self, writer: &mut IndexWriter, manifest: &mut Manifest, todo: &[FileItem]) {
        if todo.is_empty() {
            return;
        }
        let f = self.f;
        let mut last_commit = Instant::now();
        std::thread::scope(|sc| {
            let (tx, rx) = mpsc::sync_channel::<(usize, Option<String>)>(64);
            let pool = &self.pool;
            let cancel = &self.cancel;
            sc.spawn(move || {
                pool.install(|| {
                    (0..todo.len()).into_par_iter().for_each_with(tx, |tx, k| {
                        if cancel.load(Ordering::Relaxed) {
                            return;
                        }
                        let it = &todo[k];
                        let text = extract::extract(Path::new(&it.path), &it.ext);
                        let _ = tx.send((k, text));
                    });
                });
            });
            for (k, text) in rx {
                let it = &todo[k];
                self.delete_path(writer, &it.path);
                if let Some(t) = text {
                    let _ = writer.add_document(doc!(
                        f.path => it.path.as_str(),
                        f.content => t,
                        f.ext => it.ext.as_str(),
                        f.mtime => it.mtime,
                        f.size => it.size,
                    ));
                }
                manifest.insert(it.path.clone(), it.mtime, it.size);
                self.done.fetch_add(1, Ordering::Relaxed);
                if last_commit.elapsed() > COMMIT_EVERY {
                    self.commit(writer, manifest);
                    last_commit = Instant::now();
                }
            }
        });
    }

    fn process_pending(&self, writer: &mut IndexWriter, manifest: &mut Manifest) {
        let paths: Vec<PathBuf> = {
            let mut p = self.pending.lock();
            if p.is_empty() {
                return;
            }
            p.drain().collect()
        };
        let cfg = self.cfg.read().clone();
        if !cfg.enabled {
            return;
        }
        self.cancel.store(false, Ordering::SeqCst);
        let ctx = ScanCtx::new(&cfg.exclude);
        let roots = cfg.roots_folded();
        let mut todo: Vec<FileItem> = Vec::new();
        let mut removed = 0usize;
        for p in paths {
            let ps = p.to_string_lossy().into_owned();
            let pf = fold(&ps);
            let Some(rel) = roots.iter().find_map(|r| rel_start(&pf, r)) else { continue };
            if pf[rel..].split(is_sep).any(|c| !c.is_empty() && ctx.excluded_name(c)) || ctx.excluded_path(&ps) {
                continue;
            }
            match std::fs::metadata(&p) {
                Ok(md) if md.is_file() => {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let ext = fold(ext_of(&name));
                    let (mtime, size) = (time_secs(md.modified()), md.len());
                    if cfg.exts.contains(&ext) && size > 0 && size <= cfg.max_bytes && !is_cloud_placeholder(&md) {
                        if manifest.get(&ps) != Some((mtime, size)) {
                            todo.push(FileItem { path: ps, ext, mtime, size });
                        }
                    } else if manifest.remove(&ps) {
                        self.delete_path(writer, &ps);
                        removed += 1;
                    }
                }
                Ok(md) if md.is_dir() => {
                    let tree = self.pool.install(|| scan_dir(&p, &ctx));
                    let mut found = Vec::new();
                    collect_files(&ps, tree, &cfg, &mut found);
                    todo.extend(found.into_iter().filter(|f| manifest.get(&f.path) != Some((f.mtime, f.size))));
                }
                Ok(_) => {}
                Err(_) => {
                    if manifest.remove(&ps) {
                        self.delete_path(writer, &ps);
                        removed += 1;
                    }
                    let prefix = join_path(&ps, "");
                    let doomed: Vec<String> = manifest.map.keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
                    for d in doomed {
                        manifest.remove(&d);
                        self.delete_path(writer, &d);
                        removed += 1;
                    }
                }
            }
        }
        if todo.is_empty() && removed == 0 {
            return;
        }
        let mut seen = HashSet::new();
        todo.retain(|f| seen.insert(f.path.clone()));
        self.set_progress(true, "update", todo.len());
        self.index_files(writer, manifest, &todo);
        self.commit(writer, manifest);
        self.set_progress(false, "", 0);
    }

    // ---- search ------------------------------------------------------------------------------

    pub fn search(&self, query: &str, offset: usize, limit: usize) -> anyhow::Result<ContentResp> {
        let t0 = Instant::now();
        let version = self.version();
        let cq = ContentQuery::parse(query);
        let mut clauses: Vec<(Occur, Box<dyn TQuery>)> = Vec::new();
        for w in &cq.words {
            if let Some(q) = self.word_query(w) {
                clauses.push((Occur::Must, q));
            }
        }
        if clauses.is_empty() {
            return Ok(ContentResp { total: 0, offset, elapsed_ms: 0.0, hits: Vec::new(), version });
        }
        for w in &cq.not_words {
            if let Some(q) = self.word_query(w) {
                clauses.push((Occur::MustNot, q));
            }
        }
        if !cq.exts.is_empty() {
            let sub: Vec<(Occur, Box<dyn TQuery>)> = cq
                .exts
                .iter()
                .map(|e| {
                    let q: Box<dyn TQuery> = Box::new(TermQuery::new(Term::from_field_text(self.f.ext, e), IndexRecordOption::Basic));
                    (Occur::Should, q)
                })
                .collect();
            clauses.push((Occur::Must, Box::new(BooleanQuery::new(sub))));
        }
        let query = BooleanQuery::new(clauses);
        let searcher = self.reader.searcher();
        let (top, total) = searcher.search(&query, &(TopDocs::with_limit(limit.max(1)).and_offset(offset), Count))?;
        let re = highlighter(&cq);
        let f = self.f;
        let hits: Vec<ContentHit> = top
            .par_iter()
            .filter_map(|(score, addr)| {
                let doc: TantivyDocument = searcher.doc(*addr).ok()?;
                let path = doc.get_first(f.path).and_then(|v| v.as_str())?.to_string();
                let text = doc.get_first(f.content).and_then(|v| v.as_str()).unwrap_or("");
                let size = doc.get_first(f.size).and_then(|v| v.as_u64()).unwrap_or(0);
                let mtime = doc.get_first(f.mtime).and_then(|v| v.as_i64()).unwrap_or(0);
                let p = Path::new(&path);
                let name = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| path.clone());
                let dir = p.parent().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                Some(ContentHit { snippet: snippet(text, re.as_ref()), path, name, dir, size, mtime, score: *score })
            })
            .collect();
        Ok(ContentResp { total, offset, elapsed_ms: t0.elapsed().as_secs_f64() * 1000.0, hits, version })
    }

    fn word_query(&self, word: &str) -> Option<Box<dyn TQuery>> {
        let prefix = word.ends_with('*');
        let w = word.trim_end_matches('*');
        let toks = tokenize(w);
        let field = self.f.content;
        match toks.len() {
            0 => None,
            1 => {
                let t = &toks[0];
                let mut chars = t.chars();
                let first = chars.next()?;
                let single_cjk = chars.next().is_none() && is_cjk(first);
                if single_cjk {
                    // One CJK char: match any bigram containing it.
                    let e = regex::escape(t);
                    let q = RegexQuery::from_pattern(&format!("{e}|{e}.|.{e}"), field).ok()?;
                    Some(Box::new(q))
                } else if prefix && !is_cjk(first) {
                    let q = RegexQuery::from_pattern(&format!("{}.*", regex::escape(t)), field).ok()?;
                    Some(Box::new(q))
                } else {
                    Some(Box::new(TermQuery::new(Term::from_field_text(field, t), IndexRecordOption::WithFreqs)))
                }
            }
            _ => {
                let terms: Vec<(usize, Term)> =
                    toks.iter().enumerate().map(|(k, t)| (k, Term::from_field_text(field, t))).collect();
                Some(Box::new(PhraseQuery::new_with_offset(terms)))
            }
        }
    }
}

fn collect_files(base: &str, nodes: Vec<ScanNode>, cfg: &ContentCfg, out: &mut Vec<FileItem>) {
    let mut stack = vec![(base.to_string(), nodes)];
    while let Some((dir, kids)) = stack.pop() {
        for k in kids {
            let p = join_path(&dir, &k.name);
            if k.is_dir {
                if !k.children.is_empty() {
                    stack.push((p, k.children));
                }
                continue;
            }
            if k.is_link || k.cloud || k.size == 0 || k.size > cfg.max_bytes {
                continue;
            }
            let ext = fold(ext_of(&k.name));
            if cfg.exts.contains(&ext) {
                out.push(FileItem { path: p, ext, mtime: k.mtime, size: k.size });
            }
        }
    }
}

struct ContentQuery {
    words: Vec<String>,
    not_words: Vec<String>,
    exts: Vec<String>,
}

impl ContentQuery {
    fn parse(s: &str) -> Self {
        let mut cq = ContentQuery { words: Vec::new(), not_words: Vec::new(), exts: Vec::new() };
        for (neg, text, _quoted) in split_tokens(s) {
            let t = fold(&text);
            let t = t.trim();
            if t.is_empty() {
                continue;
            }
            if let Some(e) = t.strip_prefix("ext:") {
                for x in e.split([';', ',', '|']) {
                    let x = x.trim().trim_start_matches("*.").trim_start_matches('.');
                    if !x.is_empty() {
                        cq.exts.push(x.to_string());
                    }
                }
                continue;
            }
            if neg {
                cq.not_words.push(t.to_string());
            } else {
                cq.words.push(t.to_string());
            }
        }
        cq
    }
}

fn highlighter(cq: &ContentQuery) -> Option<Regex> {
    let mut alts: Vec<String> = Vec::new();
    for w in &cq.words {
        let w = w.trim_end_matches('*');
        if w.is_empty() {
            continue;
        }
        alts.push(w.to_string());
        alts.extend(w.split_whitespace().map(String::from));
        let toks = tokenize(w);
        if toks.len() > 1 {
            alts.extend(toks.into_iter().filter(|t| !t.chars().any(is_cjk)));
        }
    }
    alts.retain(|a| !a.is_empty());
    alts.sort_by_key(|a| std::cmp::Reverse(a.len()));
    alts.dedup();
    if alts.is_empty() {
        return None;
    }
    let pat = alts.iter().map(|a| regex::escape(a)).collect::<Vec<_>>().join("|");
    RegexBuilder::new(&pat).case_insensitive(true).size_limit(1 << 22).build().ok()
}

fn back_chars(text: &str, pos: usize, n: usize) -> usize {
    text[..pos].char_indices().rev().nth(n.saturating_sub(1)).map(|(i, _)| i).unwrap_or(0)
}

fn fwd_chars(text: &str, from: usize, n: usize) -> usize {
    text[from..].char_indices().nth(n).map(|(i, _)| from + i).unwrap_or(text.len())
}

fn push_seg(segs: &mut Vec<Seg>, s: &str, h: bool) {
    let mut t = String::with_capacity(s.len());
    let mut ws = false;
    for c in s.chars() {
        if c.is_whitespace() || c.is_control() {
            if !ws {
                t.push(' ');
            }
            ws = true;
        } else {
            t.push(c);
            ws = false;
        }
    }
    if !t.is_empty() {
        segs.push(Seg { t, h });
    }
}

/// A short excerpt around the first match, split into highlighted / plain segments.
fn snippet(text: &str, re: Option<&Regex>) -> Vec<Seg> {
    const BEFORE: usize = 48;
    const LEN: usize = 220;
    let first = re.and_then(|r| r.find(text));
    let (start, end) = match first {
        Some(m) => {
            let s = back_chars(text, m.start(), BEFORE);
            (s, fwd_chars(text, s, LEN).max(m.end()))
        }
        None => (0, fwd_chars(text, 0, LEN)),
    };
    let window = &text[start..end];
    let mut segs = Vec::new();
    if start > 0 {
        segs.push(Seg { t: "… ".into(), h: false });
    }
    let mut last = 0;
    if let Some(r) = re {
        for m in r.find_iter(window) {
            if m.start() > last {
                push_seg(&mut segs, &window[last..m.start()], false);
            }
            push_seg(&mut segs, m.as_str(), true);
            last = m.end();
        }
    }
    if last < window.len() {
        push_seg(&mut segs, &window[last..], false);
    }
    if end < text.len() {
        segs.push(Seg { t: " …".into(), h: false });
    }
    segs
}

// ---- manifest ------------------------------------------------------------------------------

const MANIFEST_MAGIC: &[u8; 8] = b"OMFMAN01";

struct Manifest {
    map: HashMap<String, (i64, u64)>,
    path: PathBuf,
    dirty: bool,
}

impl Manifest {
    fn load(path: &Path) -> Self {
        let map = Self::read(path).unwrap_or_default();
        Manifest { map, path: path.to_path_buf(), dirty: false }
    }

    fn read(path: &Path) -> std::io::Result<HashMap<String, (i64, u64)>> {
        let mut r = BufReader::new(std::fs::File::open(path)?);
        let mut magic = [0u8; 8];
        r.read_exact(&mut magic)?;
        if &magic != MANIFEST_MAGIC {
            return Err(std::io::Error::other("bad manifest"));
        }
        let mut b8 = [0u8; 8];
        r.read_exact(&mut b8)?;
        let n = u64::from_le_bytes(b8) as usize;
        let mut map = HashMap::with_capacity(n.min(10_000_000));
        let mut b4 = [0u8; 4];
        for _ in 0..n {
            r.read_exact(&mut b4)?;
            let len = u32::from_le_bytes(b4) as usize;
            if len > 1 << 16 {
                return Err(std::io::Error::other("bad manifest entry"));
            }
            let mut s = vec![0u8; len];
            r.read_exact(&mut s)?;
            r.read_exact(&mut b8)?;
            let mtime = i64::from_le_bytes(b8);
            r.read_exact(&mut b8)?;
            let size = u64::from_le_bytes(b8);
            map.insert(String::from_utf8_lossy(&s).into_owned(), (mtime, size));
        }
        Ok(map)
    }

    fn save(&mut self) {
        if !self.dirty {
            return;
        }
        let tmp = self.path.with_extension("tmp");
        let res = (|| -> std::io::Result<()> {
            let mut w = BufWriter::new(std::fs::File::create(&tmp)?);
            w.write_all(MANIFEST_MAGIC)?;
            w.write_all(&(self.map.len() as u64).to_le_bytes())?;
            for (k, (m, s)) in &self.map {
                w.write_all(&(k.len() as u32).to_le_bytes())?;
                w.write_all(k.as_bytes())?;
                w.write_all(&m.to_le_bytes())?;
                w.write_all(&s.to_le_bytes())?;
            }
            w.flush()?;
            drop(w);
            std::fs::rename(&tmp, &self.path)
        })();
        match res {
            Ok(()) => self.dirty = false,
            Err(e) => logln!("본문 색인 목록 저장 실패: {e}"),
        }
    }

    fn get(&self, p: &str) -> Option<(i64, u64)> {
        self.map.get(p).copied()
    }
    fn insert(&mut self, p: String, mtime: i64, size: u64) {
        self.map.insert(p, (mtime, size));
        self.dirty = true;
    }
    fn remove(&mut self, p: &str) -> bool {
        let r = self.map.remove(p).is_some();
        self.dirty |= r;
        r
    }
    fn clear(&mut self) {
        self.map.clear();
        self.dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait_idle(svc: &ContentService) {
        let t0 = Instant::now();
        std::thread::sleep(Duration::from_millis(300));
        while svc.busy.load(Ordering::SeqCst) || svc.progress().indexing || !svc.pending.lock().is_empty() {
            assert!(t0.elapsed() < Duration::from_secs(60), "indexing timed out");
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_millis(300));
    }

    fn names(svc: &ContentService, q: &str) -> Vec<String> {
        let mut v: Vec<String> = svc.search(q, 0, 50).unwrap().hits.into_iter().map(|h| h.name).collect();
        v.sort();
        v
    }

    fn make_docx(path: &Path, text: &str) {
        let f = std::fs::File::create(path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts: zip::write::SimpleFileOptions = zip::write::SimpleFileOptions::default();
        z.start_file("word/document.xml", opts).unwrap();
        write!(z, "<w:document><w:body><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:body></w:document>").unwrap();
        z.finish().unwrap();
    }

    #[test]
    fn index_search_and_update() {
        let base = std::env::temp_dir().join(format!("omf_content_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let docs = base.join("docs");
        std::fs::create_dir_all(docs.join("node_modules")).unwrap();
        std::fs::write(docs.join("plan.txt"), "2025년 연구개발 사업계획서를 작성합니다.\nBudget review").unwrap();
        let (euc, _, _) = encoding_rs::EUC_KR.encode("예산 집행 내역 보고서입니다. 담당자 확인 바랍니다.");
        std::fs::write(docs.join("legacy.csv"), &euc).unwrap();
        std::fs::write(docs.join("node_modules").join("x.txt"), "사업계획서").unwrap();
        make_docx(&docs.join("report.docx"), "AI 모델 성능 평가 보고서");

        let root = crate::util::normalize_root(&docs.to_string_lossy()).unwrap();
        let cfg = ContentCfg {
            enabled: true,
            roots: vec![root],
            exclude: vec!["node_modules".into()],
            exts: ["txt", "csv", "docx"].iter().map(|s| s.to_string()).collect(),
            max_bytes: 10 << 20,
        };
        let svc = ContentService::open(&base.join("index"), base.join("manifest.bin"), cfg.clone()).unwrap();
        svc.start().unwrap();
        svc.sync();
        wait_idle(&svc);

        assert_eq!(svc.num_docs(), 3);
        assert_eq!(names(&svc, "사업계획서"), vec!["plan.txt"]);
        assert_eq!(names(&svc, "계획"), vec!["plan.txt"]);
        assert_eq!(names(&svc, "보고서"), vec!["legacy.csv", "report.docx"]);
        assert_eq!(names(&svc, "보고서 !예산"), vec!["report.docx"]);
        assert_eq!(names(&svc, "보고서 ext:docx"), vec!["report.docx"]);
        assert_eq!(names(&svc, "\"성능 평가\""), vec!["report.docx"]);
        assert_eq!(names(&svc, "budget"), vec!["plan.txt"]);
        assert_eq!(names(&svc, "budg*"), vec!["plan.txt"]);
        assert_eq!(names(&svc, "집"), vec!["legacy.csv"]);
        assert!(names(&svc, "없는단어").is_empty());

        let hit = svc.search("\"예산 집행\"", 0, 5).unwrap().hits.remove(0);
        assert!(hit.snippet.iter().any(|s| s.h && s.t == "예산 집행"), "{:?}", hit.snippet);

        // Watcher-driven update: modify, add, delete.
        std::thread::sleep(Duration::from_millis(1100));
        std::fs::write(docs.join("plan.txt"), "변경된 내용: 회의록").unwrap();
        std::fs::write(docs.join("new.txt"), "새 문서 회의록").unwrap();
        std::fs::remove_file(docs.join("legacy.csv")).unwrap();
        svc.notify_changes(&[docs.join("plan.txt"), docs.join("new.txt"), docs.join("legacy.csv")]);
        wait_idle(&svc);
        assert_eq!(names(&svc, "회의록"), vec!["new.txt", "plan.txt"]);
        assert!(names(&svc, "사업계획서").is_empty());
        assert!(names(&svc, "예산").is_empty());

        svc.shutdown();
        drop(svc);

        // Restart: the manifest prevents re-indexing unchanged files.
        let svc2 = ContentService::open(&base.join("index"), base.join("manifest.bin"), cfg).unwrap();
        assert_eq!(svc2.num_docs(), 3);
        assert_eq!(names(&svc2, "회의록"), vec!["new.txt", "plan.txt"]);
        drop(svc2);
        std::fs::remove_dir_all(&base).ok();
    }
}
