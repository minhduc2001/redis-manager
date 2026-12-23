use crate::conn_options::ConnectOptions;
use crate::redis_client::{parse_keyspace, test_redis_connection, Auth, ExtraSecrets, RedisConnection, RedisState};
use crate::secret_binding::SecretTarget;
use crate::{secrets, ssh_tunnel};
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
    pub db: i64,
    pub read_only: bool,
    pub tls: bool,
    pub ssh: bool,
}

/// Keychain ids of the extra secrets of a saved connection.
fn ssh_secret_id(id: &str) -> String {
    format!("{}__ssh", id)
}
fn sentinel_secret_id(id: &str) -> String {
    format!("{}__sentinel", id)
}

struct SavedSecrets {
    password: Option<String>,
    extra: ExtraSecrets,
}

/// Secrets for Redis / SSH / Sentinel: a value typed in the form wins; otherwise
/// the keychain entry of `saved_id`, read only when the option is actually used
/// and only if it was saved for this very target (see `secret_binding`).
async fn saved_secrets(
    target: &SecretTarget,
    saved_id: Option<&str>,
    use_saved_password: bool,
    typed: [Option<String>; 3],
) -> Result<SavedSecrets, String> {
    let [password, ssh, sentinel] = typed.map(|t| t.filter(|s| !s.is_empty()));
    let pick = |typed: Option<String>, used: bool, key: Option<String>| {
        let target = target.clone();
        async move {
            match (typed, used, key) {
                (Some(s), true, _) => Ok(Some(s)),
                (None, true, Some(k)) => secrets::read_for_async(k, target).await,
                _ => Ok::<_, String>(None),
            }
        }
    };
    let o = &target.options;
    Ok(SavedSecrets {
        password: pick(password, use_saved_password, saved_id.map(String::from)).await?,
        extra: ExtraSecrets {
            ssh: pick(ssh, o.ssh.is_some(), saved_id.map(ssh_secret_id)).await?,
            sentinel: pick(sentinel, o.sentinel.is_some(), saved_id.map(sentinel_secret_id)).await?,
        },
    })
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
    options: Option<ConnectOptions>,
) -> Result<ConnectionInfo, String> {
    // The UI never holds stored passwords: the backend reads them from the OS
    // keychain, and only for the server they were saved for.
    let options = options.unwrap_or_default();
    let target = SecretTarget { url: url.clone(), username: username.clone(), options: options.clone() };
    let saved = saved_secrets(&target, Some(&id), password.is_none() && use_saved_password.unwrap_or(false), [password, None, None]).await?;
    let mode = state
        .connect_with_options(&id, &name, &url, Auth::new(username, saved.password), options, saved.extra)
        .await?;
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
        .list_entries()
        .await
        .into_iter()
        .map(|(id, e, is_active)| ConnectionTab {
            id,
            name: e.name,
            mode: e.mode,
            is_active,
            url: e.url,
            db: e.db,
            read_only: e.read_only,
            tls: e.link.tls.is_some(),
            ssh: e.link.tunnel.is_some(),
        })
        .collect())
}

/// Opens the connection with every option (TLS, SSH, Sentinel, DB) and returns
/// PING latency in milliseconds. Secrets typed in the form are passed directly;
/// missing ones come from the keychain entries of `saved_id`.
#[tauri::command]
#[allow(clippy::too_many_arguments)]
pub async fn test_connection(
    url: String,
    username: Option<String>,
    password: Option<String>,
    saved_id: Option<String>,
    options: Option<ConnectOptions>,
    ssh_secret: Option<String>,
    sentinel_secret: Option<String>,
    use_saved_password: Option<bool>,
) -> Result<u64, String> {
    let options = options.unwrap_or_default();
    let target = SecretTarget { url: url.clone(), username: username.clone(), options: options.clone() };
    let use_saved = password.is_none() && use_saved_password.unwrap_or(true);
    let saved = saved_secrets(&target, saved_id.as_deref(), use_saved, [password, ssh_secret, sentinel_secret]).await?;
    test_redis_connection(&url, Auth::new(username, saved.password), options, saved.extra).await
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

/// Switch an open (standalone / sentinel) connection to another logical database.
#[tauri::command]
pub async fn select_db(state: State<'_, RedisState>, id: String, db: i64) -> Result<(), String> {
    state.select_db(&id, db).await
}

#[derive(Serialize)]
pub struct DbKeyCount {
    pub db: i64,
    pub keys: u64,
}

#[derive(Serialize)]
pub struct KeyspaceInfo {
    /// Selected database of the active connection.
    pub current: i64,
    /// Number of databases the server has (`CONFIG GET databases`, 16 when not readable).
    pub databases: i64,
    /// Databases that hold keys (from `INFO keyspace`).
    pub counts: Vec<DbKeyCount>,
}

/// Key counts per database of the active connection, for the DB switcher.
#[tauri::command]
pub async fn get_keyspace(state: State<'_, RedisState>) -> Result<KeyspaceInfo, String> {
    let entry = state.get_active_entry().await?;
    if let RedisConnection::Cluster { .. } = entry.connection {
        return Ok(KeyspaceInfo { current: 0, databases: 1, counts: Vec::new() });
    }
    let info: String = entry
        .connection
        .query(redis::cmd("INFO").arg("keyspace"))
        .await
        .map_err(|e| e.to_string())?;
    let counts: Vec<DbKeyCount> = parse_keyspace(&info).into_iter().map(|(db, keys)| DbKeyCount { db, keys }).collect();
    // CONFIG is often disabled on managed Redis: fall back to the default of 16.
    let configured = entry
        .connection
        .query::<Vec<String>>(redis::cmd("CONFIG").arg("GET").arg("databases"))
        .await
        .ok()
        .and_then(|v| v.get(1).and_then(|n| n.parse::<i64>().ok()))
        .unwrap_or(16);
    let highest = counts.iter().map(|c| c.db).chain([entry.db]).max().unwrap_or(0);
    Ok(KeyspaceInfo { current: entry.db, databases: configured.max(highest + 1).min(1024), counts })
}

/// Forget the stored SSH host key of `host:port` (after a legitimate key change).
#[tauri::command]
pub async fn ssh_forget_host_key(host: String, port: u16) -> Result<bool, String> {
    let path = ssh_tunnel::known_hosts_file();
    secrets::blocking(move || ssh_tunnel::forget_host_key(&path, &ssh_tunnel::host_id(&host, port))).await
}
