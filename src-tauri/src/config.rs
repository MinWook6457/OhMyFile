//! User settings, persisted as JSON in the data directory.

use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Folders whose file and folder names are indexed.
    pub file_roots: Vec<String>,
    /// Folder names (anywhere) or absolute paths to skip for name indexing.
    pub exclude: Vec<String>,
    pub content_enabled: bool,
    /// Folders whose documents are full-text indexed.
    pub content_roots: Vec<String>,
    /// Folder names or absolute paths to skip for content indexing.
    pub content_exclude: Vec<String>,
    pub content_extensions: Vec<String>,
    pub max_content_file_mb: u64,
    pub rescan_on_startup: bool,
    pub watch_changes: bool,
}

impl Default for Settings {
    fn default() -> Self {
        let mut content_roots = Vec::new();
        for d in [dirs::desktop_dir(), dirs::document_dir(), dirs::download_dir()].into_iter().flatten() {
            if d.is_dir() {
                content_roots.push(d.to_string_lossy().into_owned());
            }
        }
        let exclude: Vec<&str> = if cfg!(windows) {
            vec!["$Recycle.Bin", "System Volume Information", "$WinREAgent", "$SysReset", "Config.Msi"]
        } else {
            vec![".Trash", ".Spotlight-V100", ".fseventsd", ".DocumentRevisions-V100", ".TemporaryItems", ".MobileBackups"]
        };
        let content_exclude = [
            "node_modules", ".git", ".svn", ".hg", "__pycache__", ".venv", "venv", ".idea", ".gradle", ".cache",
            "target", "AppData", "Library", "$Recycle.Bin",
        ];
        Settings {
            file_roots: crate::util::default_file_roots(),
            exclude: exclude.into_iter().map(String::from).collect(),
            content_enabled: true,
            content_roots,
            content_exclude: content_exclude.into_iter().map(String::from).collect(),
            content_extensions: crate::extract::default_extensions(),
            max_content_file_mb: 50,
            rescan_on_startup: true,
            watch_changes: true,
        }
    }
}

impl Settings {
    pub fn load_or_default(path: &Path) -> Settings {
        match std::fs::read_to_string(path) {
            // Notepad and PowerShell 5 save UTF-8 with a BOM.
            Ok(s) => match serde_json::from_str::<Settings>(s.trim_start_matches('\u{feff}')) {
                Ok(v) => v,
                Err(e) => {
                    crate::logln!("설정 파일을 읽지 못해 기본값을 씁니다: {e}");
                    let _ = std::fs::rename(path, path.with_extension("json.bad"));
                    Settings::default()
                }
            },
            Err(_) => Settings::default(),
        }
    }

    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let json = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(tmp, path)
    }

    /// Extensions as lowercase strings without dots.
    pub fn normalized_extensions(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .content_extensions
            .iter()
            .map(|e| e.trim().trim_start_matches("*.").trim_start_matches('.').to_lowercase())
            .filter(|e| !e.is_empty())
            .collect();
        v.sort();
        v.dedup();
        v
    }
}
