//! Engine: settings, both indexes, the file-system watcher and status reporting.

use crate::config::Settings;
use crate::content::{ContentCfg, ContentService};
use crate::files::{FileCfg, FileService};
use crate::logln;
use crate::util::normalize_roots;
use notify::{RecursiveMode, Watcher};
use parking_lot::{Mutex, RwLock};
use serde::Serialize;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Weak};
use std::time::{Duration, Instant};

/// How often live changes are written to the file-name cache. Every save rewrites the whole file
/// (about 300 MB for 4M entries) and a system drive changes constantly, so this stays rare. After
/// a crash the startup scan finds whatever was not saved.
const SAVE_EVERY: Duration = Duration::from_secs(30 * 60);

pub type Emit = Box<dyn Fn(&Status) + Send + Sync>;

#[derive(Serialize, Clone, PartialEq, Default, Debug)]
pub struct Status {
    pub platform: &'static str,
    pub files: usize,
    pub dirs: usize,
    pub scanning: bool,
    pub scanned: usize,
    pub epoch: u64,
    pub files_version: u64,
    pub content_enabled: bool,
    pub content_docs: u64,
    pub content_indexing: bool,
    pub content_phase: String,
    pub content_done: usize,
    pub content_total: usize,
    pub content_version: u64,
    pub content_error: Option<String>,
}

pub struct Engine {
    pub data_dir: PathBuf,
    settings_path: PathBuf,
    settings: RwLock<Settings>,
    pub files: Arc<FileService>,
    pub content: Option<Arc<ContentService>>,
    content_error: Option<String>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    watch_tx: Mutex<mpsc::Sender<PathBuf>>,
    stop: AtomicBool,
}

fn file_cfg(s: &Settings) -> FileCfg {
    FileCfg { roots: normalize_roots(&s.file_roots), exclude: s.exclude.clone() }
}

fn content_cfg(s: &Settings) -> ContentCfg {
    ContentCfg {
        enabled: s.content_enabled,
        roots: normalize_roots(&s.content_roots),
        exclude: s.content_exclude.clone(),
        exts: s.normalized_extensions().into_iter().collect(),
        max_bytes: s.max_content_file_mb.max(1) * 1024 * 1024,
    }
}

impl Engine {
    pub fn start(data_dir: PathBuf, emit: Emit) -> Arc<Engine> {
        let _ = std::fs::create_dir_all(&data_dir);
        crate::logger::init(&data_dir.join("ohmyfile.log"));
        logln!("OhMyFile 시작 (데이터: {})", data_dir.display());

        let settings_path = data_dir.join("settings.json");
        let settings = Settings::load_or_default(&settings_path);
        if !settings_path.exists() {
            let _ = settings.save(&settings_path);
        }

        let files = FileService::new(data_dir.join("files.idx"), file_cfg(&settings));
        let (content, content_error) =
            match ContentService::open(&data_dir.join("content"), data_dir.join("content.manifest"), content_cfg(&settings)) {
                Ok(c) => match c.start() {
                    Ok(()) => (Some(c), None),
                    Err(e) => (None, Some(format!("본문 색인을 시작하지 못했습니다 (다른 OhMyFile이 실행 중인가요?): {e}"))),
                },
                Err(e) => (None, Some(format!("본문 색인을 열지 못했습니다: {e}"))),
            };
        if let Some(e) = &content_error {
            logln!("{e}");
        }

        let (tx, rx) = mpsc::channel();
        let eng = Arc::new(Engine {
            data_dir,
            settings_path,
            settings: RwLock::new(settings.clone()),
            files,
            content,
            content_error,
            watcher: Mutex::new(None),
            watch_tx: Mutex::new(tx),
            stop: AtomicBool::new(false),
        });

        eng.files.start_async(settings.rescan_on_startup);
        if let Some(c) = &eng.content {
            c.sync();
        }
        eng.restart_watcher();

        let weak = Arc::downgrade(&eng);
        std::thread::Builder::new().name("omf-dispatch".into()).spawn(move || dispatch_loop(rx, weak)).ok();
        let weak = Arc::downgrade(&eng);
        std::thread::Builder::new().name("omf-status".into()).spawn(move || status_loop(weak, emit)).ok();
        eng
    }

    pub fn settings(&self) -> Settings {
        self.settings.read().clone()
    }

    pub fn content_error(&self) -> Option<String> {
        self.content_error.clone()
    }

    pub fn status(&self) -> Status {
        let (files, dirs) = self.files.counts();
        let mut st = Status {
            platform: crate::util::platform(),
            files,
            dirs,
            scanning: self.files.is_scanning(),
            scanned: self.files.scanned(),
            epoch: self.files.epoch(),
            files_version: self.files.version(),
            content_error: self.content_error.clone(),
            ..Default::default()
        };
        if let Some(c) = &self.content {
            let p = c.progress();
            st.content_enabled = c.enabled();
            st.content_docs = c.num_docs();
            st.content_indexing = p.indexing;
            st.content_phase = p.phase;
            st.content_done = p.done;
            st.content_total = p.total;
            st.content_version = c.version();
        }
        st
    }

    pub fn apply_settings(&self, new: Settings) -> Result<Settings, String> {
        let old = self.settings();
        new.save(&self.settings_path).map_err(|e| format!("설정을 저장하지 못했습니다: {e}"))?;
        *self.settings.write() = new.clone();
        let files_changed = file_cfg(&old) != file_cfg(&new);
        let content_changed = old.content_enabled != new.content_enabled
            || old.content_roots != new.content_roots
            || old.content_exclude != new.content_exclude
            || old.normalized_extensions() != new.normalized_extensions()
            || old.max_content_file_mb != new.max_content_file_mb;
        if files_changed {
            self.files.set_cfg(file_cfg(&new));
            self.files.rescan_async();
        }
        if let Some(c) = &self.content {
            c.set_cfg(content_cfg(&new));
            if content_changed {
                c.sync();
            }
        }
        if files_changed || content_changed || old.watch_changes != new.watch_changes {
            self.restart_watcher();
        }
        logln!("설정 저장 (파일 재스캔: {files_changed}, 본문 재동기화: {content_changed})");
        Ok(new)
    }

    pub fn rescan_files(&self) {
        self.files.rescan_async();
    }

    pub fn rebuild_content(&self) {
        if let Some(c) = &self.content {
            c.rebuild();
        }
    }

    pub fn restart_watcher(&self) {
        let s = self.settings();
        let mut guard = self.watcher.lock();
        *guard = None;
        if !s.watch_changes {
            return;
        }
        let tx = self.watch_tx.lock().clone();
        let ignore = self.data_dir.clone();
        let handler = move |res: notify::Result<notify::Event>| {
            if let Ok(ev) = res {
                if matches!(ev.kind, notify::EventKind::Access(_)) {
                    return;
                }
                for p in ev.paths {
                    if !p.starts_with(&ignore) {
                        let _ = tx.send(p);
                    }
                }
            }
        };
        let mut w = match notify::recommended_watcher(handler) {
            Ok(w) => w,
            Err(e) => {
                logln!("변경 감지를 시작하지 못했습니다: {e}");
                return;
            }
        };
        let mut roots = s.file_roots.clone();
        if s.content_enabled {
            roots.extend(s.content_roots.iter().cloned());
        }
        for r in normalize_roots(&roots) {
            if let Err(e) = w.watch(Path::new(&r), RecursiveMode::Recursive) {
                logln!("변경 감지 실패 ({r}): {e}");
            }
        }
        *guard = Some(w);
    }

    pub fn shutdown(&self) {
        if self.stop.swap(true, Ordering::SeqCst) {
            return;
        }
        logln!("종료 중…");
        *self.watcher.lock() = None;
        self.files.cancel_scan();
        // Only when changed: closing before the cache has loaded must not replace it with an empty index.
        self.files.save_if_dirty();
        if let Some(c) = &self.content {
            c.shutdown();
        }
        logln!("종료");
    }
}

/// Batch watcher events (400 ms windows) and hand them to both indexes.
fn dispatch_loop(rx: mpsc::Receiver<PathBuf>, eng: Weak<Engine>) {
    loop {
        let Ok(first) = rx.recv() else { return };
        let mut set: HashSet<PathBuf> = HashSet::new();
        set.insert(first);
        let deadline = Instant::now() + Duration::from_millis(400);
        loop {
            let now = Instant::now();
            if now >= deadline || set.len() >= 200_000 {
                break;
            }
            match rx.recv_timeout(deadline - now) {
                Ok(p) => {
                    set.insert(p);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
        let Some(eng) = eng.upgrade() else { return };
        if eng.stop.load(Ordering::SeqCst) {
            return;
        }
        let paths: Vec<PathBuf> = set.into_iter().collect();
        if let Some(c) = &eng.content {
            c.notify_changes(&paths);
        }
        eng.files.apply_changes(paths);
    }
}

fn status_loop(eng: Weak<Engine>, emit: Emit) {
    let mut last: Option<Status> = None;
    let mut last_save = Instant::now();
    loop {
        std::thread::sleep(Duration::from_millis(300));
        let Some(e) = eng.upgrade() else { return };
        if e.stop.load(Ordering::SeqCst) {
            return;
        }
        let st = e.status();
        if last.as_ref() != Some(&st) {
            emit(&st);
            last = Some(st);
        }
        if last_save.elapsed() > SAVE_EVERY {
            e.files.save_if_dirty();
            last_save = Instant::now();
        }
    }
}
