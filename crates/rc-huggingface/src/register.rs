//! HF.4 local runtime bindings and the verified local prompt contract.
//!
//! A binding is a local profile record: it points at an approved library by its
//! portable id and relative file paths, names the runtime/model the owner
//! explicitly registered, and keeps test evidence keyed to that binding. It never
//! holds credentials, signed URLs or absolute library paths, and removing a
//! binding never deletes the verified model files.

use crate::gguf::RuntimeKind;
use crate::library::{LibraryId, validate_relative};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const BINDING_STORE_VERSION: u32 = 1;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalTestResult {
    pub runtime: RuntimeKind,
    pub model: String,
    pub ok: bool,
    pub detail: String,
    pub at: i64,
}

/// One owner-approved registration of a downloaded model in a local runtime.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeBinding {
    pub version: u32,
    pub id: String,
    pub owner: String,
    pub repo_id: String,
    pub commit: String,
    pub variant: String,
    pub library_id: LibraryId,
    pub runtime: RuntimeKind,
    /// Ollama model name or llama.cpp binding label shown to the owner.
    pub registered_model: String,
    /// Relative paths inside the library (never absolute paths).
    pub relative_files: Vec<String>,
    pub projector: Option<String>,
    /// True when the runtime made its own physical copy of the weights.
    pub copy_required: bool,
    pub created_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_test: Option<LocalTestResult>,
    /// Optional bounded installation performance probe, kept separately from any
    /// standardized quality result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_benchmark: Option<InstallationProbe>,
    /// Kept after unregistration as honest history; `removed_at` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub removed_at: Option<i64>,
}

impl RuntimeBinding {
    pub fn validate(&self) -> Result<(), String> {
        if self.version != BINDING_STORE_VERSION
            || self.id.trim().is_empty()
            || self.owner.trim().is_empty()
            || self.repo_id.trim().is_empty()
            || self.commit.trim().is_empty()
            || self.variant.trim().is_empty()
            || self.registered_model.trim().is_empty()
            || self.relative_files.is_empty()
        {
            return Err("invalid runtime binding".into());
        }
        for path in &self.relative_files {
            validate_relative(path).map_err(|_| "invalid relative path".to_string())?;
        }
        if let Some(projector) = &self.projector {
            validate_relative(projector).map_err(|_| "invalid projector path".to_string())?;
        }
        Ok(())
    }

    pub fn active(&self) -> bool {
        self.removed_at.is_none()
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindingStore {
    pub version: u32,
    #[serde(default)]
    pub bindings: Vec<RuntimeBinding>,
}

impl Default for BindingStore {
    fn default() -> Self {
        Self {
            version: BINDING_STORE_VERSION,
            bindings: Vec::new(),
        }
    }
}

impl BindingStore {
    pub fn load(path: &Path) -> Result<Self, String> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let text =
            std::fs::read_to_string(path).map_err(|_| "binding store unreadable".to_string())?;
        let store: Self =
            serde_json::from_str(&text).map_err(|_| "binding store invalid".to_string())?;
        if store.version != BINDING_STORE_VERSION {
            return Err("unsupported binding store version".into());
        }
        for binding in &store.bindings {
            binding.validate()?;
        }
        Ok(store)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|_| "binding store io".to_string())?;
        }
        let bytes =
            serde_json::to_vec_pretty(self).map_err(|_| "binding store encode".to_string())?;
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, bytes).map_err(|_| "binding store io".to_string())?;
        std::fs::rename(&temp, path).map_err(|_| "binding store io".to_string())
    }

    /// Insert or replace the active binding with the same id.
    pub fn upsert(&mut self, binding: RuntimeBinding) -> Result<(), String> {
        binding.validate()?;
        if let Some(existing) = self.bindings.iter_mut().find(|item| item.id == binding.id) {
            *existing = binding;
        } else {
            self.bindings.push(binding);
        }
        Ok(())
    }

    pub fn active(&self, id: &str) -> Option<&RuntimeBinding> {
        self.bindings
            .iter()
            .find(|binding| binding.id == id && binding.active())
    }

    pub fn list_active(&self, owner: &str) -> Vec<RuntimeBinding> {
        self.bindings
            .iter()
            .filter(|binding| binding.owner == owner && binding.active())
            .cloned()
            .collect()
    }

    /// Unregister one binding by marking it removed. Files are never touched.
    pub fn unregister(&mut self, id: &str, now: i64) -> Option<RuntimeBinding> {
        let binding = self.bindings.iter_mut().find(|item| item.id == id)?;
        if binding.removed_at.is_none() {
            binding.removed_at = Some(now);
        }
        Some(binding.clone())
    }
}

/// One local prompt request for a registered binding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalPromptRequest {
    pub runtime: RuntimeKind,
    pub registered_model: String,
    pub prompt: String,
    pub max_tokens: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LocalPromptReply {
    pub runtime: RuntimeKind,
    pub model: String,
    pub text: String,
}

/// A live local inference adapter or a recording backend used by tests.
/// One measured generation on this machine. Token counts are kept only when the
/// backend actually reported them; nothing is estimated here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BenchmarkSample {
    pub prompt_tokens: Option<u64>,
    pub answer_tokens: Option<u64>,
    pub elapsed_ms: u64,
}

/// Result of the optional bounded, cancellable installation performance probe.
/// It is explicitly labelled as a probe, never as a standardized model quality
/// score and never as a provider benchmark.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallationProbe {
    pub runtime: RuntimeKind,
    pub model: String,
    pub samples: Vec<BenchmarkSample>,
    pub total_ms: u64,
    pub at: i64,
    pub cancelled: bool,
    pub max_tokens: u32,
    /// Median measured answer tokens per second, in tenths; `None` when the
    /// backend did not report token counts.
    pub answer_tokens_per_second_tenths: Option<u64>,
}

impl InstallationProbe {
    pub fn from_samples(
        runtime: RuntimeKind,
        model: String,
        samples: Vec<BenchmarkSample>,
        total_ms: u64,
        at: i64,
        cancelled: bool,
        max_tokens: u32,
    ) -> Self {
        let mut rates: Vec<u64> = samples
            .iter()
            .filter_map(|sample| {
                let tokens = sample.answer_tokens?;
                if sample.elapsed_ms == 0 || tokens == 0 {
                    return None;
                }
                Some(tokens.saturating_mul(10_000) / sample.elapsed_ms)
            })
            .collect();
        rates.sort_unstable();
        let median = if rates.is_empty() {
            None
        } else {
            Some(rates[rates.len() / 2])
        };
        Self {
            runtime,
            model,
            samples,
            total_ms,
            at,
            cancelled,
            max_tokens,
            answer_tokens_per_second_tenths: median,
        }
    }

    pub fn tokens_per_second(&self) -> Option<f64> {
        self.answer_tokens_per_second_tenths
            .map(|tenths| tenths as f64 / 10.0)
    }
}

pub trait LocalPromptBackend {
    fn prompt(&mut self, request: &LocalPromptRequest) -> Result<LocalPromptReply, String>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn binding(id: &str) -> RuntimeBinding {
        RuntimeBinding {
            version: BINDING_STORE_VERSION,
            id: id.into(),
            owner: "alice".into(),
            repo_id: "org/model".into(),
            commit: "0123456789abcdef".into(),
            variant: "Q8_0".into(),
            library_id: LibraryId::parse("a1b2c3d4-e5f6-4a7b-8c9d-0e1f2a3b4c5d").unwrap(),
            runtime: RuntimeKind::Ollama,
            registered_model: "hf-model:q8".into(),
            relative_files: vec!["model-Q8_0.gguf".into()],
            projector: None,
            copy_required: true,
            created_at: 10,
            last_test: None,
            last_benchmark: None,
            removed_at: None,
        }
    }

    #[test]
    fn bindings_are_owner_scoped_portable_and_removal_keeps_history_without_paths() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("model-bindings.json");
        let mut store = BindingStore::default();
        store.upsert(binding("b1")).unwrap();
        let mut other = binding("b2");
        other.owner = "bob".into();
        store.upsert(other).unwrap();
        store.save(&path).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(!raw.contains("/home") && !raw.contains("hf_secret"));
        let mut reloaded = BindingStore::load(&path).unwrap();
        assert_eq!(reloaded.list_active("alice").len(), 1);
        assert_eq!(reloaded.list_active("bob").len(), 1);
        let removed = reloaded.unregister("b1", 99).unwrap();
        assert_eq!(removed.removed_at, Some(99));
        assert!(reloaded.active("b1").is_none());
        assert_eq!(reloaded.list_active("alice").len(), 0);
        assert!(reloaded.bindings.iter().any(|item| item.id == "b1"));
        // A path escape and an absolute path are refused.
        let mut bad = binding("bad");
        bad.relative_files = vec!["../escape.gguf".into()];
        assert!(store.upsert(bad).is_err());
        let mut absolute = binding("abs");
        absolute.relative_files = vec!["/abs/model.gguf".into()];
        assert!(store.upsert(absolute).is_err());
    }

    #[test]
    fn installation_probe_uses_only_reported_tokens_and_marks_cancellation() {
        let runtime = RuntimeKind::Ollama;
        let samples = vec![
            BenchmarkSample {
                prompt_tokens: Some(8),
                answer_tokens: Some(10),
                elapsed_ms: 1000,
            },
            BenchmarkSample {
                prompt_tokens: Some(8),
                answer_tokens: Some(20),
                elapsed_ms: 1000,
            },
            BenchmarkSample {
                prompt_tokens: Some(8),
                answer_tokens: Some(30),
                elapsed_ms: 1000,
            },
        ];
        let probe =
            InstallationProbe::from_samples(runtime, "m".into(), samples, 3000, 50, false, 32);
        assert_eq!(probe.answer_tokens_per_second_tenths, Some(200));
        assert_eq!(probe.tokens_per_second(), Some(20.0));
        assert!(!probe.cancelled);
        let no_counts = InstallationProbe::from_samples(
            runtime,
            "m".into(),
            vec![BenchmarkSample {
                prompt_tokens: None,
                answer_tokens: None,
                elapsed_ms: 700,
            }],
            700,
            51,
            true,
            32,
        );
        assert_eq!(no_counts.answer_tokens_per_second_tenths, None);
        assert!(no_counts.cancelled);
        assert_eq!(no_counts.samples.len(), 1);
    }
}
