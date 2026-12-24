//! HF.4 groundwork — GGUF variant selection and a reviewed registration plan.
//! Actual engine import/execution stays behind a separate verified adapter.

use crate::hub::FileEntry;
use rc_core::hardware::{DeviceMemoryFacts, Fit, MemoryFacts};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GgufVariant {
    pub name: String,
    pub quantization: Option<String>,
    pub shards: Vec<FileEntry>,
    pub projector: Option<FileEntry>,
    pub total_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GgufError {
    NoVariant,
    IncompleteShards(String),
    StrataUnsupported,
    EngineUnavailable,
    InvalidPlan,
    NotGguf,
    UnsupportedVersion,
    Truncated,
}

/// Verified facts read from an actual GGUF file header, never guessed from its
/// extension. Compatibility is decided from these bytes, not from the name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GgufInfo {
    pub version: u32,
    pub tensor_count: u64,
    pub metadata_count: u64,
    pub architecture: Option<String>,
    pub name: Option<String>,
}

const GGUF_METADATA_BUDGET: usize = 8 * 1024 * 1024;
const GGUF_STRING_LIMIT: u64 = 1024 * 1024;

/// Inspect the GGUF header and leading metadata of `path`.
///
/// A file with a `.gguf` extension but a missing magic, unsupported version or
/// truncated header is refused with a typed error. Only a bounded prefix is read
/// and metadata parsing is capped, so a hostile file cannot exhaust memory.
pub fn inspect_gguf_file(path: &Path) -> Result<GgufInfo, GgufError> {
    let mut file = std::fs::File::open(path).map_err(|_| GgufError::Truncated)?;
    let mut prefix = Vec::new();
    file.by_ref()
        .take(GGUF_METADATA_BUDGET as u64 + 32)
        .read_to_end(&mut prefix)
        .map_err(|_| GgufError::Truncated)?;
    inspect_gguf_bytes(&prefix)
}

/// Inspect a GGUF header from bytes already in memory (bounded prefix).
pub fn inspect_gguf_bytes(bytes: &[u8]) -> Result<GgufInfo, GgufError> {
    if bytes.len() < 24 {
        if bytes.len() >= 4 && &bytes[..4] != b"GGUF" {
            return Err(GgufError::NotGguf);
        }
        return Err(GgufError::Truncated);
    }
    if &bytes[..4] != b"GGUF" {
        return Err(GgufError::NotGguf);
    }
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if !(1..=3).contains(&version) {
        return Err(GgufError::UnsupportedVersion);
    }
    let tensor_count = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    let metadata_count = u64::from_le_bytes(bytes[16..24].try_into().unwrap());
    let mut info = GgufInfo {
        version,
        tensor_count,
        metadata_count,
        architecture: None,
        name: None,
    };
    if version == 1 {
        // Version 1 used narrower length fields; the header is valid but its
        // metadata is not interpreted here.
        return Ok(info);
    }
    let mut cursor = Cursor {
        bytes,
        position: 24,
    };
    for _ in 0..metadata_count.min(4096) {
        let Ok(key) = cursor.string() else {
            break;
        };
        let Ok(value_type) = cursor.u32() else {
            break;
        };
        if matches!(value_type, 8) && (key == "general.architecture" || key == "general.name") {
            match cursor.string() {
                Ok(value) => {
                    if key == "general.architecture" {
                        info.architecture = Some(value);
                    } else {
                        info.name = Some(value);
                    }
                }
                Err(_) => break,
            }
            continue;
        }
        if cursor.skip_value(value_type).is_err() {
            break;
        }
        if info.architecture.is_some() && info.name.is_some() {
            break;
        }
    }
    Ok(info)
}

struct Cursor<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl Cursor<'_> {
    fn take(&mut self, count: usize) -> Result<&[u8], GgufError> {
        let end = self
            .position
            .checked_add(count)
            .ok_or(GgufError::Truncated)?;
        let slice = self
            .bytes
            .get(self.position..end)
            .ok_or(GgufError::Truncated)?;
        self.position = end;
        Ok(slice)
    }

    fn u32(&mut self) -> Result<u32, GgufError> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64, GgufError> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn string(&mut self) -> Result<String, GgufError> {
        let length = self.u64()?;
        if length > GGUF_STRING_LIMIT {
            return Err(GgufError::Truncated);
        }
        let bytes = self.take(length as usize)?;
        String::from_utf8(bytes.to_vec()).map_err(|_| GgufError::Truncated)
    }

    fn skip_value(&mut self, value_type: u32) -> Result<(), GgufError> {
        self.skip_value_depth(value_type, 0)
    }

    fn skip_value_depth(&mut self, value_type: u32, depth: u8) -> Result<(), GgufError> {
        if depth > 8 {
            return Err(GgufError::Truncated);
        }
        let fixed = match value_type {
            0 | 1 | 7 => Some(1),
            2 | 3 => Some(2),
            4..=6 => Some(4),
            8 => {
                self.string()?;
                None
            }
            9 => {
                let item_type = self.u32()?;
                let count = self.u64()?;
                if count > 1_000_000 {
                    return Err(GgufError::Truncated);
                }
                for _ in 0..count {
                    self.skip_value_depth(item_type, depth + 1)?;
                }
                None
            }
            10..=12 => Some(8),
            _ => return Err(GgufError::Truncated),
        };
        if let Some(size) = fixed {
            self.take(size)?;
        }
        Ok(())
    }
}

/// Runtime families this build can reason about from verified evidence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeKind {
    Ollama,
    LlamaCpp,
    Strata,
}

impl RuntimeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ollama => "ollama",
            Self::LlamaCpp => "llama.cpp",
            Self::Strata => "strata",
        }
    }
    pub fn label_key(self) -> &'static str {
        match self {
            Self::Ollama => "hf.register.runtime.ollama",
            Self::LlamaCpp => "hf.register.runtime.llama_cpp",
            Self::Strata => "hf.register.runtime.strata",
        }
    }
}

impl std::fmt::Display for RuntimeKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.label())
    }
}

/// What was actually observed about one runtime. Only `present` and
/// `can_register_gguf` are permissions to offer registration; a filename or an
/// extension never grants either.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeEvidence {
    pub kind: RuntimeKind,
    pub present: bool,
    pub version: Option<String>,
    pub can_register_gguf: bool,
    pub copies_bytes: bool,
    /// Safe, bounded explanation of the capability or its absence.
    pub detail: Option<String>,
}

/// Memory facts used for the plain-language recommendation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct HardwareEvidence {
    pub ram_available: Option<u64>,
    pub ram_total: Option<u64>,
    pub vram_available: Option<u64>,
    pub vram_total: Option<u64>,
}

impl HardwareEvidence {
    /// Read this machine's actual memory and device memory once.
    pub fn now() -> Self {
        let ram = MemoryFacts::now();
        let vram = DeviceMemoryFacts::now();
        Self {
            ram_available: ram.available_bytes,
            ram_total: ram.total_bytes,
            vram_available: vram.available_bytes,
            vram_total: vram.total_bytes,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RuntimeAdvice {
    pub kind: RuntimeKind,
    pub available: bool,
    pub recommended: bool,
    pub can_register: bool,
    pub copy_required: bool,
    pub extra_copy_bytes: u64,
    pub reason_key: &'static str,
    pub estimated_need_bytes: Option<u64>,
    pub ram_fit: Fit,
    pub vram_fit: Fit,
}

pub const DEFAULT_LOCAL_CONTEXT: u64 = 4096;

/// Build a plain-language recommendation for each observed runtime from verified
/// capability and real memory readings. Estimates are labelled as estimates.
pub fn advise_runtimes(
    evidence: &[RuntimeEvidence],
    weights_bytes: u64,
    projector_bytes: u64,
    context_tokens: u64,
    hardware: &HardwareEvidence,
) -> Vec<RuntimeAdvice> {
    let total_weights = weights_bytes.saturating_add(projector_bytes);
    let need = rc_core::hardware::estimated_need_bytes(Some(total_weights), Some(context_tokens));
    let ram = MemoryFacts::known(hardware.ram_available, hardware.ram_total);
    let vram = MemoryFacts::known(hardware.vram_available, hardware.vram_total);
    let ram_fit = rc_core::hardware::fit(&need, &ram);
    let vram_fit = rc_core::hardware::fit(&need, &vram);
    let memory_ok = ram_fit.is_fits() || vram_fit.is_fits();
    let memory_known = ram_fit != Fit::Unknown || vram_fit != Fit::Unknown;
    let mut advice: Vec<RuntimeAdvice> = evidence
        .iter()
        .map(|item| {
            let available = item.present && item.can_register_gguf;
            let mut reason_key = if !item.present {
                "hf.register.advice.not_found"
            } else if !item.can_register_gguf {
                "hf.register.advice.unsupported"
            } else if !memory_known {
                "hf.register.advice.memory_unknown"
            } else if !memory_ok {
                "hf.register.advice.low_memory"
            } else {
                ""
            };
            if reason_key.is_empty() {
                reason_key = match item.kind {
                    RuntimeKind::LlamaCpp => "hf.register.advice.llama_cpp_direct",
                    RuntimeKind::Ollama => "hf.register.advice.ollama_copy",
                    RuntimeKind::Strata => "hf.register.advice.unsupported",
                };
            }
            RuntimeAdvice {
                kind: item.kind,
                available,
                recommended: false,
                can_register: available,
                copy_required: available && item.copies_bytes,
                extra_copy_bytes: if available && item.copies_bytes {
                    total_weights
                } else {
                    0
                },
                reason_key,
                estimated_need_bytes: need.estimated_need_bytes,
                ram_fit,
                vram_fit,
            }
        })
        .collect();
    // Prefer a runtime that references the verified file in place and fits the
    // machine; Ollama is the alternative when it must copy bytes.
    let preferred = advice
        .iter()
        .position(|item| {
            item.available
                && !item.copy_required
                && item.reason_key == "hf.register.advice.llama_cpp_direct"
        })
        .or_else(|| {
            advice.iter().position(|item| {
                item.available && item.reason_key == "hf.register.advice.ollama_copy"
            })
        })
        .or_else(|| {
            advice.iter().position(|item| {
                item.available && item.reason_key.starts_with("hf.register.advice.")
            })
        });
    if let Some(index) = preferred
        && !advice[index].reason_key.contains("low_memory")
        && !advice[index].reason_key.contains("memory_unknown")
        && !advice[index].reason_key.contains("not_found")
        && !advice[index].reason_key.contains("unsupported")
    {
        advice[index].recommended = true;
        for (position, item) in advice.iter_mut().enumerate() {
            if position != index
                && item.available
                && !item.copy_required
                && item.reason_key == "hf.register.advice.llama_cpp_direct"
            {
                item.reason_key = "hf.register.advice.alternative";
            }
        }
    }
    advice
}

/// The exact command line that would load this binding in llama.cpp. It is data
/// shown to the owner; nothing is executed by this function.
pub fn llama_cpp_command(
    program: &Path,
    first_shard: &Path,
    projector: Option<&Path>,
    context_tokens: u64,
    port: u16,
) -> Vec<String> {
    let mut command = vec![
        program.to_string_lossy().into_owned(),
        "-m".into(),
        first_shard.to_string_lossy().into_owned(),
        "--host".into(),
        "127.0.0.1".into(),
        "--port".into(),
        port.to_string(),
        "--ctx-size".into(),
        context_tokens.to_string(),
    ];
    if let Some(projector) = projector {
        command.push("--mmproj".into());
        command.push(projector.to_string_lossy().into_owned());
    }
    command
}

pub fn quantization_from_name(name: &str) -> Option<String> {
    const KNOWN: &[&str] = &[
        "Q8_0", "Q6_K", "Q5_K_M", "Q5_K_S", "Q5_0", "Q5_1", "Q4_K_M", "Q4_K_S", "Q4_0", "Q4_1",
        "Q3_K_M", "Q3_K_S", "Q2_K", "F16", "F32", "BF16", "IQ4_XS", "IQ3_XXS", "IQ2_XXS",
    ];
    let upper = name.to_ascii_uppercase();
    KNOWN
        .iter()
        .find(|quant| upper.contains(**quant))
        .map(|quant| (*quant).to_string())
}

fn strip_shard_suffix(path: &str) -> (String, u32, u32) {
    let Some(stem) = path.strip_suffix(".gguf") else {
        return (path.to_string(), 1, 1);
    };
    if let Some((left, total)) = stem.rsplit_once("-of-")
        && let Some((base, current)) = left.rsplit_once('-')
        && let (Ok(current), Ok(total)) = (current.parse::<u32>(), total.parse::<u32>())
    {
        return (format!("{base}.gguf"), current, total);
    }
    (path.to_string(), 1, 1)
}

/// Group GGUF shards by variant directory/name and attach a matching mmproj
/// projector when present. Incomplete shard sets are returned separately so a
/// caller can never offer a partial variant as runnable.
pub fn detect_variants(files: &[FileEntry]) -> (Vec<GgufVariant>, Vec<String>) {
    let mut shards: std::collections::BTreeMap<(String, u32), Vec<(u32, FileEntry)>> =
        Default::default();
    let mut projectors: Vec<FileEntry> = Vec::new();
    for file in files {
        let lower = file.path.to_ascii_lowercase();
        if !lower.ends_with(".gguf") {
            continue;
        }
        let name = file
            .path
            .rsplit('/')
            .next()
            .unwrap_or(&file.path)
            .to_ascii_lowercase();
        if name.starts_with("mmproj") {
            projectors.push(file.clone());
            continue;
        }
        let (base, cur, total) = strip_shard_suffix(&file.path);
        shards
            .entry((base, total))
            .or_default()
            .push((cur, file.clone()));
    }
    let mut variants = Vec::new();
    let mut incomplete = Vec::new();
    for ((base, total), mut parts) in shards {
        let complete = total > 0
            && parts.len() as u32 == total
            && (1..=total).all(|n| parts.iter().any(|(cur, _)| *cur == n));
        if !complete {
            incomplete.push(base);
            continue;
        }
        parts.sort_by_key(|(cur, _)| *cur);
        let files: Vec<FileEntry> = parts.into_iter().map(|(_, file)| file).collect();
        let name = files[0].path.clone();
        let quantization = quantization_from_name(&name);
        let projector = projectors
            .iter()
            .find(|proj| proj.path.rsplit('/').next() == files[0].path.rsplit('/').next())
            .or_else(|| {
                projectors
                    .first()
                    .filter(|_| files.iter().all(|f| !f.path.contains('/')))
            })
            .cloned();
        let total_bytes =
            files.iter().map(|f| f.size).sum::<u64>() + projector.as_ref().map_or(0, |p| p.size);
        variants.push(GgufVariant {
            name,
            quantization,
            shards: files,
            projector,
            total_bytes,
        });
    }
    variants.sort_by(|a, b| a.name.cmp(&b.name));
    (variants, incomplete)
}

pub fn select_variant<'a>(
    variants: &'a [GgufVariant],
    quantization: &str,
) -> Option<&'a GgufVariant> {
    let wanted = quantization.to_ascii_uppercase();
    variants
        .iter()
        .find(|variant| variant.quantization.as_deref() == Some(wanted.as_str()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalEngine {
    Ollama,
    Strata,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistrationPlan {
    pub engine: LocalEngine,
    pub model_name: String,
    pub source_files: Vec<String>,
    pub projector: Option<String>,
    pub source_root: String,
    /// True when the engine requires copying bytes; disclosed before any action.
    pub copy_required: bool,
    pub convert_or_requantize: bool,
}

/// Build a registration plan without executing anything. Strata is offered only
/// when the caller has verified actual GGUF support; conversion/requantization is
/// never implicit.
pub fn plan_registration(
    variant: &GgufVariant,
    engine: LocalEngine,
    engine_available: bool,
    strata_supports_gguf: bool,
    source_root: &str,
    model_name: &str,
) -> Result<RegistrationPlan, GgufError> {
    if variant.shards.is_empty() || model_name.trim().is_empty() || source_root.trim().is_empty() {
        return Err(GgufError::InvalidPlan);
    }
    if !engine_available {
        return Err(GgufError::EngineUnavailable);
    }
    if engine == LocalEngine::Strata && !strata_supports_gguf {
        return Err(GgufError::StrataUnsupported);
    }
    Ok(RegistrationPlan {
        engine,
        model_name: model_name.trim().to_string(),
        source_files: variant.shards.iter().map(|f| f.path.clone()).collect(),
        projector: variant.projector.as_ref().map(|p| p.path.clone()),
        source_root: source_root.to_string(),
        copy_required: engine == LocalEngine::Ollama,
        convert_or_requantize: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(path: &str, size: u64) -> FileEntry {
        FileEntry {
            path: path.into(),
            size,
            oid: None,
            lfs_sha256: None,
            lfs_size: None,
        }
    }

    #[test]
    fn variants_group_shards_ignore_unrelated_quantizations_and_reject_missing_shard() {
        let files = vec![
            entry("model-Q8_0-00001-of-00002.gguf", 100),
            entry("model-Q8_0-00002-of-00002.gguf", 200),
            entry("model-Q4_K_M.gguf", 50),
            entry("model-Q8_0-00001-of-00003.gguf", 1),
            entry("mmproj-f16.gguf", 10),
            entry("README.md", 1),
        ];
        let (variants, incomplete) = detect_variants(&files);
        assert_eq!(variants.len(), 2);
        assert_eq!(incomplete.len(), 1);
        let q8 = select_variant(&variants, "Q8_0").unwrap();
        assert_eq!(q8.shards.len(), 2);
        assert_eq!(q8.total_bytes, 310);
        assert_eq!(q8.projector.as_ref().unwrap().path, "mmproj-f16.gguf");
        assert!(select_variant(&variants, "Q4_0").is_none());
        assert_eq!(
            quantization_from_name("gemma-4-26B-A4B-it-Q8_0.gguf").as_deref(),
            Some("Q8_0")
        );
    }

    #[test]
    fn registration_plan_discloses_strata_capability_copy_and_never_requantizes() {
        let variant = GgufVariant {
            name: "model-Q8_0.gguf".into(),
            quantization: Some("Q8_0".into()),
            shards: vec![entry("Q8_0/model-Q8_0.gguf", 123)],
            projector: None,
            total_bytes: 123,
        };
        assert!(matches!(
            plan_registration(
                &variant,
                LocalEngine::Strata,
                true,
                false,
                "/models",
                "gemma"
            ),
            Err(GgufError::StrataUnsupported)
        ));
        assert!(matches!(
            plan_registration(
                &variant,
                LocalEngine::Ollama,
                false,
                false,
                "/models",
                "gemma"
            ),
            Err(GgufError::EngineUnavailable)
        ));
        let plan = plan_registration(
            &variant,
            LocalEngine::Ollama,
            true,
            false,
            "/models",
            "gemma-q8",
        )
        .unwrap();
        assert!(plan.copy_required);
        assert!(!plan.convert_or_requantize);
        assert_eq!(plan.source_files, vec!["Q8_0/model-Q8_0.gguf"]);
        let direct = plan_registration(
            &variant,
            LocalEngine::Strata,
            true,
            true,
            "/models",
            "gemma-q8",
        )
        .unwrap();
        assert!(!direct.copy_required);
    }

    fn gguf_bytes(version: u32, arch: &str, name: &str) -> Vec<u8> {
        let mut bytes = b"GGUF".to_vec();
        bytes.extend(version.to_le_bytes());
        bytes.extend(1u64.to_le_bytes());
        bytes.extend(2u64.to_le_bytes());
        for (key, value) in [("general.architecture", arch), ("general.name", name)] {
            bytes.extend((key.len() as u64).to_le_bytes());
            bytes.extend(key.as_bytes());
            bytes.extend(8u32.to_le_bytes());
            bytes.extend((value.len() as u64).to_le_bytes());
            bytes.extend(value.as_bytes());
        }
        bytes
    }

    #[test]
    fn gguf_header_is_verified_from_bytes_not_extension_and_advice_uses_real_facts() {
        let info = inspect_gguf_bytes(&gguf_bytes(3, "gemma3", "Gemma Fixture")).unwrap();
        assert_eq!(info.version, 3);
        assert_eq!(info.tensor_count, 1);
        assert_eq!(info.metadata_count, 2);
        assert_eq!(info.architecture.as_deref(), Some("gemma3"));
        assert_eq!(info.name.as_deref(), Some("Gemma Fixture"));
        assert_eq!(
            inspect_gguf_bytes(b"not-a-gguf-file-but-long-enough"),
            Err(GgufError::NotGguf)
        );
        assert_eq!(
            inspect_gguf_bytes(b"GGUF\x09\x00\x00\x00"),
            Err(GgufError::Truncated)
        );
        let mut unsupported = gguf_bytes(9, "x", "y");
        unsupported.truncate(24);
        assert_eq!(
            inspect_gguf_bytes(&unsupported),
            Err(GgufError::UnsupportedVersion)
        );
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake.gguf");
        std::fs::write(&fake, b"plain text with a gguf name").unwrap();
        assert_eq!(inspect_gguf_file(&fake), Err(GgufError::NotGguf));
        let real = dir.path().join("real.gguf");
        std::fs::write(&real, gguf_bytes(3, "llama", "Model")).unwrap();
        assert_eq!(
            inspect_gguf_file(&real).unwrap().architecture.as_deref(),
            Some("llama")
        );

        let evidence = vec![
            RuntimeEvidence {
                kind: RuntimeKind::LlamaCpp,
                present: true,
                version: None,
                can_register_gguf: true,
                copies_bytes: false,
                detail: None,
            },
            RuntimeEvidence {
                kind: RuntimeKind::Ollama,
                present: true,
                version: Some("0.40.25".into()),
                can_register_gguf: true,
                copies_bytes: true,
                detail: None,
            },
            RuntimeEvidence {
                kind: RuntimeKind::Strata,
                present: true,
                version: None,
                can_register_gguf: false,
                copies_bytes: false,
                detail: Some("no GGUF file registration interface".into()),
            },
        ];
        let gib = 1024 * 1024 * 1024;
        let strong = HardwareEvidence {
            ram_available: Some(8 * gib),
            ram_total: Some(16 * gib),
            vram_available: Some(6 * gib),
            vram_total: Some(8 * gib),
        };
        let advice = advise_runtimes(&evidence, gib, 0, DEFAULT_LOCAL_CONTEXT, &strong);
        let llama = advice
            .iter()
            .find(|a| a.kind == RuntimeKind::LlamaCpp)
            .unwrap();
        assert!(llama.recommended && llama.available && !llama.copy_required);
        assert_eq!(llama.reason_key, "hf.register.advice.llama_cpp_direct");
        let ollama = advice
            .iter()
            .find(|a| a.kind == RuntimeKind::Ollama)
            .unwrap();
        assert!(!ollama.recommended && ollama.copy_required);
        assert_eq!(ollama.extra_copy_bytes, gib);
        let strata = advice
            .iter()
            .find(|a| a.kind == RuntimeKind::Strata)
            .unwrap();
        assert!(!strata.can_register);
        assert_eq!(strata.reason_key, "hf.register.advice.unsupported");
        assert!(llama.estimated_need_bytes.unwrap() > gib);

        let weak = HardwareEvidence {
            ram_available: Some(256 * 1024 * 1024),
            ram_total: Some(512 * 1024 * 1024),
            vram_available: Some(128 * 1024 * 1024),
            vram_total: Some(256 * 1024 * 1024),
        };
        let low = advise_runtimes(&evidence, gib, 0, DEFAULT_LOCAL_CONTEXT, &weak);
        assert!(low.iter().all(|item| !item.recommended));
        assert_eq!(
            low.iter()
                .find(|a| a.kind == RuntimeKind::Ollama)
                .unwrap()
                .reason_key,
            "hf.register.advice.low_memory"
        );
        let unknown = advise_runtimes(
            &evidence,
            gib,
            0,
            DEFAULT_LOCAL_CONTEXT,
            &HardwareEvidence::default(),
        );
        assert!(unknown.iter().all(|item| !item.recommended));

        let command = llama_cpp_command(
            Path::new("/usr/bin/llama-server"),
            Path::new("/models/model-Q8_0.gguf"),
            Some(Path::new("/models/mmproj.gguf")),
            4096,
            8081,
        );
        assert!(command.contains(&"--mmproj".to_string()));
        assert!(command.contains(&"/models/mmproj.gguf".to_string()));
        assert!(command.contains(&"4096".to_string()));
        assert_eq!(command[0], "/usr/bin/llama-server");
    }
}
