//! AB.4 browser evidence index and retention.
//!
//! Evidence entries keep references, digests and masked excerpts only. Raw page text,
//! raw screenshots and credentials are never stored here; the screenshots sent to a
//! visual provider are handled by the browser/visual pipeline, and retention stores a
//! digest of the masked screenshot instead of the image bytes.
//!
//! The store lives inside one profile directory (owner boundary by path). Entries carry
//! owner/task/agent identities so callers can list, delete and prune without crossing
//! profiles. Retention (max entries + max age) is applied on record and can be tuned by
//! the owner; explicit owner deletion removes matching entries immediately.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const EVIDENCE_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceRetention {
    pub max_entries: usize,
    pub max_age_seconds: i64,
    /// Keep the masked excerpt short; digests + source link are the durable record.
    pub max_excerpt_chars: usize,
}

impl Default for EvidenceRetention {
    fn default() -> Self {
        Self {
            max_entries: 256,
            max_age_seconds: 7 * 24 * 60 * 60,
            max_excerpt_chars: 240,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrowserEvidenceEntry {
    pub id: String,
    pub owner: String,
    pub workload_id: String,
    pub task_id: String,
    pub agent_id: String,
    pub project_id: String,
    pub url: String,
    pub title: String,
    pub retrieved_at: i64,
    pub observation_generation: u64,
    pub observation_mode: String,
    pub dom_digest: String,
    pub accessibility_digest: String,
    /// Digest of the already-masked screenshot bytes, when a screenshot was observed.
    pub sanitized_screenshot_digest: Option<String>,
    pub screenshot_masked: bool,
    pub privacy_masked: bool,
    pub privacy_masked_regions: usize,
    /// Stable application reference (`browser:<session>`), not a copy of the page.
    pub source_reference: String,
    pub sanitized_excerpt: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct EvidenceFile {
    version: u32,
    entries: Vec<BrowserEvidenceEntry>,
}

impl Default for EvidenceFile {
    fn default() -> Self {
        Self {
            version: EVIDENCE_VERSION,
            entries: Vec::new(),
        }
    }
}

#[derive(Clone, Debug)]
pub struct BrowserEvidenceStore {
    path: PathBuf,
}

impl BrowserEvidenceStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    pub fn for_profile(profile: impl AsRef<Path>) -> Self {
        Self::new(profile.as_ref().join("browser_evidence.json"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn read(&self) -> Result<EvidenceFile, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(&text).map_err(|error| error.to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Ok(EvidenceFile::default())
            }
            Err(error) => Err(error.to_string()),
        }
    }

    fn write(&self, file: &EvidenceFile) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let encoded = serde_json::to_vec_pretty(file).map_err(|error| error.to_string())?;
        let temporary = self.path.with_extension("json.tmp");
        std::fs::write(&temporary, &encoded).map_err(|error| error.to_string())?;
        if let Err(first) = std::fs::rename(&temporary, &self.path) {
            let _ = std::fs::remove_file(&self.path);
            std::fs::rename(&temporary, &self.path).map_err(|_| first.to_string())?;
        }
        Ok(())
    }

    /// Record one observation. Unchanged observations (same task, URL and digests) reuse
    /// the existing evidence entry instead of creating duplicate evidence. Retention is
    /// applied atomically with the write.
    pub fn record(
        &self,
        mut entry: BrowserEvidenceEntry,
        retention: &EvidenceRetention,
    ) -> Result<BrowserEvidenceEntry, String> {
        let mut file = self.read()?;
        if let Some(existing) = file.entries.iter().find(|existing| {
            existing.owner == entry.owner
                && existing.workload_id == entry.workload_id
                && existing.task_id == entry.task_id
                && existing.agent_id == entry.agent_id
                && existing.url == entry.url
                && existing.dom_digest == entry.dom_digest
                && existing.accessibility_digest == entry.accessibility_digest
                && existing.sanitized_screenshot_digest == entry.sanitized_screenshot_digest
        }) {
            return Ok(existing.clone());
        }
        if entry.id.trim().is_empty() {
            entry.id = evidence_id(&entry);
        }
        entry.sanitized_excerpt = entry.sanitized_excerpt.map(|excerpt| {
            let clipped: String = excerpt
                .chars()
                .take(retention.max_excerpt_chars.max(1))
                .collect();
            clipped
        });
        file.entries.push(entry.clone());
        prune_entries(&mut file.entries, retention, entry.retrieved_at);
        self.write(&file)?;
        Ok(entry)
    }

    pub fn list(&self) -> Result<Vec<BrowserEvidenceEntry>, String> {
        Ok(self.read()?.entries)
    }

    pub fn get(&self, id: &str) -> Result<Option<BrowserEvidenceEntry>, String> {
        Ok(self
            .read()?
            .entries
            .into_iter()
            .find(|entry| entry.id == id))
    }

    pub fn list_for_task(
        &self,
        owner: &str,
        workload_id: &str,
        task_id: &str,
    ) -> Result<Vec<BrowserEvidenceEntry>, String> {
        Ok(self
            .read()?
            .entries
            .into_iter()
            .filter(|entry| {
                entry.owner == owner && entry.workload_id == workload_id && entry.task_id == task_id
            })
            .collect())
    }

    /// Explicit owner deletion of one evidence entry.
    pub fn delete(&self, id: &str) -> Result<bool, String> {
        let mut file = self.read()?;
        let before = file.entries.len();
        file.entries.retain(|entry| entry.id != id);
        let removed = before != file.entries.len();
        if removed {
            self.write(&file)?;
        }
        Ok(removed)
    }

    /// Explicit owner deletion of all evidence for one task.
    pub fn delete_for_task(
        &self,
        owner: &str,
        workload_id: &str,
        task_id: &str,
    ) -> Result<usize, String> {
        let mut file = self.read()?;
        let before = file.entries.len();
        file.entries.retain(|entry| {
            !(entry.owner == owner && entry.workload_id == workload_id && entry.task_id == task_id)
        });
        let removed = before - file.entries.len();
        if removed > 0 {
            self.write(&file)?;
        }
        Ok(removed)
    }

    /// Apply retention policy explicitly (for example at startup or after owner changes).
    pub fn prune(&self, retention: &EvidenceRetention, now: i64) -> Result<usize, String> {
        let mut file = self.read()?;
        let before = file.entries.len();
        prune_entries(&mut file.entries, retention, now);
        let removed = before - file.entries.len();
        if removed > 0 {
            self.write(&file)?;
        }
        Ok(removed)
    }

    pub fn count(&self) -> Result<usize, String> {
        Ok(self.read()?.entries.len())
    }
}

fn prune_entries(entries: &mut Vec<BrowserEvidenceEntry>, retention: &EvidenceRetention, now: i64) {
    if retention.max_age_seconds > 0 {
        entries.retain(|entry| now.saturating_sub(entry.retrieved_at) <= retention.max_age_seconds);
    }
    if retention.max_entries > 0 && entries.len() > retention.max_entries {
        entries.sort_by_key(|entry| entry.retrieved_at);
        let remove = entries.len() - retention.max_entries;
        entries.drain(0..remove);
    }
}

pub fn digest_bytes(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}

fn evidence_id(entry: &BrowserEvidenceEntry) -> String {
    let seed = format!(
        "{}|{}|{}|{}|{}|{}|{}|{}",
        entry.owner,
        entry.workload_id,
        entry.task_id,
        entry.agent_id,
        entry.url,
        entry.observation_generation,
        entry.dom_digest,
        entry.sanitized_screenshot_digest.as_deref().unwrap_or("")
    );
    format!("ev-{}", &digest_bytes(seed.as_bytes())[..20])
}

/// Build an evidence entry from a masked visual observation. The caller provides the
/// already-masked screenshot bytes (if any); only their digest is stored.
#[allow(clippy::too_many_arguments)]
pub fn evidence_from_observation(
    owner: &str,
    workload_id: &str,
    task_id: &str,
    agent_id: &str,
    project_id: &str,
    source_reference: &str,
    observation_mode: &str,
    observation: &crate::visual::VisualObservation,
    masked_screenshot_png_base64: Option<&str>,
    retrieved_at: i64,
) -> BrowserEvidenceEntry {
    let dom_digest = digest_bytes(observation.dom_text.as_bytes());
    let accessibility_joined = observation
        .accessibility
        .iter()
        .map(|node| format!("{}:{}:{}", node.role, node.label, node.bounds_css.is_some()))
        .collect::<Vec<_>>()
        .join("|");
    let accessibility_digest = digest_bytes(accessibility_joined.as_bytes());
    let sanitized_screenshot_digest = masked_screenshot_png_base64
        .filter(|_| observation.privacy.screenshot_masked)
        .map(|data| digest_bytes(data.as_bytes()));
    let excerpt = if observation.dom_text.trim().is_empty() {
        None
    } else {
        Some(observation.dom_text.chars().take(240).collect())
    };
    BrowserEvidenceEntry {
        id: String::new(),
        owner: owner.to_string(),
        workload_id: workload_id.to_string(),
        task_id: task_id.to_string(),
        agent_id: agent_id.to_string(),
        project_id: project_id.to_string(),
        url: observation.url.clone(),
        title: observation.title.clone(),
        retrieved_at,
        observation_generation: observation.revision,
        observation_mode: observation_mode.to_string(),
        dom_digest,
        accessibility_digest,
        sanitized_screenshot_digest,
        screenshot_masked: observation
            .screenshot
            .as_ref()
            .is_some_and(|_| observation.privacy.screenshot_masked),
        privacy_masked: observation.privacy.masked,
        privacy_masked_regions: observation.privacy.masked_regions,
        source_reference: source_reference.to_string(),
        sanitized_excerpt: excerpt,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::visual::{
        AccessibilityNode, ViewportScreenshot, VisualObservation, VisualPrivacyReport,
    };

    fn observation(text: &str) -> VisualObservation {
        VisualObservation {
            url: "https://docs.example/install".into(),
            title: "Install docs".into(),
            revision: 9,
            dom_text: text.into(),
            elements: Vec::new(),
            accessibility: vec![AccessibilityNode {
                id: "1".into(),
                role: "button".into(),
                label: "Next".into(),
                bounds_css: Some((10, 20, 80, 24)),
            }],
            screenshot: Some(ViewportScreenshot {
                png_base64: "iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB".into(),
                width_px: 1280,
                height_px: 720,
                device_pixel_ratio_milli: 1000,
                zoom_milli: 1000,
                scroll_x_px: 0,
                scroll_y_px: 0,
                revision: 9,
            }),
            privacy: VisualPrivacyReport {
                masked: true,
                screenshot_masked: true,
                masked_regions: 1,
                ..VisualPrivacyReport::default()
            },
        }
    }

    fn entry(text: &str, retrieved_at: i64) -> BrowserEvidenceEntry {
        let mut visual = observation(text);
        visual.dom_text = text.into();
        evidence_from_observation(
            "alice",
            "workload-a",
            "task-a",
            "agent-a",
            "project-a",
            "browser:scheduler/task-a",
            "hybrid",
            &visual,
            Some("MASKED_PNG_DATA"),
            retrieved_at,
        )
    }

    #[test]
    fn evidence_stores_references_digests_and_masked_excerpts_only() {
        let dir = tempfile::tempdir().unwrap();
        let store = BrowserEvidenceStore::for_profile(dir.path());
        let retention = EvidenceRetention::default();
        let mut value = entry("Token: SUPERSECRET123 appears in raw page", 1_000);
        value.sanitized_excerpt = Some("Token: *** appears in raw page".into());
        let saved = store.record(value, &retention).unwrap();
        assert!(saved.id.starts_with("ev-"));
        assert_eq!(saved.observation_generation, 9);
        assert_eq!(
            saved.sanitized_screenshot_digest.as_deref().map(str::len),
            Some(64)
        );
        assert!(saved.screenshot_masked);
        assert!(saved.privacy_masked);
        // The file keeps metadata/digests/masked excerpt; raw text and raw image never reach it.
        let raw = std::fs::read_to_string(store.path()).unwrap();
        assert!(!raw.contains("SUPERSECRET123"));
        assert!(!raw.contains("iVBORw0KGgoAAAANSUhEUgAAAAEAAAAB"));
        assert!(!raw.contains("MASKED_PNG_DATA"));
        assert!(raw.contains(&saved.dom_digest));
        assert!(raw.contains("Install docs"));
        assert_eq!(
            store
                .list_for_task("alice", "workload-a", "task-a")
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .list_for_task("bob", "workload-a", "task-a")
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn unchanged_observations_reuse_evidence_and_screenshots_are_optional() {
        let dir = tempfile::tempdir().unwrap();
        let store = BrowserEvidenceStore::for_profile(dir.path());
        let retention = EvidenceRetention::default();
        let first = store.record(entry("same page", 1_000), &retention).unwrap();
        let second = store.record(entry("same page", 1_100), &retention).unwrap();
        assert_eq!(first.id, second.id);
        assert_eq!(store.count().unwrap(), 1);
        // A changed DOM digest creates new evidence.
        let changed = store
            .record(entry("changed page", 1_200), &retention)
            .unwrap();
        assert_ne!(first.id, changed.id);
        assert_eq!(store.count().unwrap(), 2);
        // Dom-only observation never claims a screenshot digest.
        let mut visual = observation("dom only");
        visual.screenshot = None;
        visual.privacy.screenshot_masked = false;
        let dom = evidence_from_observation(
            "alice",
            "workload-a",
            "task-a",
            "agent-a",
            "project-a",
            "browser:dom",
            "dom_and_accessibility",
            &visual,
            None,
            1_300,
        );
        assert!(dom.sanitized_screenshot_digest.is_none());
        assert!(!dom.screenshot_masked);
    }

    #[test]
    fn retention_prunes_by_age_and_count_and_owner_can_delete() {
        let dir = tempfile::tempdir().unwrap();
        let store = BrowserEvidenceStore::for_profile(dir.path());
        let retention = EvidenceRetention {
            max_entries: 3,
            max_age_seconds: 1_000,
            max_excerpt_chars: 40,
        };
        for index in 0..5 {
            let mut value = entry(&format!("page {index}"), 1_000 + index as i64);
            value.sanitized_excerpt = Some("x".repeat(200));
            store.record(value, &retention).unwrap();
        }
        let entries = store.list().unwrap();
        assert_eq!(entries.len(), 3, "count retention keeps only the newest");
        assert!(
            entries
                .iter()
                .all(|entry| entry.sanitized_excerpt.as_deref().unwrap().chars().count() <= 40)
        );
        assert_eq!(entries[0].retrieved_at, 1_002);
        // Age pruning removes entries older than the window (at 2003 the entry from
        // 1002 is 1001s old; entries from 1003/1004 are still within 1000s).
        let pruned = store.prune(&retention, 2_003).unwrap();
        assert_eq!(pruned, 1);
        let remaining = store.list().unwrap();
        assert_eq!(remaining.len(), 2);
        assert_eq!(remaining[0].retrieved_at, 1_003);
        // Explicit owner deletion.
        assert!(store.delete(&remaining[0].id).unwrap());
        assert_eq!(store.count().unwrap(), 1);
        assert!(store.delete(&remaining[1].id).unwrap());
        assert_eq!(store.count().unwrap(), 0);
        let saved = store.record(entry("another", 3_000), &retention).unwrap();
        assert_eq!(
            store
                .delete_for_task("alice", "workload-a", "task-a")
                .unwrap(),
            1
        );
        assert!(store.get(&saved.id).unwrap().is_none());
    }

    #[test]
    fn separate_profiles_keep_evidence_boundaries() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let store_a = BrowserEvidenceStore::for_profile(first.path());
        let store_b = BrowserEvidenceStore::for_profile(second.path());
        store_a
            .record(entry("profile a", 1_000), &EvidenceRetention::default())
            .unwrap();
        assert_eq!(store_a.count().unwrap(), 1);
        assert_eq!(store_b.count().unwrap(), 0);
    }
}
