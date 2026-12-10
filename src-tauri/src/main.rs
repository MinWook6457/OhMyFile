// Hide the console window on Windows release builds.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use ohmyfile_core::config::Settings;
use ohmyfile_core::content::ContentResp;
use ohmyfile_core::engine::{Engine, Status};
use ohmyfile_core::files::{RowsResp, SearchResp};
use ohmyfile_core::logln;
use parking_lot::Mutex;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_updater::{Update, UpdaterExt};

struct AppState(Arc<Engine>);

/// The update found by the last `check_update`, kept until the user installs it.
struct PendingUpdate(Mutex<Option<Update>>);

type R<T> = Result<T, String>;

#[tauri::command(async)]
fn search_files(state: State<'_, AppState>, query: String, sort: String, desc: bool) -> R<SearchResp> {
    Ok(state.0.files.search(&query, &sort, desc))
}

#[tauri::command(async)]
fn get_rows(state: State<'_, AppState>, id: u64, offset: usize, limit: usize) -> R<RowsResp> {
    Ok(state.0.files.rows(id, offset, limit.min(2000)))
}

#[tauri::command(async)]
fn search_content(state: State<'_, AppState>, query: String, offset: usize, limit: usize) -> R<ContentResp> {
    match &state.0.content {
        Some(c) => c.search(&query, offset, limit.clamp(1, 500)).map_err(|e| e.to_string()),
        None => Err(state.0.content_error().unwrap_or_else(|| "본문 색인을 사용할 수 없습니다".into())),
    }
}

#[tauri::command(async)]
fn get_status(state: State<'_, AppState>) -> R<Status> {
    Ok(state.0.status())
}

#[tauri::command(async)]
fn get_settings(state: State<'_, AppState>) -> R<Settings> {
    Ok(state.0.settings())
}

#[tauri::command(async)]
fn default_settings() -> R<Settings> {
    Ok(Settings::default())
}

#[tauri::command(async)]
fn save_settings(state: State<'_, AppState>, settings: Settings) -> R<Settings> {
    state.0.apply_settings(settings)
}

#[tauri::command(async)]
fn rescan_files(state: State<'_, AppState>) -> R<()> {
    state.0.rescan_files();
    Ok(())
}

#[tauri::command(async)]
fn rebuild_content(state: State<'_, AppState>) -> R<()> {
    state.0.rebuild_content();
    Ok(())
}

#[tauri::command(async)]
fn open_path(path: String) -> R<()> {
    opener::open(&path).map_err(|e| format!("열 수 없습니다: {e}"))
}

#[tauri::command(async)]
fn reveal_path(path: String) -> R<()> {
    opener::reveal(&path).map_err(|e| format!("폴더를 열 수 없습니다: {e}"))
}

#[tauri::command(async)]
fn list_fonts() -> Vec<ohmyfile_core::fonts::FontFamily> {
    ohmyfile_core::fonts::families().to_vec()
}

#[tauri::command]
fn app_version(app: AppHandle) -> String {
    app.package_info().version.to_string()
}

#[derive(Serialize)]
struct UpdateInfo {
    version: String,
    current: String,
    notes: Option<String>,
}

#[tauri::command]
async fn check_update(app: AppHandle, pending: State<'_, PendingUpdate>) -> R<Option<UpdateInfo>> {
    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| format!("업데이트를 확인하지 못했습니다: {e}"))?;
    let info = update.as_ref().map(|u| UpdateInfo {
        version: u.version.clone(),
        current: u.current_version.clone(),
        notes: u.body.clone(),
    });
    if let Some(i) = &info {
        logln!("새 버전 발견: {} (현재 {})", i.version, i.current);
    }
    *pending.0.lock() = update;
    Ok(info)
}

#[derive(Clone, Serialize)]
struct UpdateProgress {
    done: u64,
    total: Option<u64>,
}

/// Download (signature-verified), stop the engine so the index is saved, then install.
/// Windows: the installer takes over and relaunches the app. macOS: restart into the new bundle.
#[tauri::command]
async fn install_update(app: AppHandle, pending: State<'_, PendingUpdate>, state: State<'_, AppState>) -> R<bool> {
    let update = pending.0.lock().take().ok_or("확인된 업데이트가 없습니다")?;
    let emitter = app.clone();
    let mut done = 0u64;
    let bytes = update
        .download(
            move |chunk, total| {
                done += chunk as u64;
                let _ = emitter.emit("update-progress", UpdateProgress { done, total });
            },
            || {},
        )
        .await
        .map_err(|e| format!("업데이트를 내려받지 못했습니다: {e}"))?;
    if std::env::var_os("OHMYFILE_UPDATE_DRY_RUN").is_some() {
        logln!("업데이트 {} 내려받기·서명 확인 완료 (설치 생략)", update.version);
        return Ok(false);
    }
    logln!("업데이트 {} 설치", update.version);
    state.0.shutdown();
    update.install(bytes).map_err(|e| format!("업데이트를 설치하지 못했습니다: {e}"))?;
    app.restart();
}

fn data_dir(app: &tauri::App) -> PathBuf {
    if let Ok(d) = std::env::var("OHMYFILE_DATA_DIR") {
        if !d.trim().is_empty() {
            return PathBuf::from(d);
        }
    }
    // %LOCALAPPDATA%\com.ohmyfile.desktop on Windows: kept apart from the per-user install
    // folder (%LOCALAPPDATA%\OhMyFile) so updates and uninstalls never touch the index.
    app.path()
        .app_local_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir().join("com.ohmyfile.desktop"))
}

fn main() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(PendingUpdate(Mutex::new(None)))
        .setup(|app| {
            let handle = app.handle().clone();
            let engine = Engine::start(
                data_dir(app),
                Box::new(move |st: &Status| {
                    let _ = handle.emit("status", st);
                }),
            );
            app.manage(AppState(engine));
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            search_files,
            get_rows,
            search_content,
            get_status,
            get_settings,
            default_settings,
            save_settings,
            rescan_files,
            rebuild_content,
            open_path,
            reveal_path,
            list_fonts,
            app_version,
            check_update,
            install_update,
        ])
        .build(tauri::generate_context!())
        .expect("OhMyFile을 시작하지 못했습니다");

    app.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            if let Some(st) = handle.try_state::<AppState>() {
                st.0.shutdown();
            }
        }
    });
}
