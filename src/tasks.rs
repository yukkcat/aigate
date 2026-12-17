use anyhow::Result;
use dashmap::DashMap;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::fs;
use tokio::sync::Notify;
use tracing::warn;

const DEFAULT_STALE_TASK_TIMEOUT_SECS: u64 = 900;

pub fn is_terminal_task_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed" | "failed" | "cancelled" | "canceled" | "succeeded"
    )
}

/// RAII drop guard tracking an in-flight background async task so graceful shutdown
/// (`SO_REUSEPORT` zero-drop drain) waits until all accepted tasks finish and flush to disk.
pub struct BackgroundTaskGuard {
    active: Arc<AtomicUsize>,
    notify: Arc<Notify>,
}

impl Drop for BackgroundTaskGuard {
    fn drop(&mut self) {
        if self.active.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.notify.notify_waiters();
        }
    }
}

#[derive(Clone)]
pub struct TaskStore {
    dir: PathBuf,
    cache: Arc<DashMap<String, Value>>,
    ttl: Duration,
    stale_timeout_secs: u64,
    seq: Arc<AtomicU64>,
    active_jobs: Arc<AtomicUsize>,
    drain_notify: Arc<Notify>,
}

impl TaskStore {
    pub fn new(dir: PathBuf, ttl_secs: u64) -> Self {
        let _ = std::fs::create_dir_all(&dir);
        Self {
            dir,
            cache: Arc::new(DashMap::new()),
            ttl: Duration::from_secs(ttl_secs.max(3600)),
            stale_timeout_secs: DEFAULT_STALE_TASK_TIMEOUT_SECS,
            seq: Arc::new(AtomicU64::new(1)),
            active_jobs: Arc::new(AtomicUsize::new(0)),
            drain_notify: Arc::new(Notify::new()),
        }
    }

    pub fn with_stale_timeout_secs(mut self, secs: u64) -> Self {
        self.stale_timeout_secs = secs.max(1);
        self
    }

    pub fn track_background_job(&self) -> BackgroundTaskGuard {
        self.active_jobs.fetch_add(1, Ordering::AcqRel);
        BackgroundTaskGuard {
            active: self.active_jobs.clone(),
            notify: self.drain_notify.clone(),
        }
    }

    pub fn active_background_jobs(&self) -> usize {
        self.active_jobs.load(Ordering::Acquire)
    }

    /// Waits for all registered background async tasks to complete up to `timeout`.
    /// Returns the number of still-active tasks (0 means a completely clean drain).
    pub async fn wait_for_drain(&self, timeout: Duration) -> usize {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.drain_notify.notified();
            let cur = self.active_jobs.load(Ordering::Acquire);
            if cur == 0 {
                return 0;
            }
            let now = tokio::time::Instant::now();
            if now >= deadline {
                return cur;
            }
            let remain = deadline - now;
            if tokio::time::timeout(remain, notified).await.is_err() {
                return self.active_jobs.load(Ordering::Acquire);
            }
        }
    }

    pub fn is_valid_task_id(task_id: &str) -> bool {
        task_id.len() == 36
            && (task_id.starts_with("img_") || task_id.starts_with("vid_"))
            && task_id[4..].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    }

    pub fn is_valid_binding_key(key: &str) -> bool {
        key.len() == 38
            && key.starts_with("vbind_")
            && key[6..].chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
    }

    pub fn is_video_task_id(task_id: &str) -> bool {
        task_id.starts_with("vid_") && Self::is_valid_task_id(task_id)
    }

    pub fn normalize_video_binding_id(raw_id: &str) -> String {
        let decoded = crate::relay::percent_decode_utf8(raw_id.trim());
        let clean = decoded.trim().trim_matches('/');
        if clean.is_empty() {
            return String::new();
        }
        let after_ops = if let Some((_, tail)) = clean.rsplit_once("/operations/") {
            tail
        } else if let Some(tail) = clean.strip_prefix("operations/") {
            tail
        } else {
            clean
        };
        let stripped = after_ops
            .strip_suffix("/content")
            .unwrap_or(after_ops)
            .trim()
            .trim_matches('/');
        stripped.to_string()
    }

    pub fn video_binding_key(route_prefix: &str, raw_id: &str) -> Option<String> {
        let norm = Self::normalize_video_binding_id(raw_id);
        if norm.is_empty() {
            return None;
        }
        let pfx = route_prefix.trim().trim_end_matches('/');
        let mut hasher = Sha256::new();
        hasher.update(pfx.as_bytes());
        hasher.update(b"\0");
        hasher.update(norm.as_bytes());
        let digest = hex::encode(hasher.finalize());
        Some(format!("vbind_{}", &digest[..32]))
    }

    pub async fn put_video_binding(&self, binding: &VideoTaskBinding) -> Result<()> {
        let Some(key) = Self::video_binding_key(&binding.route_prefix, &binding.raw_id) else {
            return Ok(());
        };
        let mut val = serde_json::to_value(binding)?;
        if let Some(obj) = val.as_object_mut() {
            obj.insert("status".into(), Value::String("completed".into()));
        }
        self.put(&key, val).await
    }

    pub async fn get_video_binding(&self, route_prefix: &str, raw_id: &str) -> Option<VideoTaskBinding> {
        let key = Self::video_binding_key(route_prefix, raw_id)?;
        if !Self::is_valid_binding_key(&key) {
            return None;
        }
        if let Some(v) = self.cache.get(&key) {
            if let Ok(parsed) = serde_json::from_value::<VideoTaskBinding>(v.clone()) {
                return Some(parsed);
            }
        }
        let path = self.record_path(&key);
        let bytes = fs::read(&path).await.ok()?;
        let val: Value = serde_json::from_slice(&bytes).ok()?;
        let parsed: VideoTaskBinding = serde_json::from_value(val.clone()).ok()?;
        self.cache.insert(key, val);
        Some(parsed)
    }

    pub fn hash_auth(auth_or_key: &str) -> String {
        hex::encode(Sha256::digest(auth_or_key.as_bytes()))
    }

    fn record_path(&self, task_id: &str) -> PathBuf {
        self.dir.join(format!("{}.json", task_id))
    }

    pub async fn put(&self, task_id: &str, record: Value) -> Result<()> {
        let incoming_status = record.get("status").and_then(|v| v.as_str()).unwrap_or("");
        let incoming_terminal = is_terminal_task_status(incoming_status);

        // Monotonic state guard: never allow a non-terminal write to regress an already-terminal record.
        if !incoming_terminal {
            if let Some(cached) = self.cache.get(task_id) {
                if cached
                    .get("status")
                    .and_then(|v| v.as_str())
                    .map(is_terminal_task_status)
                    .unwrap_or(false)
                {
                    return Ok(());
                }
            }
            let existing_path = self.record_path(task_id);
            if let Ok(bytes) = fs::read(&existing_path).await {
                if let Ok(existing) = serde_json::from_slice::<Value>(&bytes) {
                    if existing
                        .get("status")
                        .and_then(|v| v.as_str())
                        .map(is_terminal_task_status)
                        .unwrap_or(false)
                    {
                        self.cache.insert(task_id.to_string(), existing);
                        return Ok(());
                    }
                }
            }
        }

        let final_path = self.record_path(task_id);
        let pid = std::process::id();
        let serialized = serde_json::to_vec(&record)?;
        let mut last_err = None;
        for attempt in 0..2 {
            let seq = self.seq.fetch_add(1, Ordering::Relaxed);
            let tmp_path = self.dir.join(format!(".{}.{}.{}.tmp", task_id, pid, seq));
            match fs::write(&tmp_path, &serialized).await {
                Ok(()) => match fs::rename(&tmp_path, &final_path).await {
                    Ok(()) => {
                        last_err = None;
                        break;
                    }
                    Err(e) => {
                        let _ = fs::remove_file(&tmp_path).await;
                        last_err = Some(e);
                    }
                },
                Err(e) => {
                    let _ = fs::remove_file(&tmp_path).await;
                    last_err = Some(e);
                }
            }
            if attempt == 0 {
                let _ = fs::create_dir_all(&self.dir).await;
            }
        }
        if let Some(err) = last_err {
            warn!("[tasks] failed to persist task {}: {}", task_id, err);
            return Err(err.into());
        }

        // Only cache terminal states in-memory so overlapping processes during zero-drop
        // handoff never serve stale `in_progress` / `queued` snapshots after the other process writes completion.
        if incoming_terminal {
            self.cache.insert(task_id.to_string(), record);
        } else {
            self.cache.remove(task_id);
        }
        Ok(())
    }

    pub async fn get(&self, task_id: &str) -> Option<Value> {
        if !Self::is_valid_task_id(task_id) {
            return None;
        }
        if let Some(v) = self.cache.get(task_id) {
            if v.get("status")
                .and_then(|s| s.as_str())
                .map(is_terminal_task_status)
                .unwrap_or(false)
            {
                return Some(v.clone());
            }
        }
        let path = self.record_path(task_id);
        let bytes = fs::read(&path).await.ok()?;
        let parsed: Value = serde_json::from_slice(&bytes).ok()?;
        let status = parsed.get("status").and_then(|s| s.as_str()).unwrap_or("");
        if is_terminal_task_status(status) {
            self.cache.insert(task_id.to_string(), parsed.clone());
            return Some(parsed);
        }

        // Stale non-terminal safeguard for in-process background image tasks (`img_*`):
        // if a hard crash (`SIGKILL`) left an in-process task orphaned past the stale lease timeout,
        // settle it to `failed` so callers do not poll forever. Remote upstream video tasks (`vid_*`)
        // execute on the upstream and are refreshed on poll, so do not auto-fail them locally.
        if task_id.starts_with("img_") {
            let now_sec = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let last_ts = parsed
                .get("updated_at")
                .or_else(|| parsed.get("created_at"))
                .and_then(|v| v.as_u64())
                .unwrap_or(0);
            if last_ts > 0 && now_sec.saturating_sub(last_ts) > self.stale_timeout_secs {
                let mut failed = parsed.clone();
                if let Some(obj) = failed.as_object_mut() {
                    obj.insert("status".into(), Value::String("failed".into()));
                    obj.insert("progress".into(), Value::String("100%".into()));
                    obj.insert("completed_at".into(), json!(now_sec));
                    obj.insert("image_count".into(), json!(0));
                    obj.insert(
                        "error".into(),
                        json!({
                            "code": "task_interrupted",
                            "message": "Task expired without completion after gateway restart",
                        }),
                    );
                }
                let _ = self.put(task_id, failed.clone()).await;
                return Some(failed);
            }
        }

        Some(parsed)
    }

    pub fn spawn_sweeper(&self) {
        let store = self.clone();
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(Duration::from_secs(1800));
            loop {
                interval.tick().await;
                let _ = store.sweep_expired().await;
            }
        });
    }

    pub async fn sweep_expired(&self) -> Result<usize> {
        sweep_dir(&self.dir, &self.cache, self.ttl).await
    }
}

async fn sweep_dir(dir: &Path, cache: &DashMap<String, Value>, ttl: Duration) -> Result<usize> {
    let mut rd = match fs::read_dir(dir).await {
        Ok(r) => r,
        Err(_) => return Ok(0),
    };
    let now = SystemTime::now();
    let mut removed = 0usize;

    while let Ok(Some(entry)) = rd.next_entry().await {
        let fname = entry.file_name();
        let Some(name_str) = fname.to_str() else {
            continue;
        };
        if (!name_str.starts_with("img_") && !name_str.starts_with("vid_") && !name_str.starts_with("vbind_"))
            || !name_str.ends_with(".json")
        {
            continue;
        }
        if let Ok(meta) = entry.metadata().await {
            if let Ok(modified) = meta.modified() {
                if now.duration_since(modified).unwrap_or_default() > ttl {
                    let task_id = name_str.trim_end_matches(".json");
                    cache.remove(task_id);
                    if fs::remove_file(entry.path()).await.is_ok() {
                        removed += 1;
                    }
                }
            }
        }
    }
    Ok(removed)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoTaskBinding {
    pub route_prefix: String,
    pub raw_id: String,
    #[serde(default)]
    pub upstream_op_name: String,
    pub upstream_origin: String,
    #[serde(default)]
    pub pool_id: String,
    #[serde(default)]
    pub use_fallback_key: bool,
    #[serde(default)]
    pub self_pool_semantics: bool,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub auth_hash: String,
    #[serde(default)]
    pub created_at: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn test_task_store_persistence_and_cache_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let store1 = TaskStore::new(tmp.path().to_path_buf(), 86400);
        let tid = "img_0123456789abcdef0123456789abcdef";
        assert!(TaskStore::is_valid_task_id(tid));

        let rec = json!({
            "id": tid,
            "status": "completed",
            "auth_hash": TaskStore::hash_auth("Bearer sk-test"),
        });
        store1.put(tid, rec.clone()).await.unwrap();

        let store2 = TaskStore::new(tmp.path().to_path_buf(), 86400);
        let loaded = store2.get(tid).await.unwrap();
        assert_eq!(loaded["status"], "completed");
    }

    #[tokio::test]
    async fn test_cross_process_non_terminal_visibility_and_monotonic_guard() {
        let tmp = tempfile::tempdir().unwrap();
        let store_old = TaskStore::new(tmp.path().to_path_buf(), 86400);
        let store_new = TaskStore::new(tmp.path().to_path_buf(), 86400);
        let tid = "img_abcdef0123456789abcdef0123456789";

        let now_sec = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();

        // Old process writes in_progress
        store_old
            .put(
                tid,
                json!({ "id": tid, "status": "in_progress", "created_at": now_sec }),
            )
            .await
            .unwrap();

        // New process reads in_progress BEFORE old process finishes
        let snap1 = store_new.get(tid).await.unwrap();
        assert_eq!(snap1["status"], "in_progress");

        // Old process finishes and writes completed to disk
        store_old
            .put(
                tid,
                json!({ "id": tid, "status": "completed", "created_at": now_sec, "image_count": 2 }),
            )
            .await
            .unwrap();

        // New process MUST observe completed (never stale cached in_progress)
        let snap2 = store_new.get(tid).await.unwrap();
        assert_eq!(snap2["status"], "completed");
        assert_eq!(snap2["image_count"], 2);

        // Monotonic guard: late non-terminal write cannot regress completed back to in_progress
        store_old
            .put(
                tid,
                json!({ "id": tid, "status": "in_progress", "created_at": now_sec }),
            )
            .await
            .unwrap();
        let snap3 = store_new.get(tid).await.unwrap();
        assert_eq!(snap3["status"], "completed");
    }

    #[tokio::test]
    async fn test_background_task_tracker_wait_for_drain_and_stale_timeout() {
        let tmp = tempfile::tempdir().unwrap();
        let store = TaskStore::new(tmp.path().to_path_buf(), 86400).with_stale_timeout_secs(2);

        let guard = store.track_background_job();
        assert_eq!(store.active_background_jobs(), 1);
        tokio::spawn(async move {
            let _g = guard;
            tokio::time::sleep(Duration::from_millis(60)).await;
        });

        let remaining = store.wait_for_drain(Duration::from_secs(2)).await;
        assert_eq!(remaining, 0);
        assert_eq!(store.active_background_jobs(), 0);

        // Stale non-terminal task past timeout automatically settles to failed
        let tid = "img_11112222333344445555666677778888";
        store
            .put(
                tid,
                json!({ "id": tid, "status": "in_progress", "created_at": 1000u64 }),
            )
            .await
            .unwrap();
        let settled = store.get(tid).await.unwrap();
        assert_eq!(settled["status"], "failed");
        assert_eq!(settled["error"]["code"], "task_interrupted");

        // Remote video task (`vid_*`) MUST NOT locally auto-fail past stale_timeout_secs
        let vid_tid = "vid_22223333444455556666777788889999";
        store
            .put(
                vid_tid,
                json!({ "id": vid_tid, "status": "in_progress", "created_at": 1000u64, "progress": 25 }),
            )
            .await
            .unwrap();
        let vid_loaded = store.get(vid_tid).await.unwrap();
        assert_eq!(vid_loaded["status"], "in_progress");

        // Sticky `VideoTaskBinding` normalizes operation paths and persists across processes
        let b = VideoTaskBinding {
            route_prefix: "/video".into(),
            raw_id: "models/gemini-omni-1.2-flash/operations/omni-1~omni-2".into(),
            upstream_op_name: "models/gemini-omni-1.2-flash/operations/omni-1~omni-2".into(),
            upstream_origin: "http://127.0.0.1:2048".into(),
            pool_id: "pool-2".into(),
            use_fallback_key: false,
            self_pool_semantics: true,
            model: "gemini-omni-1.2-flash".into(),
            auth_hash: TaskStore::hash_auth("sk-user"),
            created_at: 2000,
        };
        store.put_video_binding(&b).await.unwrap();
        let store_reloaded = TaskStore::new(tmp.path().to_path_buf(), 86400);
        let hit1 = store_reloaded.get_video_binding("/video", "operations/omni-1~omni-2").await.unwrap();
        let hit2 = store_reloaded
            .get_video_binding("/video", "models/gemini-omni-1.2-flash/operations/omni-1%7Eomni-2")
            .await
            .unwrap();
        assert_eq!(hit1.pool_id, "pool-2");
        assert_eq!(hit2.upstream_origin, "http://127.0.0.1:2048");
    }
}
