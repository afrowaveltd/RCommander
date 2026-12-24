//! HF.4 groundwork — GGUF variant selection and a reviewed registration plan.
//! Actual engine import/execution stays behind a separate verified adapter.

use crate::hub::FileEntry;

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
}
