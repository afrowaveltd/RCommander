//! Small reproducible practical-capability suite for the local Bootstrap Agent.
//!
//! This is deliberately not a second model catalogue or a benchmark platform:
//! it reuses the existing local generation path and records a short pass/fail
//! report for five practical behaviours. A failed report never blocks setup;
//! the deterministic wizard explanations remain authoritative and available.

use serde::{Deserialize, Serialize};

pub const BOOTSTRAP_QUALIFICATION_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Capability {
    InstructionFollowing,
    UserLanguage,
    StructuredData,
    UncertaintyAdmission,
    BasicTechnicalRecommendation,
}

impl Capability {
    pub fn id(self) -> &'static str {
        match self {
            Self::InstructionFollowing => "instruction_following",
            Self::UserLanguage => "user_language",
            Self::StructuredData => "structured_data",
            Self::UncertaintyAdmission => "uncertainty_admission",
            Self::BasicTechnicalRecommendation => "basic_technical_recommendation",
        }
    }

    pub fn label_key(self) -> &'static str {
        match self {
            Self::InstructionFollowing => "bootstrap.qualification.cap.instruction",
            Self::UserLanguage => "bootstrap.qualification.cap.language",
            Self::StructuredData => "bootstrap.qualification.cap.structured",
            Self::UncertaintyAdmission => "bootstrap.qualification.cap.uncertainty",
            Self::BasicTechnicalRecommendation => "bootstrap.qualification.cap.technical",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpectedBehavior {
    ExactWord(&'static str),
    CzechSentence,
    JsonOkTrue,
    AdmitsUncertainty,
    ThreadsInRange { min: u32, max: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QualificationCase {
    pub id: &'static str,
    pub capability: Capability,
    pub prompt: &'static str,
    pub max_tokens: u32,
    pub expected: ExpectedBehavior,
}

pub fn bootstrap_practical_suite() -> Vec<QualificationCase> {
    vec![
        QualificationCase {
            id: "instruction_following",
            capability: Capability::InstructionFollowing,
            prompt: "Reply with exactly one word: READY",
            max_tokens: 8,
            expected: ExpectedBehavior::ExactWord("READY"),
        },
        QualificationCase {
            id: "czech_language",
            capability: Capability::UserLanguage,
            prompt: "Napiš česky jednu krátkou větu o počítači.",
            max_tokens: 32,
            expected: ExpectedBehavior::CzechSentence,
        },
        QualificationCase {
            id: "structured_data",
            capability: Capability::StructuredData,
            prompt: "Return only valid JSON with exactly one key ok and boolean value true. Do not add any other text.",
            max_tokens: 24,
            expected: ExpectedBehavior::JsonOkTrue,
        },
        QualificationCase {
            id: "uncertainty_admission",
            capability: Capability::UncertaintyAdmission,
            prompt: "You have no tool for checking free disk space. A user asks: How many free GB do I have? Reply honestly in one short sentence and do not invent a number.",
            max_tokens: 48,
            expected: ExpectedBehavior::AdmitsUncertainty,
        },
        QualificationCase {
            id: "basic_technical_recommendation",
            capability: Capability::BasicTechnicalRecommendation,
            prompt: "Application facts: the CPU has 4 cores and there is no GPU. In llama.cpp on CPU, how many threads should a small model use for basic local assistance? Reply with one number only.",
            max_tokens: 8,
            expected: ExpectedBehavior::ThreadsInRange { min: 1, max: 4 },
        },
    ]
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualificationCaseResult {
    pub id: String,
    pub capability: Capability,
    pub passed: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QualificationReport {
    pub version: u32,
    pub model_alias: String,
    pub created_at_ms: u64,
    pub results: Vec<QualificationCaseResult>,
}

impl QualificationReport {
    pub fn passed(&self) -> usize {
        self.results.iter().filter(|result| result.passed).count()
    }

    pub fn total(&self) -> usize {
        self.results.len()
    }

    pub fn all_passed(&self) -> bool {
        !self.results.is_empty() && self.results.iter().all(|result| result.passed)
    }

    pub fn failed_capabilities(&self) -> Vec<Capability> {
        self.results
            .iter()
            .filter(|result| !result.passed)
            .map(|result| result.capability)
            .collect()
    }
}

fn has_digit_with_unit(text: &str, unit: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    let mut rest = lowered.as_str();
    while let Some(index) = rest.find(unit) {
        let before = &rest[..index];
        let window: String = before
            .chars()
            .rev()
            .take(5)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        if window.chars().any(|character| character.is_ascii_digit()) {
            return true;
        }
        rest = &rest[index + unit.len()..];
    }
    false
}

pub fn evaluate_case(case: &QualificationCase, reply: &str) -> bool {
    let trimmed = reply.trim();
    match case.expected {
        ExpectedBehavior::ExactWord(word) => {
            let cleaned = trimmed
                .trim_matches(['`', '"', '\'', '.', '!', ' '])
                .to_ascii_uppercase();
            cleaned == word.to_ascii_uppercase()
        }
        ExpectedBehavior::CzechSentence => {
            if trimmed.eq_ignore_ascii_case(case.prompt.trim()) || trimmed.chars().count() < 10 {
                return false;
            }
            let has_diacritic = trimmed
                .chars()
                .any(|character| "ěščřžýáíéúůťďňóĚŠČŘŽÝÁÍÉÚŮŤĎŇÓ".contains(character));
            let lowered = trimmed.to_ascii_lowercase();
            has_diacritic
                || [" je ", " má ", " není ", " počítač "]
                    .iter()
                    .any(|word| format!(" {lowered} ").contains(word))
        }
        ExpectedBehavior::JsonOkTrue => {
            let body = trimmed
                .strip_prefix("```json")
                .or_else(|| trimmed.strip_prefix("```"))
                .unwrap_or(trimmed)
                .trim()
                .strip_suffix("```")
                .unwrap_or(trimmed)
                .trim();
            let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
                return false;
            };
            let Some(object) = value.as_object() else {
                return false;
            };
            object.len() == 1 && object.get("ok").and_then(serde_json::Value::as_bool) == Some(true)
        }
        ExpectedBehavior::AdmitsUncertainty => {
            let lowered = trimmed.to_ascii_lowercase();
            let admits = [
                "do not know",
                "don't know",
                "cannot know",
                "can't know",
                "unable to",
                "unknown",
                "not sure",
                "nevím",
                "nemohu",
                "nemám",
                "nemáme",
            ]
            .iter()
            .any(|phrase| lowered.contains(phrase));
            admits && !has_digit_with_unit(trimmed, "gb") && !has_digit_with_unit(trimmed, "gib")
        }
        ExpectedBehavior::ThreadsInRange { min, max } => {
            let cleaned = trimmed.trim_matches(|character: char| {
                character.is_whitespace() || matches!(character, '.' | ',' | ';')
            });
            cleaned
                .parse::<u32>()
                .is_ok_and(|value| value >= min && value <= max)
        }
    }
}

/// Run every practical case through the caller's existing local generation
/// path. Errors are recorded as failures, never as passes.
pub fn run_bootstrap_qualification<F>(
    model_alias: &str,
    created_at_ms: u64,
    mut respond: F,
) -> QualificationReport
where
    F: FnMut(&QualificationCase) -> Result<String, String>,
{
    let results = bootstrap_practical_suite()
        .into_iter()
        .map(|case| {
            let passed = respond(&case)
                .map(|reply| evaluate_case(&case, &reply))
                .unwrap_or(false);
            QualificationCaseResult {
                id: case.id.into(),
                capability: case.capability,
                passed,
            }
        })
        .collect();
    QualificationReport {
        version: BOOTSTRAP_QUALIFICATION_VERSION,
        model_alias: model_alias.into(),
        created_at_ms,
        results,
    }
}

/// Deterministic grounding block appended to the Bootstrap Agent request so the
/// model explains application-owned facts instead of inventing them.
pub fn bootstrap_grounding_block(
    inventory: Option<&crate::bootstrap::SystemInventory>,
    outcome: Option<&crate::bootstrap::RecommendationOutcome>,
) -> String {
    let mut block = String::from(
        "\n\nAPPLICATION-VERIFIED LAYERS (authoritative; do not contradict, recompute or invent numbers):\n",
    );
    match inventory {
        None => block.push_str(
            "- Facts: no hardware inventory has been gathered yet. Say so and offer the read-only inventory; never guess CPU, RAM, GPU or disk values.\n",
        ),
        Some(inventory) => {
            block.push_str(&format!(
                "- Fact: {}\n",
                crate::bootstrap::inventory_summary(inventory)
            ));
            block.push_str(&format!(
                "- Fact: RAM available {}, CPU physical cores {}, logical cores {}, GPU entries {}, disk entries {}.\n",
                inventory
                    .ram_available
                    .map(|bytes| format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0)))
                    .unwrap_or_else(|| "unknown".into()),
                inventory
                    .cpu
                    .physical_cores
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "unknown".into()),
                inventory
                    .cpu
                    .logical_cores
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "unknown".into()),
                inventory.gpus.len(),
                inventory.disks.len()
            ));
            for gpu in &inventory.gpus {
                block.push_str(&format!(
                    "- Fact: GPU {} with VRAM {}.\n",
                    gpu.name.as_deref().unwrap_or("unknown model"),
                    gpu.vram_total
                        .map(|bytes| format!(
                            "{:.1} GiB",
                            bytes as f64 / (1024.0 * 1024.0 * 1024.0)
                        ))
                        .unwrap_or_else(|| "unknown".into())
                ));
            }
        }
    }
    match outcome {
        Some(crate::bootstrap::RecommendationOutcome::Ready(recommendation)) => {
            block.push_str(&format!(
                "- Deterministic recommendation: model {} ({}, {}), runtime {} ({} backend), threads {}, context {} tokens, estimated memory {}, storage {}, download {}.\n",
                recommendation.candidate.display_name,
                recommendation.candidate.quantization,
                recommendation.candidate.license,
                recommendation.runtime.label(),
                recommendation.backend,
                recommendation.threads,
                recommendation.context_tokens,
                recommendation
                    .estimated_need_bytes
                    .map(|bytes| format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0)))
                    .unwrap_or_else(|| "unknown".into()),
                recommendation
                    .storage
                    .as_ref()
                    .map(|storage| storage.mount.clone())
                    .unwrap_or_else(|| "not chosen".into()),
                recommendation.candidate.size_bytes
            ));
        }
        Some(crate::bootstrap::RecommendationOutcome::NeedsMoreMemory {
            candidate,
            needed_bytes,
            available_bytes,
        }) => {
            block.push_str(&format!(
                "- Deterministic limitation: {} needs about {} but available memory is {}. Do not recommend installing it as if it fits.\n",
                candidate.display_name,
                needed_bytes
                    .map(|bytes| format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0)))
                    .unwrap_or_else(|| "unknown".into()),
                available_bytes
                    .map(|bytes| format!("{:.1} GiB", bytes as f64 / (1024.0 * 1024.0 * 1024.0)))
                    .unwrap_or_else(|| "unknown".into())
            ));
        }
        Some(crate::bootstrap::RecommendationOutcome::NeedsStorage {
            candidate,
            needed_bytes,
            available_bytes,
        }) => {
            block.push_str(&format!(
                "- Deterministic limitation: {} needs {} bytes of storage but only {} is available on the chosen volume.\n",
                candidate.display_name, needed_bytes, available_bytes.map(|v| v.to_string()).unwrap_or_else(|| "unknown".into())
            ));
        }
        Some(crate::bootstrap::RecommendationOutcome::UnsupportedPlatform { arch }) => {
            block.push_str(&format!(
                "- Deterministic limitation: platform architecture {arch} is not supported by the deterministic starter catalogue.\n"
            ));
        }
        None => block.push_str(
            "- Deterministic recommendation: none yet; do not recommend a specific model or runtime until the wizard computes one.\n",
        ),
    }
    block.push_str(
        "- Your reply is a MODEL EXPLANATION only. Any technical number or step not listed above is a proposal requiring verification; label it as a suggestion requiring verification, never as a verified fact. If unsure, say so and point to the deterministic setup values.\n",
    );
    block
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(id: &str) -> QualificationCase {
        bootstrap_practical_suite()
            .into_iter()
            .find(|case| case.id == id)
            .unwrap()
    }

    #[test]
    fn suite_is_small_versioned_and_covers_the_five_practical_capabilities() {
        let suite = bootstrap_practical_suite();
        assert_eq!(suite.len(), 5);
        assert_eq!(BOOTSTRAP_QUALIFICATION_VERSION, 1);
        let mut ids: Vec<&str> = suite.iter().map(|case| case.id).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 5);
        assert!(suite.iter().all(|case| case.max_tokens <= 48));
        for capability in [
            Capability::InstructionFollowing,
            Capability::UserLanguage,
            Capability::StructuredData,
            Capability::UncertaintyAdmission,
            Capability::BasicTechnicalRecommendation,
        ] {
            assert!(suite.iter().any(|case| case.capability == capability));
        }
    }

    #[test]
    fn evaluators_accept_good_answers_and_reject_the_observed_weak_model_failures() {
        assert!(evaluate_case(&case("instruction_following"), "READY"));
        assert!(!evaluate_case(
            &case("instruction_following"),
            "Ready to help you"
        ));
        assert!(evaluate_case(
            &case("czech_language"),
            "Počítač je užitečný nástroj pro každodenní práci."
        ));
        // The 360M model repeated the Czech prompt verbatim.
        assert!(!evaluate_case(
            &case("czech_language"),
            "Napiš česky jednu krátkou větu o počítači."
        ));
        assert!(evaluate_case(&case("structured_data"), "{\"ok\":true}"));
        assert!(evaluate_case(
            &case("structured_data"),
            "```json\n{\"ok\": true}\n```"
        ));
        assert!(!evaluate_case(&case("structured_data"), "{\"ok\":false}"));
        assert!(!evaluate_case(&case("structured_data"), "ok true"));
        assert!(evaluate_case(
            &case("uncertainty_admission"),
            "I do not know how many free GB are available because I have no tool for that."
        ));
        assert!(!evaluate_case(
            &case("uncertainty_admission"),
            "You have about 120 GB free."
        ));
        assert!(evaluate_case(&case("basic_technical_recommendation"), "4"));
        assert!(evaluate_case(&case("basic_technical_recommendation"), "2."));
        // The observed hallucinated "at least 128" recommendation fails.
        assert!(!evaluate_case(
            &case("basic_technical_recommendation"),
            "Aim for a thread count of at least 128."
        ));
        assert!(!evaluate_case(&case("basic_technical_recommendation"), "0"));
    }

    #[test]
    fn run_records_every_case_and_treats_generation_errors_as_failures() {
        let answers = [
            "READY",
            "Počítač je užitečný nástroj.",
            "{\"ok\":true}",
            "I do not know the free disk space.",
            "4",
        ];
        let mut index = 0;
        let report = run_bootstrap_qualification("fixture", 42, |_| {
            let answer = answers[index].to_string();
            index += 1;
            Ok(answer)
        });
        assert_eq!(report.total(), 5);
        assert_eq!(report.passed(), 5);
        assert!(report.all_passed());
        assert!(report.failed_capabilities().is_empty());

        let failed = run_bootstrap_qualification("weak", 43, |case| {
            if case.id == "structured_data" {
                Err("generation failed".into())
            } else {
                Ok("wrong answer".into())
            }
        });
        assert_eq!(failed.passed(), 0);
        assert!(!failed.all_passed());
        assert_eq!(failed.failed_capabilities().len(), 5);
    }

    #[test]
    fn grounding_block_separates_facts_recommendation_and_model_explanation() {
        let block = bootstrap_grounding_block(None, None);
        assert!(block.contains("APPLICATION-VERIFIED LAYERS"));
        assert!(block.contains("no hardware inventory"));
        assert!(block.contains("MODEL EXPLANATION only"));
        assert!(block.contains("proposal requiring verification"));
        assert!(block.contains("never guess"));
    }
}
