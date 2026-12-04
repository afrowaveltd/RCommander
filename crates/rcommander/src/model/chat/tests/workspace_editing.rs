use super::*;
use crate::model::{CommandOutcome, Panel, Side, dialogs::Dialog};

#[derive(Debug)]
struct EditProvider;

impl Provider for EditProvider {
    fn kind(&self) -> &'static str {
        "ollama"
    }
    fn base_url(&self) -> &str {
        "http://127.0.0.1:11434"
    }
    fn list_models(&self) -> Result<Vec<LlmModel>, LlmError> {
        Ok(Vec::new())
    }
    fn model_details(&self, _: &str) -> Result<Option<rc_llm::ModelDetails>, LlmError> {
        Ok(Some(rc_llm::ModelDetails {
            capabilities: vec!["completion".into()],
            local_weights: true,
        }))
    }

    fn chat(&self, request: &ChatRequest) -> Result<ChatReply, LlmError> {
        let payload = &request.messages.last().unwrap().content;
        let anchors = [("set mode=old", "set mode=new"), ("echo old", "echo new")];
        let edits = anchors
            .into_iter()
            .filter(|(old, _)| payload.contains(old))
            .map(|(before, after)| serde_json::json!({"before": before, "after": after}))
            .collect::<Vec<_>>();
        let content = if edits.is_empty() {
            "This range needs no edits.".into()
        } else {
            let fence = "\u{60}\u{60}\u{60}";
            format!(
                "Update the configured value.\n{fence}workspace-edits\n{}\n{fence}",
                serde_json::to_string(&edits).unwrap()
            )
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
fn a_workspace_edit_is_reviewed_on_copies_before_separate_original_promotion() {
    let (root, mut model, _) = chat_model(Vec::new(), None);
    let project = root.path().join("project");
    let nested = project.join("nested");
    std::fs::create_dir_all(&nested).unwrap();
    let first = "set mode=old\r\n".to_string() + &"untouched data\r\n".repeat(1_000);
    let second = "echo old\r\n";
    let alpha = project.join("a.txt");
    let beta = nested.join("b.txt");
    std::fs::write(&alpha, &first).unwrap();
    std::fs::write(&beta, second).unwrap();
    model.left = Panel::new(Location::local(root.path()), &model.settings);
    model.left.selection.toggle("project");
    model.focus = Side::Left;
    model.settings.agent.profile = "user".into();
    model.refresh_policy();
    model.set_ai_provider(Some(Arc::new(EditProvider)));
    assert_eq!(model.process_with_agent(), CommandOutcome::Ok);
    model.chat().input = "Update the two configured values".into();
    assert_eq!(
        model.chat_send_workspace_edits(Some(Side::Right)),
        CommandOutcome::Ok
    );
    settle(&mut model);
    assert!(model.chat_analysis_coverage().unwrap().complete);
    let workspace = model.workspace().unwrap().clone();
    assert_eq!(model.chat_review_workspace_edits(), CommandOutcome::Ok);
    let Some(Dialog::WorkspaceReview(dialog)) = model.dialogs.pop() else {
        panic!("edits must open the existing review")
    };
    assert_eq!(dialog.review.approved().len(), 2);
    for file in &workspace.files {
        assert_eq!(
            std::fs::read(&file.copy).unwrap(),
            std::fs::read(&file.original).unwrap()
        );
    }
    // Closing the first review rejects it. A new review can apply the same unchanged evidence.
    assert_eq!(model.chat_review_workspace_edits(), CommandOutcome::Ok);
    let Some(Dialog::WorkspaceReview(dialog)) = model.dialogs.pop() else {
        panic!("missing review")
    };
    assert_eq!(
        model.apply_workspace_review(&dialog.review),
        CommandOutcome::Ok
    );
    assert_eq!(std::fs::read_to_string(&alpha).unwrap(), first);
    assert_eq!(std::fs::read_to_string(&beta).unwrap(), second);
    let edited = first.replace("set mode=old", "set mode=new");
    let promotion = model.review_workspace();
    assert_eq!(promotion.approved().len(), 2);
    assert_eq!(model.apply_workspace_review(&promotion), CommandOutcome::Ok);
    assert_eq!(std::fs::read_to_string(alpha).unwrap(), edited);
    assert_eq!(std::fs::read_to_string(beta).unwrap(), "echo new\r\n");
}
