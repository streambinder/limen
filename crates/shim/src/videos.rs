//! Videos API job store.
//!
//! One job record holds the request fields, the job
//! state, and the finished bytes between create and
//! download, bounded by active, record, and byte caps
//! and a retention expiry (decision 0010). The store
//! is in memory: a restart drops every job and issued
//! ids answer the named 404. Jobs key ownership by a
//! hash of the presenting token, never the token.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::responses::{ResponseError, opaque_id};

/// The most active jobs one token may run at once.
pub const MAX_ACTIVE_PER_TOKEN: usize = 2;

/// The most active jobs the store may run at once.
pub const MAX_ACTIVE_TOTAL: usize = 4;

/// The most job records the store holds.
pub const MAX_RECORDS: usize = 64;

/// The most finished bytes the store holds in total.
pub const MAX_STORED_BYTES: usize = 512 * 1024 * 1024;

/// How long one job record and its bytes are kept,
/// from creation: the Sora download expiry.
pub const RETENTION_SECS: u64 = 48 * 60 * 60;

/// The job deadline from creation, in seconds. The
/// turn wait uses the reply wait bound; the harvest
/// polls history until a reference appears or this
/// deadline passes.
pub const JOB_DEADLINE_SECS: u64 = 1800;

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// One job state. The Sora form carries these four
/// only; progress is coarse: 0 queued, 50 running,
/// 100 completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Queued,
    InProgress,
    Completed,
    Failed,
}

impl JobStatus {
    pub fn name(self) -> &'static str {
        match self {
            JobStatus::Queued => "queued",
            JobStatus::InProgress => "in_progress",
            JobStatus::Completed => "completed",
            JobStatus::Failed => "failed",
        }
    }

    fn progress(self) -> u64 {
        match self {
            JobStatus::Queued => 0,
            JobStatus::InProgress => 50,
            JobStatus::Completed => 100,
            JobStatus::Failed => 50,
        }
    }

    fn active(self) -> bool {
        matches!(self, JobStatus::Queued | JobStatus::InProgress)
    }
}

/// One video job record. The job task updates it
/// through the shared handle; poll, content, list, and
/// delete read it through the store.
pub struct VideoJob {
    pub id: String,
    pub owner: String,
    pub model: String,
    pub prompt: String,
    pub seconds: String,
    pub size: String,
    pub status: JobStatus,
    pub created_at: u64,
    pub completed_at: Option<u64>,
    pub expires_at: u64,
    pub error: Option<(String, String)>,
    pub content: Option<(Vec<u8>, String)>,
    /// Set by client delete: the job task stops at its
    /// next check and still closes the session.
    pub cancelled: Arc<AtomicBool>,
    /// The volatile session of the running job, for the
    /// best-effort cancel on client delete.
    pub session_id: Mutex<Option<String>>,
}

impl std::fmt::Debug for VideoJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VideoJob")
            .field("id", &self.id)
            .field("status", &self.status)
            .finish_non_exhaustive()
    }
}

impl VideoJob {
    /// The Sora job object. Extension data the widget
    /// carries stays out; the content answer carries
    /// the real mime type and length as headers.
    pub fn object(&self) -> Value {
        json!({
            "id": self.id,
            "object": "video",
            "model": self.model,
            "status": self.status.name(),
            "progress": self.status.progress(),
            "created_at": self.created_at,
            "completed_at": self.completed_at,
            "expires_at": self.expires_at,
            "prompt": self.prompt,
            "size": self.size,
            "seconds": self.seconds,
            "error": self.error.as_ref().map(|(code, message)| json!({
                "code": code,
                "message": message,
            })),
            "remixed_from_video_id": Value::Null,
        })
    }
}

/// The shared handle of one job record.
pub type SharedJob = Arc<Mutex<VideoJob>>;

/// The bounded in-memory job store. Caps and expiry
/// are the price of the Pull Only exception: active
/// caps answer 429, record and byte caps evict the
/// oldest finished record, a running job is never
/// evicted, and retention expiry answers 404.
pub struct VideoStore {
    jobs: Mutex<HashMap<String, SharedJob>>,
    max_active_per_token: usize,
    max_active_total: usize,
    max_records: usize,
    max_stored_bytes: usize,
    retention_secs: u64,
}

impl Default for VideoStore {
    fn default() -> Self {
        VideoStore::new(
            MAX_ACTIVE_PER_TOKEN,
            MAX_ACTIVE_TOTAL,
            MAX_RECORDS,
            MAX_STORED_BYTES,
            RETENTION_SECS,
        )
    }
}

impl VideoStore {
    pub fn new(
        max_active_per_token: usize,
        max_active_total: usize,
        max_records: usize,
        max_stored_bytes: usize,
        retention_secs: u64,
    ) -> Self {
        VideoStore {
            jobs: Mutex::new(HashMap::new()),
            max_active_per_token,
            max_active_total,
            max_records,
            max_stored_bytes,
            retention_secs,
        }
    }

    /// Drop every record past retention. Lazy expiry:
    /// access paths sweep first, so no background task
    /// is needed beyond the job tasks.
    fn sweep_expired(jobs: &mut HashMap<String, SharedJob>, now: u64) {
        jobs.retain(|_, job| job.lock().unwrap().expires_at > now);
    }

    /// Evict the oldest finished record, never a
    /// running job and never `keep`. Answers whether
    /// one record left.
    fn evict_oldest_finished(jobs: &mut HashMap<String, SharedJob>, keep: Option<&str>) -> bool {
        let oldest = jobs
            .values()
            .filter(|job| {
                let job = job.lock().unwrap();
                !job.status.active() && Some(job.id.as_str()) != keep
            })
            .min_by_key(|job| job.lock().unwrap().created_at)
            .map(|job| job.lock().unwrap().id.clone());
        match oldest {
            Some(id) => jobs.remove(&id).is_some(),
            None => false,
        }
    }

    /// Record one queued job under the caps. Past an
    /// active cap the answer is 429 `video_limit` and
    /// no job exists. Past the record cap the oldest
    /// finished record evicts first.
    pub fn create(
        &self,
        owner: &str,
        model: &str,
        prompt: &str,
        seconds: &str,
        size: &str,
    ) -> Result<SharedJob, ResponseError> {
        let now = now_secs();
        let mut jobs = self.jobs.lock().unwrap();
        Self::sweep_expired(&mut jobs, now);
        let active_total = jobs
            .values()
            .filter(|job| job.lock().unwrap().status.active())
            .count();
        let active_owner = jobs
            .values()
            .filter(|job| {
                let job = job.lock().unwrap();
                job.owner == owner && job.status.active()
            })
            .count();
        if active_owner >= self.max_active_per_token || active_total >= self.max_active_total {
            return Err(ResponseError::new(
                429,
                format!(
                    "video limit reached: at most {} active jobs per token, {} in total",
                    self.max_active_per_token, self.max_active_total
                ),
                "model",
                "video_limit",
            ));
        }
        while jobs.len() >= self.max_records {
            if !Self::evict_oldest_finished(&mut jobs, None) {
                return Err(ResponseError::new(
                    429,
                    "video limit reached: the job store is full of running jobs",
                    "model",
                    "video_limit",
                ));
            }
        }
        let job = Arc::new(Mutex::new(VideoJob {
            id: opaque_id("video"),
            owner: owner.to_string(),
            model: model.to_string(),
            prompt: prompt.to_string(),
            seconds: seconds.to_string(),
            size: size.to_string(),
            status: JobStatus::Queued,
            created_at: now,
            completed_at: None,
            expires_at: now + self.retention_secs,
            error: None,
            content: None,
            cancelled: Arc::new(AtomicBool::new(false)),
            session_id: Mutex::new(None),
        }));
        jobs.insert(job.lock().unwrap().id.clone(), job.clone());
        Ok(job)
    }

    /// One job of the presenting token. An unknown id,
    /// another token's id, and an expired record answer
    /// the same `None`, rendered as 404
    /// `video_not_found`.
    pub fn get(&self, owner: &str, id: &str) -> Option<SharedJob> {
        let mut jobs = self.jobs.lock().unwrap();
        Self::sweep_expired(&mut jobs, now_secs());
        jobs.get(id)
            .filter(|job| job.lock().unwrap().owner == owner)
            .cloned()
    }

    /// The presenting token's jobs, newest first,
    /// bounded by the record cap.
    pub fn list(&self, owner: &str) -> Vec<SharedJob> {
        let mut jobs = self.jobs.lock().unwrap();
        Self::sweep_expired(&mut jobs, now_secs());
        let mut mine: Vec<SharedJob> = jobs
            .values()
            .filter(|job| job.lock().unwrap().owner == owner)
            .cloned()
            .collect();
        mine.sort_by_key(|job| std::cmp::Reverse(job.lock().unwrap().created_at));
        mine
    }

    /// Remove one job of the presenting token. The
    /// caller marks it cancelled and requests the turn
    /// cancel; the job task still closes the session.
    pub fn remove(&self, owner: &str, id: &str) -> Option<SharedJob> {
        let mut jobs = self.jobs.lock().unwrap();
        Self::sweep_expired(&mut jobs, now_secs());
        let owned = jobs
            .get(id)
            .is_some_and(|job| job.lock().unwrap().owner == owner);
        if owned { jobs.remove(id) } else { None }
    }

    /// Mark one job running, unless client delete
    /// already removed it.
    pub fn mark_in_progress(&self, job: &SharedJob) {
        let mut job = job.lock().unwrap();
        if job.status == JobStatus::Queued {
            job.status = JobStatus::InProgress;
        }
    }

    /// Store the harvested bytes on one job under the
    /// byte cap, evicting the oldest finished records
    /// first. Answers false when the record is gone
    /// (client delete) or the bytes cannot fit: the
    /// caller fails the job named in the second case
    /// only when the record still exists.
    pub fn complete(&self, job: &SharedJob, bytes: Vec<u8>, mime: String) -> bool {
        let id = job.lock().unwrap().id.clone();
        let mut jobs = self.jobs.lock().unwrap();
        Self::sweep_expired(&mut jobs, now_secs());
        if !jobs.contains_key(&id) {
            return false;
        }
        let stored: usize = jobs
            .values()
            .map(|other| {
                other
                    .lock()
                    .unwrap()
                    .content
                    .as_ref()
                    .map(|(bytes, _)| bytes.len())
                    .unwrap_or(0)
            })
            .sum();
        let mut total = stored + bytes.len();
        while total > self.max_stored_bytes {
            let before = jobs.len();
            if !Self::evict_oldest_finished(&mut jobs, Some(&id)) {
                return false;
            }
            if jobs.len() == before {
                return false;
            }
            total = jobs
                .values()
                .map(|other| {
                    other
                        .lock()
                        .unwrap()
                        .content
                        .as_ref()
                        .map(|(bytes, _)| bytes.len())
                        .unwrap_or(0)
                })
                .sum::<usize>()
                + bytes.len();
        }
        let mut job = job.lock().unwrap();
        job.status = JobStatus::Completed;
        job.completed_at = Some(now_secs());
        job.content = Some((bytes, mime));
        true
    }

    /// Fail one job named. A removed record stays
    /// removed; the failure lands nowhere.
    pub fn fail(&self, job: &SharedJob, code: &str, message: String) {
        let mut job = job.lock().unwrap();
        if job.status.active() {
            job.status = JobStatus::Failed;
            job.completed_at = Some(now_secs());
            job.error = Some((code.to_string(), message));
        }
    }
}

/// Whether client delete cancelled this job.
pub fn is_cancelled(job: &SharedJob) -> bool {
    job.lock().unwrap().cancelled.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> VideoStore {
        VideoStore::new(2, 4, 64, 512, 48 * 60 * 60)
    }

    fn create(store: &VideoStore, owner: &str) -> SharedJob {
        store
            .create(owner, "model", "a boat", "4", "720x1280")
            .unwrap()
    }

    #[test]
    fn job_object_shape() {
        let store = store();
        let job = create(&store, "owner-a");
        let object = job.lock().unwrap().object();
        assert!(object["id"].as_str().unwrap().starts_with("video_"));
        assert_eq!(object["object"], "video");
        assert_eq!(object["model"], "model");
        assert_eq!(object["status"], "queued");
        assert_eq!(object["progress"], 0);
        assert_eq!(object["completed_at"], Value::Null);
        assert_eq!(object["prompt"], "a boat");
        assert_eq!(object["size"], "720x1280");
        assert_eq!(object["seconds"], "4");
        assert_eq!(object["error"], Value::Null);
        assert_eq!(object["remixed_from_video_id"], Value::Null);
        assert_eq!(
            object["expires_at"].as_u64().unwrap() - object["created_at"].as_u64().unwrap(),
            RETENTION_SECS
        );
        store.mark_in_progress(&job);
        let object = job.lock().unwrap().object();
        assert_eq!(object["status"], "in_progress");
        assert_eq!(object["progress"], 50);
        assert!(store.complete(&job, vec![1, 2, 3], "video/mp4".to_string()));
        let object = job.lock().unwrap().object();
        assert_eq!(object["status"], "completed");
        assert_eq!(object["progress"], 100);
        assert!(object["completed_at"].is_u64());
    }

    #[test]
    fn ownership_scopes_every_access() {
        let store = store();
        let job = create(&store, "owner-a");
        let id = job.lock().unwrap().id.clone();
        assert!(store.get("owner-a", &id).is_some());
        assert!(store.get("owner-b", &id).is_none());
        assert!(store.get("owner-a", "video_nope").is_none());
        assert_eq!(store.list("owner-a").len(), 1);
        assert!(store.list("owner-b").is_empty());
        assert!(store.remove("owner-b", &id).is_none());
        assert!(store.remove("owner-a", &id).is_some());
        assert!(store.get("owner-a", &id).is_none());
        // A removed record never completes into the store.
        assert!(!store.complete(&job, vec![1], "video/mp4".to_string()));
    }

    #[test]
    fn active_caps_answer_429() {
        let store = VideoStore::new(2, 3, 64, 512, 3600);
        let _a = create(&store, "owner-a");
        let _b = create(&store, "owner-a");
        // Per-token cap.
        let error = store
            .create("owner-a", "model", "x", "4", "720x1280")
            .unwrap_err();
        assert_eq!(error.status, 429);
        assert_eq!(error.code, "video_limit");
        // Another token still fits under the total cap.
        let _c = create(&store, "owner-b");
        // Total cap.
        let error = store
            .create("owner-c", "model", "x", "4", "720x1280")
            .unwrap_err();
        assert_eq!(error.status, 429);
        // A finished job frees its active slot.
        store.fail(&_a, "video_generation_failed", "nope".to_string());
        assert!(
            store
                .create("owner-a", "model", "x", "4", "720x1280")
                .is_ok()
        );
        let object = _a.lock().unwrap().object();
        assert_eq!(object["status"], "failed");
        assert_eq!(object["error"]["code"], "video_generation_failed");
        assert_eq!(object["error"]["message"], "nope");
    }

    #[test]
    fn record_cap_evicts_oldest_finished() {
        let store = VideoStore::new(10, 10, 3, 512, 3600);
        let first = create(&store, "owner-a");
        store.fail(&first, "video_generation_failed", "nope".to_string());
        let second = create(&store, "owner-a");
        let _third = create(&store, "owner-a");
        // The fourth create evicts the finished first,
        // never a running job.
        let _fourth = create(&store, "owner-a");
        let first_id = first.lock().unwrap().id.clone();
        assert!(store.get("owner-a", &first_id).is_none());
        assert_eq!(store.list("owner-a").len(), 3);
        // All running at the record cap: 429.
        store.mark_in_progress(&second);
        let error = store
            .create("owner-a", "model", "x", "4", "720x1280")
            .unwrap_err();
        assert_eq!(error.status, 429);
    }

    #[test]
    fn byte_cap_evicts_oldest_finished() {
        let store = VideoStore::new(10, 10, 64, 10, 3600);
        let first = create(&store, "owner-a");
        assert!(store.complete(&first, vec![0; 8], "video/mp4".to_string()));
        let second = create(&store, "owner-a");
        // 8 + 8 past the 10-byte cap: the first evicts.
        assert!(store.complete(&second, vec![0; 8], "video/mp4".to_string()));
        let first_id = first.lock().unwrap().id.clone();
        assert!(store.get("owner-a", &first_id).is_none());
        // Bytes past the whole cap cannot fit.
        let third = create(&store, "owner-a");
        assert!(!store.complete(&third, vec![0; 11], "video/mp4".to_string()));
    }

    #[test]
    fn retention_expiry_answers_gone() {
        let store = VideoStore::new(2, 4, 64, 512, 0);
        let job = create(&store, "owner-a");
        let id = job.lock().unwrap().id.clone();
        // Zero retention: the record is already expired
        // on the next access.
        assert!(store.get("owner-a", &id).is_none());
        assert!(store.list("owner-a").is_empty());
    }

    #[test]
    fn list_is_newest_first() {
        let store = store();
        let first = create(&store, "owner-a");
        first.lock().unwrap().created_at -= 10;
        let second = create(&store, "owner-a");
        let listed = store.list("owner-a");
        assert_eq!(listed.len(), 2);
        let listed_id = listed[0].lock().unwrap().id.clone();
        let second_id = second.lock().unwrap().id.clone();
        assert_eq!(listed_id, second_id);
    }
}
