#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod db;
mod router;
mod vault;
mod worker;

use std::{env, fs, path::PathBuf};
use tauri::Manager;

fn main() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .try_init();

    #[cfg(target_os = "linux")]
    {
        // This happens before Tauri threads or native WebKit initialization start.
        unsafe { env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1"); }
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            let app_data_dir = app.path().app_data_dir()?;
            fs::create_dir_all(&app_data_dir)?;
            let current_dir = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
            let legacy_db = current_dir.join("ascension_dreams.db");
            let database_path = if let Some(path) = env::var_os("ASCENSION_DB_PATH") {
                PathBuf::from(path)
            } else if legacy_db.is_file() {
                legacy_db
            } else {
                app_data_dir.join("ascension_dreams.db")
            };

            let database = db::Database::open(&database_path)?;
            match database.import_startup_key_file() {
                Ok(Some(report)) => tracing::info!(
                    imported = report.imported,
                    duplicates = report.duplicates,
                    wired_agents = report.wired_agents,
                    "one-time API-key import completed",
                ),
                Ok(None) => {}
                Err(error) => tracing::error!(error = %error, "one-time API-key import failed; the import file was left available for retry"),
            }
            let provider_router = router::ProviderRouter::new(database.clone())?;
            app.manage(commands::AppState { db: database.clone(), router: provider_router.clone() });

            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                worker::run_scheduler(database, provider_router, app_handle).await;
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            commands::get_snapshot,
            commands::save_profile,
            commands::reset_profile,
            commands::choose_project_folder,
            commands::set_project,
            commands::set_running,
            commands::detect_provider,
            commands::fetch_models,
            commands::bulk_import_keys,
            commands::add_agent,
            commands::remove_agent,
            commands::save_agent_prompt,
            commands::test_agent,
            commands::update_ai_unit,
            commands::test_ai_unit,
            commands::create_team,
            commands::rename_team,
            commands::create_task,
            commands::move_task,
            commands::assign_task,
            commands::delete_task,
            commands::retry_task,
            commands::send_ops_message
        ])
        .run(tauri::generate_context!())
        .expect("error while running Ascension Dreams");
}
