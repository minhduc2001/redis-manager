use super::*;

#[test]
fn hash_tags() {
    assert!(has_hash_tag("{wallet_bullmq}:settlement:"));
    assert!(has_hash_tag("bull:{q}:"));
    assert!(!has_hash_tag("bull:settlement:"));
    assert!(!has_hash_tag("{}:q:"));
    assert!(!has_hash_tag("bull:{q:"));
    // Redis only looks at the first '{'.
    assert!(!has_hash_tag("{}{x}:q:"));
}

#[test]
fn splits_bases() {
    let q = split_base("{payment_gateway_bullmq}:payout").unwrap();
    assert_eq!((q.prefix.as_str(), q.name.as_str()), ("{payment_gateway_bullmq}", "payout"));
    let q = split_base("app:bull:emails").unwrap();
    assert_eq!((q.prefix.as_str(), q.name.as_str()), ("app:bull", "emails"));
    assert_eq!(q.key("wait"), "app:bull:emails:wait");
    assert_eq!(q.base(), "app:bull:emails:");
    assert!(split_base("nocolon").is_none());
    assert!(split_base(":x").is_none());
}

#[test]
fn versions_and_support() {
    assert_eq!(parse_version("bullmq:5.81.6"), Some(("bullmq", 5)));
    assert_eq!(parse_version("bullmq-pro:7.1.0"), Some(("bullmq-pro", 7)));
    assert_eq!(parse_version("garbage"), None);
    assert!(action_support("bullmq", Some("bullmq:5.1.0"), false, "bull:q:").is_ok());
    assert!(action_support("bullmq", Some("bullmq:5.1.0"), true, "{t}:q:").is_ok());
    assert!(action_support("bullmq", Some("bullmq:5.1.0"), true, "bull:q:").unwrap_err().contains("hash tag"));
    assert!(action_support("bullmq", Some("bullmq:4.17.0"), false, "bull:q:").unwrap_err().contains("5.x"));
    assert!(action_support("bullmq", Some("bullmq-pro:7.0.0"), false, "bull:q:").is_err());
    assert!(action_support("bullmq", None, false, "bull:q:").unwrap_err().contains("Unknown"));
    assert!(action_support("bull", None, false, "bull:q:").unwrap_err().contains("Legacy"));
}

#[test]
fn counts_skip_legacy_markers() {
    let s = |x: &str| Value::BulkString(x.as_bytes().to_vec());
    assert_eq!(list_count(&Value::Int(3), &s("0:1700000000")), 2);
    assert_eq!(list_count(&Value::Int(3), &s("17")), 3);
    assert_eq!(list_count(&Value::Int(0), &Value::Nil), 0);
}

// --- Integration test against a real BullMQ --------------------------------
//
// Skipped unless RM_IT_BULLMQ=127.0.0.1:<port> points at a DISPOSABLE Redis
// (the harness runs FLUSHALL) and RM_IT_BULLMQ_HARNESS is the directory of
// the Node harness (harness.js + `npm install bullmq@5 bull@4`).

use crate::redis_client::{Auth, READ_ONLY_ERROR};
use std::process::Stdio;
use tokio::io::{AsyncBufReadExt, BufReader};

const STATES: [(&str, fn(&QueueCounts) -> u64); 8] = [
    ("wait", |c| c.wait),
    ("active", |c| c.active),
    ("paused", |c| c.paused),
    ("prioritized", |c| c.prioritized),
    ("delayed", |c| c.delayed),
    ("waiting-children", |c| c.waiting_children),
    ("completed", |c| c.completed),
    ("failed", |c| c.failed),
];

fn assert_counts(ours: &QueueCounts, bullmq: &serde_json::Value, ctx: &str) {
    for (name, get) in STATES {
        assert_eq!(
            get(ours),
            bullmq[name].as_u64().unwrap_or(u64::MAX),
            "{}: '{}' count differs from queue.getJobCounts() (ours {:?}, bullmq {})",
            ctx,
            name,
            ours,
            bullmq
        );
    }
}

fn harness_cmd(dir: &str, args: &[&str]) -> tokio::process::Command {
    let mut c = tokio::process::Command::new("node");
    c.current_dir(dir).arg("harness.js").args(args).stdout(Stdio::piped()).stderr(Stdio::inherit()).kill_on_drop(true);
    c
}

async fn node_json(dir: &str, args: &[&str]) -> serde_json::Value {
    let out = tokio::time::timeout(Duration::from_secs(60), harness_cmd(dir, args).output())
        .await
        .expect("harness timed out")
        .expect("failed to run node");
    assert!(out.status.success(), "harness {:?} failed", args);
    let text = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(text.lines().last().unwrap_or("")).expect("harness JSON")
}

fn ids(v: &serde_json::Value) -> Vec<String> {
    v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

#[tokio::test]
async fn integration_bullmq() {
    let Ok(target) = std::env::var("RM_IT_BULLMQ") else { return };
    let harness = std::env::var("RM_IT_BULLMQ_HARNESS").expect("set RM_IT_BULLMQ_HARNESS to the Node harness directory");
    let port: u16 = target.rsplit_once(':').and_then(|(_, p)| p.parse().ok()).unwrap_or(0);
    assert!(
        (target.starts_with("127.0.0.1:") || target.starts_with("localhost:")) && (6475..=6499).contains(&port),
        "RM_IT_BULLMQ must be a local test container on ports 6475-6499"
    );

    let seed = node_json(&harness, &["seed", &target]).await;
    let s = &seed["settlement"];
    let (completed, failed, delayed, wait) = (ids(&s["completed"]), ids(&s["failed"]), ids(&s["delayed"]), ids(&s["wait"]));
    let lifo = s["lifoFailed"].as_str().unwrap().to_string();

    let st = RedisState::new();
    st.connect("it", "it", &target, Auth::default()).await.unwrap();
    let conn = st.get_active_connection().await.unwrap();

    // -- Discovery --
    let mut found: Vec<QueueInfo> = Vec::new();
    let mut cursor = "0".to_string();
    loop {
        let r = discover(&st, &cursor).await.unwrap();
        found.extend(r.queues);
        cursor = r.cursor;
        if cursor == "0" {
            break;
        }
    }
    let find = |p: &str, n: &str| found.iter().find(|q| q.prefix == p && q.name == n).cloned();
    let sq = find("{test_bullmq}", "settlement").expect("settlement queue discovered");
    assert_eq!((sq.kind.as_str(), sq.version.as_deref(), sq.actions), ("bullmq", Some("bullmq:5.81.6"), true));
    assert!(find("bull", "emails").unwrap().actions);
    assert_eq!(find("bull", "stuck").unwrap().kind, "bullmq");
    let legacy = find("bull", "legacy").expect("legacy Bull queue discovered");
    assert_eq!((legacy.kind.as_str(), legacy.actions), ("bull", false));
    assert_eq!(found.len(), 4, "only real queues are listed: {:?}", found);

    let settlement = QueueRef { prefix: "{test_bullmq}".into(), name: "settlement".into() };
    let emails = QueueRef { prefix: "bull".into(), name: "emails".into() };
    let stuck = QueueRef { prefix: "bull".into(), name: "stuck".into() };
    let legacy_q = QueueRef { prefix: "bull".into(), name: "legacy".into() };

    // -- Counts == queue.getJobCounts() --
    let c = queue_counts(&conn, &[settlement.clone(), emails.clone(), legacy_q.clone()]).await.unwrap();
    assert_counts(&c[0], &s["counts"], "seed/settlement");
    assert_counts(&c[1], &seed["emails"]["counts"], "seed/emails");
    assert!(!c[0].is_paused && c[1].is_paused);
    assert_eq!((c[2].wait, c[2].delayed), (1, 1), "legacy Bull counts");

    // -- Lists and detail --
    let page = list_jobs(&conn, &settlement, "failed", 0, 50).await.unwrap();
    assert_eq!(page.total, 5);
    assert!(page.jobs.iter().all(|j| j.exists && j.failed_reason.as_deref().unwrap_or("").starts_with("boom")));
    assert!(page.jobs.iter().all(|j| j.attempts_made == Some(1) && j.finished_on.is_some()));
    let finished: Vec<i64> = page.jobs.iter().map(|j| j.finished_on.unwrap()).collect();
    assert!(finished.windows(2).all(|w| w[0] >= w[1]), "failed jobs newest first");
    let page = list_jobs(&conn, &settlement, "wait", 0, 50).await.unwrap();
    assert_eq!(page.jobs.iter().map(|j| j.id.clone()).collect::<Vec<_>>(), vec![wait[1].clone(), wait[0].clone()]);
    let page = list_jobs(&conn, &settlement, "delayed", 0, 50).await.unwrap();
    assert_eq!(page.total, 3);
    assert!(page.jobs.iter().all(|j| j.delay.unwrap_or(0) >= 3_600_000 && j.score.is_some()));
    let page = list_jobs(&conn, &settlement, "completed", 2, 2).await.unwrap();
    assert_eq!((page.total, page.jobs.len()), (5, 2));
    let page = list_jobs(&conn, &settlement, "prioritized", 0, 10).await.unwrap();
    assert_eq!(page.jobs[0].priority, Some(3));
    assert!(list_jobs(&conn, &settlement, "nope", 0, 10).await.is_err());

    let d = get_job(&conn, &settlement, &failed[1]).await.unwrap().unwrap();
    assert_eq!(d.state, "failed");
    assert_eq!(d.key, format!("{{test_bullmq}}:settlement:{}", failed[1]));
    for f in ["data", "opts", "stacktrace", "failedReason"] {
        assert!(d.fields.iter().any(|x| x.field == f), "job hash has {}", f);
    }
    assert!(d.logs.len() >= 2 && d.logs_total as usize == d.logs.len());
    assert_eq!(get_job(&conn, &settlement, &wait[0]).await.unwrap().unwrap().state, "wait");
    assert_eq!(get_job(&conn, &settlement, &delayed[0]).await.unwrap().unwrap().state, "delayed");
    assert_eq!(get_job(&conn, &stuck, "1").await.unwrap().unwrap().state, "active");
    assert!(get_job(&conn, &settlement, "999999").await.unwrap().is_none());

    // -- Guards --
    st.set_read_only("it", true).await.unwrap();
    assert_eq!(retry_job(&st, &settlement, &failed[1]).await.unwrap_err(), READ_ONLY_ERROR);
    assert_eq!(set_paused(&st, &settlement, true).await.unwrap_err(), READ_ONLY_ERROR);
    st.set_read_only("it", false).await.unwrap();
    assert!(retry_job(&st, &legacy_q, "1").await.unwrap_err().contains("Unknown BullMQ version"));
    assert!(remove_job(&st, &stuck, "1").await.unwrap_err().contains("active"));
    assert!(promote_job(&st, &settlement, &wait[0]).await.unwrap_err().contains("not delayed"));
    assert!(retry_job(&st, &settlement, &completed[1]).await.unwrap_err().contains("not in the failed set"));
    assert!(clean(&st, &settlement, "wait", 0, 10).await.is_err());

    // -- Phase 1 actions (no worker running) --
    remove_job(&st, &settlement, &failed[0]).await.unwrap();
    remove_job(&st, &settlement, &completed[0]).await.unwrap();
    remove_job(&st, &settlement, &wait[0]).await.unwrap();
    let exists: u64 = conn.query(redis::cmd("EXISTS").arg(settlement.key(&failed[0]))).await.unwrap();
    assert_eq!(exists, 0, "job hash removed");

    set_paused(&st, &settlement, true).await.unwrap();
    let c = queue_counts(&conn, &[settlement.clone()]).await.unwrap().remove(0);
    assert!(c.is_paused && c.wait == 0 && c.paused == 1, "{:?}", c);
    assert_counts(&c, &node_json(&harness, &["counts", &target]).await["settlement"], "paused");
    set_paused(&st, &settlement, false).await.unwrap();
    let c = queue_counts(&conn, &[settlement.clone()]).await.unwrap().remove(0);
    assert!(!c.is_paused && c.wait == 1 && c.paused == 0, "{:?}", c);

    assert_eq!(clean(&st, &settlement, "failed", 3_600_000, 100).await.unwrap().len(), 0, "grace keeps recent jobs");
    let cleaned = clean(&st, &settlement, "completed", 0, 2).await.unwrap();
    assert_eq!(cleaned.len(), 2);
    assert!(!cleaned.contains(&completed[0]));

    // LIFO job retried to the head of the queue (the right end of the wait list).
    retry_job(&st, &settlement, &lifo).await.unwrap();
    let head: String = conn.query(redis::cmd("LINDEX").arg(settlement.key("wait")).arg(-1)).await.unwrap();
    assert_eq!(head, lifo);
    let c = queue_counts(&conn, &[settlement.clone(), emails.clone()]).await.unwrap();
    let nc = node_json(&harness, &["counts", &target]).await;
    assert_counts(&c[0], &nc["settlement"], "after phase 1");
    assert_counts(&c[1], &nc["emails"], "after phase 1 (emails)");

    // -- Phase 2: a real idle Worker must pick up retried and promoted jobs --
    let expect = serde_json::json!({
        "mustComplete": [failed[1], delayed[0]],
        "mustNotExist": [failed[0], completed[0], wait[0]],
    })
    .to_string();
    let mut child = harness_cmd(&harness, &["verify", &target, &expect]).spawn().expect("spawn verify");
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let ready = tokio::time::timeout(Duration::from_secs(30), async {
        while let Ok(Some(l)) = lines.next_line().await {
            if l.trim() == "READY" {
                return true;
            }
        }
        false
    })
    .await
    .unwrap_or(false);
    assert!(ready, "worker never became idle");

    retry_job(&st, &settlement, &failed[1]).await.unwrap();
    promote_job(&st, &settlement, &delayed[0]).await.unwrap();

    let last = tokio::time::timeout(Duration::from_secs(40), async {
        let mut last = String::new();
        while let Ok(Some(l)) = lines.next_line().await {
            last = l;
        }
        last
    })
    .await
    .expect("verify timed out");
    assert!(child.wait().await.unwrap().success(), "verify failed");
    let v: serde_json::Value = serde_json::from_str(&last).expect("verify JSON");
    eprintln!("bullmq verify: {}", v);

    assert_eq!(v["drained"][0].as_str(), Some(lifo.as_str()), "LIFO retry is processed first: {}", v["drained"]);
    for id in [&failed[1], &delayed[0]] {
        assert_eq!(v["states"][id]["state"], "completed", "job {} processed: {}", id, v);
        assert_eq!(v["states"][id]["returnvalue"]["verified"], true);
    }
    for id in [&failed[0], &completed[0], &wait[0]] {
        assert!(v["states"][id].is_null(), "job {} stays removed", id);
    }
    assert!(v["latencyMs"].as_u64().unwrap() < 5_000, "marker woke the worker: {}", v["latencyMs"]);

    let c = queue_counts(&conn, &[settlement.clone()]).await.unwrap().remove(0);
    assert_counts(&c, &v["counts"], "final");
    assert_eq!(
        (c.wait, c.active, c.paused, c.prioritized, c.delayed, c.completed, c.failed),
        (0, 0, 0, 0, 2, 7, 2),
        "{:?}",
        c
    );
}

// --- Cluster: queue keys spread over nodes ---------------------------------
//
// Skipped unless RM_IT_BULLMQ_CLUSTER="127.0.0.1:p1,127.0.0.1:p2,127.0.0.1:p3"
// points at a DISPOSABLE cluster (every master is flushed). The queues are
// written by hand in BullMQ 5's layout, since BullMQ itself refuses a cluster
// prefix without a hash tag.

#[tokio::test]
async fn integration_bullmq_cluster() {
    let Ok(seeds) = std::env::var("RM_IT_BULLMQ_CLUSTER") else { return };
    for s in seeds.split(',') {
        let port: u16 = s.rsplit_once(':').and_then(|(_, p)| p.parse().ok()).unwrap_or(0);
        assert!(s.starts_with("127.0.0.1:") && (6475..=6499).contains(&port), "test cluster only");
    }
    let st = RedisState::new();
    assert_eq!(st.connect("c", "c", &seeds, Auth::default()).await.unwrap(), "cluster");
    for (_, mut m) in st.get_master_connections().await.unwrap() {
        redis::cmd("FLUSHALL").query_async::<()>(&mut m).await.unwrap();
    }
    let conn = st.get_active_connection().await.unwrap();
    let now = now_ms();
    let owned = |c: &mut Cmd| c.clone();
    let mut setup: Vec<Cmd> = vec![
        owned(redis::cmd("HSET").arg("{ct}:pay:meta").arg("version").arg("bullmq:5.81.6").arg("opts.maxLenEvents").arg(10000)),
        owned(redis::cmd("HSET").arg("{ct}:pay:1").arg("name").arg("a").arg("timestamp").arg(now).arg("data").arg("{}").arg("opts").arg("{}").arg("failedReason").arg("boom").arg("finishedOn").arg(now).arg("atm").arg(1)),
        owned(redis::cmd("ZADD").arg("{ct}:pay:failed").arg(now).arg("1")),
        owned(redis::cmd("HSET").arg("{ct}:pay:2").arg("name").arg("b").arg("timestamp").arg(now).arg("data").arg("{}").arg("opts").arg("{}").arg("delay").arg(3_600_000)),
        owned(redis::cmd("ZADD").arg("{ct}:pay:delayed").arg((now + 3_600_000) * 4096).arg("2")),
        owned(redis::cmd("SET").arg("{ct}:pay:id").arg(2)),
        owned(redis::cmd("HSET").arg("bull:plain:meta").arg("version").arg("bullmq:5.81.6")),
        owned(redis::cmd("HSET").arg("bull:plain:7").arg("name").arg("f").arg("timestamp").arg(now).arg("failedReason").arg("x")),
        owned(redis::cmd("ZADD").arg("bull:plain:failed").arg(now).arg("7")),
        owned(redis::cmd("SET").arg("bull:plain:id").arg(7)),
    ];
    for i in 1..=6 {
        setup.push(owned(redis::cmd("HSET").arg(format!("bull:plain:{}", i)).arg("name").arg("w").arg("timestamp").arg(now + i)));
        setup.push(owned(redis::cmd("LPUSH").arg("bull:plain:wait").arg(i)));
    }
    for c in &setup {
        conn.query::<Value>(c).await.unwrap();
    }
    let nodes: HashSet<u16> = ["bull:plain:meta", "bull:plain:wait", "bull:plain:failed", "bull:plain:1", "bull:plain:2", "bull:plain:7"]
        .iter()
        .map(|k| redis::cluster_routing::get_slot(k.as_bytes()) / 5462)
        .collect();
    assert!(nodes.len() > 1, "the plain queue must really be spread over several masters");

    let mut found = Vec::new();
    let mut cursor = "0".to_string();
    loop {
        let r = discover(&st, &cursor).await.unwrap();
        found.extend(r.queues);
        cursor = r.cursor;
        if cursor == "0" {
            break;
        }
    }
    assert_eq!(found.len(), 2, "{:?}", found);
    let tagged = found.iter().find(|q| q.prefix == "{ct}").unwrap();
    let plain = found.iter().find(|q| q.prefix == "bull").unwrap();
    assert!(tagged.actions);
    assert!(!plain.actions && plain.actions_note.as_deref().unwrap().contains("hash tag"));

    let t = QueueRef { prefix: "{ct}".into(), name: "pay".into() };
    let p = QueueRef { prefix: "bull".into(), name: "plain".into() };
    let c = queue_counts(&conn, &[t.clone(), p.clone()]).await.unwrap();
    assert_eq!((c[0].failed, c[0].delayed, c[1].wait, c[1].failed), (1, 1, 6, 1));
    let page = list_jobs(&conn, &p, "wait", 0, 50).await.unwrap();
    assert_eq!(page.jobs.len(), 6);
    assert!(page.jobs.iter().all(|j| j.exists && j.name.as_deref() == Some("w")));
    assert_eq!(get_job(&conn, &p, "7").await.unwrap().unwrap().state, "failed");
    assert_eq!(get_job(&conn, &p, "3").await.unwrap().unwrap().state, "wait");

    assert!(retry_job(&st, &p, "7").await.unwrap_err().contains("hash tag"));
    assert!(set_paused(&st, &p, true).await.unwrap_err().contains("hash tag"));

    retry_job(&st, &t, "1").await.unwrap();
    promote_job(&st, &t, "2").await.unwrap();
    let c = queue_counts(&conn, &[t.clone()]).await.unwrap().remove(0);
    assert_eq!((c.wait, c.failed, c.delayed), (2, 0, 0));
    let marker: u64 = conn.query(redis::cmd("ZCARD").arg("{ct}:pay:marker")).await.unwrap();
    assert_eq!(marker, 1, "workers are woken through the marker");
    set_paused(&st, &t, true).await.unwrap();
    let c = queue_counts(&conn, &[t.clone()]).await.unwrap().remove(0);
    assert!(c.is_paused && c.paused == 2 && c.wait == 0);
    set_paused(&st, &t, false).await.unwrap();
    remove_job(&st, &t, "1").await.unwrap();
    let c = queue_counts(&conn, &[t.clone()]).await.unwrap().remove(0);
    assert_eq!((c.wait, c.paused, c.is_paused), (1, 0, false));
}