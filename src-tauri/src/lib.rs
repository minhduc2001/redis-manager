mod redis_client;
mod commands;
mod secrets;
mod conn_options;
mod ssh_tunnel;

use redis_client::RedisState;
use commands::connection::*;
use commands::keys::*;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_process::init())
        .setup(|app| {
            use tauri::Manager;
            if let Ok(dir) = app.path().app_config_dir() {
                ssh_tunnel::set_known_hosts_path(dir.join("ssh_known_hosts.json"));
            }
            #[cfg(desktop)]
            app.handle().plugin(tauri_plugin_updater::Builder::new().build())?;
            Ok(())
        })
        .manage(RedisState::new())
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
            secrets::secret_store,
            secrets::secret_delete,
            secrets::secret_copy,
            secrets::secret_exists,
            // Connection layer: DB switcher, SSH host keys
            select_db,
            get_keyspace,
            ssh_forget_host_key,
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
