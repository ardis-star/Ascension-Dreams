#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod commands;
mod db;
mod injector;
mod manager;
mod memory;
mod router;
mod vault;
mod watchdog;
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
            if let Err(error) = database.mirror_manager_hdd() {
                tracing::warn!(error = %error, "could not mirror the Manager HDD");
            }
            let provider_router = router::ProviderRouter::new(database.clone())?;
            app.manage(commands::AppState {
                db: database.clone(),
                router: provider_router.clone(),
                tts: std::sync::Arc::new(std::sync::Mutex::new(None)),
                manager_cancel: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            });

            let app_handle = app.handle().clone();
            let worker_db = database.clone();
            tauri::async_runtime::spawn(async move {
                worker::run_scheduler(worker_db, provider_router, app_handle).await;
            });

            // Lightweight fleet health monitor: retires expired cooldowns so
            // standby capacity returns to the pool without a manual nudge.
            let watchdog_db = database.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
                    let db = watchdog_db.clone();
                    let tick = tokio::task::spawn_blocking(move || watchdog::health_tick(&db)).await;
                    match tick {
                        Ok(Ok(cleared)) if cleared > 0 => tracing::info!(cleared, "fleet watchdog retired expired cooldowns"),
                        Ok(Err(error)) => tracing::warn!(error = %error, "fleet watchdog health tick failed"),
                        Err(error) => tracing::warn!(error = %error, "fleet watchdog health tick join failed"),
                        _ => {}
                    }
                }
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
            commands::update_ai_identity,
            commands::test_ai_unit,
            commands::create_team,
            commands::rename_team,
            commands::create_task,
            commands::move_task,
            commands::assign_task,
            commands::delete_task,
            commands::retry_task,
            commands::send_ops_message,
            commands::scan_workspace_brain,
            commands::scan_and_store_workspace_brain,
            commands::save_workspace_memory,
            commands::save_shared_todo,
            commands::update_shared_todo,
            commands::delete_shared_todo,
            commands::escalate_shared_todo,
            commands::save_team_profile,
            commands::save_injection,
            commands::set_injection_enabled,
            commands::delete_injection,
            commands::set_skill_pinned,
            commands::scan_skills,
            commands::set_ai_tier,
            commands::fleet_action,
            commands::set_manager_slot,
            commands::send_manager_message,
            commands::get_manager_chat_messages,
            commands::create_manager_chat_session,
            commands::rename_manager_chat_session,
            commands::delete_manager_chat_session,
            commands::delete_manager_chat_message,
            commands::clear_manager_chat_session,
            commands::stop_manager_turn,
            commands::save_hdd_entry,
            commands::delete_hdd_entry,
            commands::clear_manager_chat,
            commands::start_ptt_recording,
            commands::stop_ptt_recording,
            commands::stop_ptt_and_transcribe,
            commands::speak_text,
            commands::speak_call_turn,
            commands::stop_tts_playback,
            commands::manager_call_turn,
            commands::complete_meeting,
            commands::leave_meeting
        ])
        .run(tauri::generate_context!())
        .expect("error while running Ascension Dreams");
}
