use crate::redis_client::{test_redis_connection, Auth, RedisState};
use crate::secrets;
use serde::Serialize;
use tauri::State;

#[derive(Serialize)]
pub struct ConnectionInfo {
    pub id: String,
    pub name: String,
    pub mode: String,
    pub url: String,
}

#[derive(Serialize)]
pub struct ServerInfo {
    pub version: String,
    pub mode: String,
    pub connected_clients: String,
    pub used_memory_human: String,
    pub total_keys: String,
    pub uptime_in_seconds: String,
    pub nodes: usize,
    pub ops_per_sec: String,
    pub role: String,
}

#[derive(Serialize)]
pub struct ConnectionTab {
    pub id: String,
    pub name: String,
    pub mode: String,
    pub is_active: bool,
    pub url: String,
}

#[tauri::command]
pub async fn connect_redis(
    state: State<'_, RedisState>,
    id: String,
    name: String,
    url: String,
    username: Option<String>,
    password: Option<String>,
    use_saved_password: Option<bool>,
) -> Result<ConnectionInfo, String> {
    // The UI never holds stored passwords: read it here from the OS keychain.
    let password = match password {
        Some(p) => Some(p),
        None if use_saved_password.unwrap_or(false) => secrets::read_async(id.clone()).await?,
        None => None,
    };
    let mode = state.connect(&id, &name, &url, Auth::new(username, password)).await?;
    Ok(ConnectionInfo { id, name, mode, url })
}

#[tauri::command]
pub async fn disconnect_redis(state: State<'_, RedisState>, id: String) -> Result<(), String> {
    state.disconnect(&id).await
}

#[tauri::command]
pub async fn set_active_connection(state: State<'_, RedisState>, id: String) -> Result<(), String> {
    state.set_active(&id).await
}

#[tauri::command]
pub async fn rename_connection(state: State<'_, RedisState>, id: String, name: String) -> Result<(), String> {
    state.rename(&id, &name).await;
    Ok(())
}

#[tauri::command]
pub async fn get_connections(state: State<'_, RedisState>) -> Result<Vec<ConnectionTab>, String> {
    Ok(state
        .get_connection_list()
        .await
        .into_iter()
        .map(|(id, name, mode, is_active, url)| ConnectionTab { id, name, mode, is_active, url })
        .collect())
}

/// Returns PING latency in milliseconds.
#[tauri::command]
pub async fn test_connection(
    url: String,
    username: Option<String>,
    password: Option<String>,
    saved_id: Option<String>,
) -> Result<u64, String> {
    let password = match (password, saved_id) {
        (Some(p), _) => Some(p),
        (None, Some(id)) => secrets::read_async(id).await?,
        (None, None) => None,
    };
    test_redis_connection(&url, &Auth::new(username, password)).await
}

fn info_field<'a>(info: &'a str, field: &str) -> Option<&'a str> {
    info.lines().find_map(|line| {
        line.strip_prefix(field)
            .and_then(|rest| rest.strip_prefix(':'))
            .map(|v| v.trim())
    })
}

#[tauri::command]
pub async fn get_server_info(state: State<'_, RedisState>) -> Result<ServerInfo, String> {
    let entry = state.get_active_entry().await?;
    let master_conns = state.get_master_connections().await?;
    let nodes = master_conns.len();

    let tasks = master_conns.into_iter().map(|(_addr, mut con)| async move {
        let mut pipe = redis::pipe();
        pipe.cmd("DBSIZE").cmd("INFO");
        match pipe.query_async::<(u64, String)>(&mut con).await {
            Ok((count, info)) => (count, Some(info)),
            Err(_) => {
                let count = redis::cmd("DBSIZE").query_async::<u64>(&mut con).await.unwrap_or(0);
                let info = redis::cmd("INFO").query_async::<String>(&mut con).await.ok();
                (count, info)
            }
        }
    });
    let results = futures::future::join_all(tasks).await;

    let mut total_keys: u64 = 0;
    let mut total_mem: u64 = 0;
    let mut total_clients: u64 = 0;
    let mut total_ops: u64 = 0;
    let mut first_info = String::new();

    for (count, info) in results {
        total_keys += count;
        if let Some(info) = info {
            let num = |f: &str| info_field(&info, f).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
            total_mem += num("used_memory");
            total_clients += num("connected_clients");
            total_ops += num("instantaneous_ops_per_sec");
            if first_info.is_empty() {
                first_info = info;
            }
        }
    }

    let field = |f: &str| info_field(&first_info, f).unwrap_or("N/A").to_string();

    Ok(ServerInfo {
        version: field("redis_version"),
        mode: entry.mode.clone(),
        connected_clients: total_clients.to_string(),
        used_memory_human: if total_mem > 0 { format_bytes_human(total_mem) } else { field("used_memory_human") },
        total_keys: total_keys.to_string(),
        uptime_in_seconds: field("uptime_in_seconds"),
        nodes,
        ops_per_sec: total_ops.to_string(),
        role: field("role"),
    })
}

fn format_bytes_human(bytes: u64) -> String {
    const K: f64 = 1024.0;
    let b = bytes as f64;
    if b >= K * K * K {
        format!("{:.2} GB", b / (K * K * K))
    } else if b >= K * K {
        format!("{:.2} MB", b / (K * K))
    } else if b >= K {
        format!("{:.1} KB", b / K)
    } else {
        format!("{} B", bytes)
    }
}

/// Toggle read-only (safe) mode on an open connection without reconnecting.
#[tauri::command]
pub async fn set_read_only(state: State<'_, RedisState>, id: String, read_only: bool) -> Result<(), String> {
    state.set_read_only(&id, read_only).await
}
