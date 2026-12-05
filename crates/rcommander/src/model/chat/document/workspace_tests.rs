use super::{CollisionChoice, DocumentStage};
use crate::model::{CommandOutcome, Panel, Side};
use rc_core::location::Location;
use rc_llm::{ChatReply, ChatRequest, LlmError, ModelDetails, Provider};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CONTEXT: u64 = 2_048;

#[derive(Debug, Default)]
struct SmallModel {
    requests: Mutex<Vec<ChatRequest>>,
    interrupt_project: AtomicBool,
}

impl Provider for SmallModel {
    fn kind(&self) -> &'static str {
        "ollama"
    }

    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }

    fn list_models(&self) -> Result<Vec<rc_llm::Model>, LlmError> {
        Ok(Vec::new())
    }

    fn model_details(&self, _: &str) -> Result<Option<ModelDetails>, LlmError> {
        Ok(Some(ModelDetails {
            capabilities: vec!["completion".into()],
            local_weights: true,
        }))
    }

    fn model_context_tokens(&self, _: &str) -> Result<Option<u64>, LlmError> {
        Ok(Some(CONTEXT))
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        let mut requests = self.requests.lock().unwrap();
        let index = requests.len();
        requests.push(request.clone());
        if self.interrupt_project.load(Ordering::Relaxed)
            && request.messages[0].content.contains("Project synthesis")
        {
            return Err(LlmError::new("synthetic composing interruption"));
        }
        let range = request
            .messages
            .iter()
            .any(|message| message.content.contains("New bytes start at"));
        let content = if range {
            format!("RANGE-{index:04}-END\n{}", "výsledek 🙂 ".repeat(9))
        } else {
            format!("# Draft\n\nSynthesis result {index}.")
        };
        Ok(ChatReply {
            content,
            model: request.model.clone(),
            done_reason: Some("stop".into()),
            prompt_tokens: None,
            answer_tokens: None,
            tool_calls: Vec::new(),
            reasoning: None,
        })
    }
}

#[test]
fn a_small_model_composes_every_range_into_a_reviewable_workspace_document() {
    let (profile, mut model, _) = super::super::tests::local_tool_model(Vec::new());
    let root = profile.path();
    let output = root.join("output");
    let builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = builder;
        builder.mode(0o700);
        builder
    };
    builder.create(&output).unwrap();
    let dir = root.join("project").join("nested");
    std::fs::create_dir_all(&dir).unwrap();
    let first = "first definition\n".repeat(900);
    let second = "calls the definition\n".repeat(700);
    std::fs::write(dir.join("alpha.txt"), &first).unwrap();
    std::fs::write(dir.join("beta.txt"), &second).unwrap();
    model.left = Panel::new(Location::local(root), &model.settings);
    model.left.selection.toggle("project");
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    let provider = Arc::new(SmallModel::default());
    model.set_ai_provider(Some(provider.clone()));
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Find definitions and their callers".into();
    assert_eq!(model.chat_send(), CommandOutcome::Ok);
    super::super::tests::settle(&mut model);
    let analysis_calls = provider.requests.lock().unwrap().len();
    assert!(
        analysis_calls > 16,
        "{analysis_calls} range calls, chat error: {:?}",
        model.last_error
    );
    let coverage = model.chat_analysis_coverage().unwrap();
    assert!(coverage.complete, "{coverage:?}");
    assert_eq!(coverage.covered_bytes, (first.len() + second.len()) as u64);

    provider.interrupt_project.store(true, Ordering::Relaxed);
    assert_eq!(
        model.chat_document_begin(&output, "review.md", "Document the definitions and callers"),
        CommandOutcome::Ok
    );
    settle_document(&mut model);
    let failed = model.chat_document().unwrap();
    assert_eq!(failed.stage, DocumentStage::Failed);
    assert!(failed.body.is_empty());
    assert!(!output.join("review.md").exists());
    assert!(model.chat_analysis_coverage().unwrap().complete);
    {
        let mut requests = provider.requests.lock().unwrap();
        assert!(
            requests.last().unwrap().messages[0]
                .content
                .contains("Project synthesis")
        );
        requests.truncate(analysis_calls);
    }

    provider.interrupt_project.store(false, Ordering::Relaxed);
    assert_eq!(
        model.chat_document_begin(&output, "review.md", "Document the definitions and callers"),
        CommandOutcome::Ok
    );
    settle_document(&mut model);

    let requests = provider.requests.lock().unwrap();
    let composition = &requests[analysis_calls..];
    for (index, _) in requests[..analysis_calls].iter().enumerate() {
        assert!(
            composition.iter().any(|request| request
                .messages
                .iter()
                .any(|message| { message.content.contains(&format!("RANGE-{index:04}-END")) })),
            "range {index} did not reach synthesis"
        );
    }
    for stage in [
        "File findings",
        "Cross-file relationships",
        "Project synthesis",
        "Final document",
    ] {
        assert!(
            composition
                .iter()
                .any(|request| request.messages[0].content.contains(stage)),
            "missing synthesis stage: {stage}"
        );
    }
    for request in composition {
        let input: u64 = request
            .messages
            .iter()
            .map(|message| message.content.len() as u64)
            .sum();
        assert!(input + request.max_output_tokens.unwrap() <= CONTEXT);
        assert!(request.tools.is_empty());
    }
    drop(requests);
    let draft = model.chat_document().unwrap();
    assert_eq!(draft.stage, DocumentStage::Review);
    assert!(!draft.partial);
    assert!(!output.join("review.md").exists());
    assert_eq!(
        model.chat_document_create(CollisionChoice::AutoRename),
        CommandOutcome::Ok
    );
    let saved = std::fs::read_to_string(output.join("review.md")).unwrap();
    assert!(saved.contains("alpha.txt") && saved.contains("beta.txt"));
    assert!(saved.contains("bytes 0–"));
    assert!(saved.contains("model-generated"));
    assert_eq!(
        std::fs::read_to_string(dir.join("alpha.txt")).unwrap(),
        first
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("beta.txt")).unwrap(),
        second
    );
}

fn settle_document(model: &mut crate::model::Model) {
    let until = Instant::now() + Duration::from_secs(8);
    while model.chat_document_is_composing() {
        assert!(Instant::now() < until, "the document did not finish");
        model.poll_document();
        std::thread::sleep(Duration::from_millis(5));
    }
}
