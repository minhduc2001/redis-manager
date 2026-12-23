mod redis_client;
mod commands;
mod secrets;
mod conn_options;
mod ssh_tunnel;
mod secret_binding;
#[cfg(test)]
mod test_support;

/// The app installs a native-dialog confirmer; tests install their own.
pub use secrets::RebindConfirmer;

use redis_client::RedisState;
use commands::connection::*;
use commands::keys::*;
use commands::bullmq::*;
use commands::analysis::{cancel_memory_analysis, get_memory_analysis_result, start_memory_analysis, AnalysisState};
use commands::streams::{get_stream_entries, stream_add, stream_delete};

/// Managed state and the command handler: every command the webview can invoke.
/// Public so the IPC tests (`tests/qa_ipc.rs`) drive exactly the same handler.
pub fn with_commands<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    builder
        .manage(RedisState::new())
        .manage(AnalysisState::default())
        .invoke_handler(tauri::generate_handler![
            connect_redis,
            disconnect_redis,
            set_active_connection,
            rename_connection,
            set_read_only,
            get_connections,
            test_connection,
            get_server_info,
            scan_keys,
            search_keys,
            get_key_detail,
            set_key_value,
            set_hash_field,
            rename_hash_field,
            delete_keys,
            rename_key,
            set_key_ttl,
            delete_hash_field,
            add_list_item,
            set_list_item,
            delete_list_item,
            add_set_member,
            delete_set_member,
            add_zset_member,
            delete_zset_member,
            create_key,
            execute_command,
            bullmq_discover,
            bullmq_queue_counts,
            bullmq_list_jobs,
            bullmq_get_job,
            bullmq_retry_job,
            bullmq_promote_job,
            bullmq_remove_job,
            bullmq_set_paused,
            bullmq_clean,
            get_stream_entries,
            stream_add,
            stream_delete,
            start_memory_analysis,
            cancel_memory_analysis,
            get_memory_analysis_result,
            secrets::secret_store,
            secrets::secret_delete,
            secrets::secret_copy,
            secrets::secret_exists,
            secrets::secret_bind_legacy,
            secrets::secret_rebind,
            // Connection layer: DB switcher, SSH host keys
            select_db,
            get_keyspace,
            ssh_forget_host_key,
        ])
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    with_commands(tauri::Builder::default())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        // Rust-side only (no webview permission): confirms moving a saved password.
        .plugin(tauri_plugin_dialog::init())
        .setup(|app| {
            use tauri::Manager;
            let handle = app.handle().clone();
            app.manage(secrets::RebindConfirmer::new(move |message| {
                use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
                let mut dialog = handle
                    .dialog()
                    .message(message)
                    .title("Use saved password for a new server?")
                    .kind(MessageDialogKind::Warning)
                    .buttons(MessageDialogButtons::OkCancelCustom("Use saved password".into(), "Cancel".into()));
                if let Some(main) = handle.get_webview_window("main") {
                    dialog = dialog.parent(&main);
                }
                dialog.blocking_show()
            }));
            if let Ok(dir) = app.path().app_config_dir() {
                ssh_tunnel::set_known_hosts_path(dir.join("ssh_known_hosts.json"));
            }
            #[cfg(desktop)]
            app.handle().plugin(tauri_plugin_updater::Builder::new().build())?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
