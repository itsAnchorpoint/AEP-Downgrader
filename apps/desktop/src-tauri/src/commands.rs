use crate::engine;
use crate::inspect;
use crate::models::*;
use crate::operations::Operations;
use std::path::Path;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_opener::OpenerExt;

const PROGRESS_EVENT: &str = "convert://progress";

#[tauri::command]
pub async fn inspect_paths(paths: Vec<String>) -> Result<Vec<FileInfo>, String> {
    // File reads can be slow on network or spinning disks: keep them off the main thread.
    tauri::async_runtime::spawn_blocking(move || inspect::inspect_paths(&paths))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn list_targets() -> Vec<TargetInfo> {
    engine::list_targets()
}

#[tauri::command]
pub async fn preflight(path: String, target: u32) -> Result<Preflight, String> {
    tauri::async_runtime::spawn_blocking(move || engine::preflight(&path, target))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn convert(
    app: AppHandle,
    jobs: Vec<Job>,
    options: OutputOptions,
    protected_sources: Vec<String>,
) -> Result<(), &'static str> {
    app.state::<Operations>().begin_batch()?;
    tauri::async_runtime::spawn_blocking(move || {
        let operations = app.state::<Operations>();
        let emit = |event: ProgressEvent| {
            let _ = app.emit(PROGRESS_EVENT, event);
        };
        for job in &jobs {
            emit(ProgressEvent {
                id: job.id.clone(),
                state: ProgressState::Queued,
                output_path: None,
                error_code: None,
            });
        }
        engine::run_batch(
            jobs,
            &options,
            &protected_sources,
            &operations.cancel,
            &emit,
        );
        if operations.finish_batch() {
            app.exit(0);
        }
    });
    Ok(())
}

/// Stops the running batch after the files that are converting now.
#[tauri::command]
pub fn cancel_conversion(operations: State<'_, Operations>) {
    operations.cancel.store(true, Ordering::Relaxed);
}

#[tauri::command]
pub fn reveal_in_folder(app: AppHandle, path: String) -> Result<(), String> {
    // Fall back to the nearest existing parent if the file has since been moved or deleted.
    let mut target = Path::new(&path);
    while !target.exists() {
        target = target.parent().ok_or("path does not exist")?;
    }
    app.opener()
        .reveal_item_in_dir(target)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn system_info() -> SystemInfo {
    SystemInfo {
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_info_names_the_build_target() {
        let info = system_info();
        assert_eq!(info.os, std::env::consts::OS);
        assert!(!info.arch.is_empty());
    }
}
