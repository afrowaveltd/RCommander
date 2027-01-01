//! egui view layer (filled in by the widget modules below).

pub mod activity_view;
pub mod agent_panel;
pub(crate) mod agent_proposal_view;
mod ai_wizards;
pub mod app;
pub mod assignment_review;
pub mod billing_view;
pub mod bootstrap_view;
pub mod capability_view;
pub mod chat_window;
mod data_preview;
pub mod dialogs;
pub mod dir_picker;
pub mod editor_window;
pub mod help_window;
pub mod hf_browser_view;
pub mod hf_download_view;
pub mod hf_llama_view;
pub mod hf_register_view;
pub mod hf_storage_view;
pub mod home_view;
pub mod install_view;
pub mod markdown_view;
pub mod memory_view;
pub mod model_library_view;
pub mod orders_view;
pub mod panel_bar;
pub mod panel_view;
pub mod preview_share_view;
pub mod provider_view;
pub mod remove_view;
pub mod room_window;
pub mod setup_assistant_view;
pub mod setup_guide_view;
pub mod thumbs;
pub mod toolkit_view;
pub mod transfer_window;
pub mod viewer_window;
pub mod workload_view;
pub mod workplace_view;
pub mod workspace_window;

/// Long application menus get a bounded height and a vertical scrollbar so the lowest
/// entries stay reachable; short menus render unchanged without a scrollbar gutter.
pub(crate) const MENU_SCROLL_MAX_HEIGHT: f32 = 360.0;

pub(crate) fn scrollable_menu<R>(
    ui: &mut egui::Ui,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    egui::ScrollArea::vertical()
        .max_height(MENU_SCROLL_MAX_HEIGHT)
        .show(ui, add_contents)
        .inner
}

#[cfg(test)]
mod scrollable_menu_tests {
    #[test]
    fn a_long_menu_is_bounded_and_keeps_every_entry_in_the_scroll_area() {
        let ctx = egui::Context::default();
        let mut outer_height = 0.0f32;
        let mut seen = 0usize;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let before = ui.cursor().top();
            super::scrollable_menu(ui, |ui| {
                for index in 0..25 {
                    let _ = ui.button(format!("item {index}"));
                    seen += 1;
                }
            });
            outer_height = ui.cursor().top() - before;
        });
        output.textures_delta.clear();
        assert_eq!(seen, 25);
        assert!(outer_height > 0.0);
        assert!(
            outer_height <= super::MENU_SCROLL_MAX_HEIGHT + 12.0,
            "long menu must be bounded by the scroll height, got {outer_height}"
        );
    }
}
