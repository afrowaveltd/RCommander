//! AB visual observation foundations for MolmoWeb-compatible agents.
//!
//! Pure types and deterministic helpers: viewport screenshot metadata, model
//! coordinate mapping to page CSS pixels, freshness checks against the current
//! observation revision, observation-mode selection, multimodal token measuring
//! through `ContextBudgetService` and a recording provider for scenarios.

use crate::agent_browser::{BrowserAction, BrowserObservation, Element};
use crate::context_budget::{ContextBudgetFacts, ContextBudgetService, ContextMeasurement};
use serde::{Deserialize, Serialize};

pub const MODEL_VISUAL_COORDINATE_SPACE: u32 = 1000;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewportScreenshot {
    /// PNG bytes encoded as base64; never logged or persisted with page text.
    pub png_base64: String,
    pub width_px: u32,
    pub height_px: u32,
    pub device_pixel_ratio_milli: u32,
    pub zoom_milli: u32,
    pub scroll_x_px: i32,
    pub scroll_y_px: i32,
    pub revision: u64,
}

impl std::fmt::Debug for ViewportScreenshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewportScreenshot")
            .field("revision", &self.revision)
            .field("width_px", &self.width_px)
            .field("height_px", &self.height_px)
            .finish_non_exhaustive()
    }
}

impl ViewportScreenshot {
    pub fn css_width(&self) -> u32 {
        let dpr = self.device_pixel_ratio_milli.max(1) as f32 / 1000.0;
        ((self.width_px as f32 / dpr).round().max(1.0)) as u32
    }

    pub fn css_height(&self) -> u32 {
        let dpr = self.device_pixel_ratio_milli.max(1) as f32 / 1000.0;
        ((self.height_px as f32 / dpr).round().max(1.0)) as u32
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccessibilityNode {
    pub id: String,
    pub role: String,
    pub label: String,
    pub bounds_css: Option<(i32, i32, u32, u32)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualObservation {
    pub url: String,
    pub revision: u64,
    pub dom_text: String,
    pub elements: Vec<Element>,
    pub accessibility: Vec<AccessibilityNode>,
    pub screenshot: Option<ViewportScreenshot>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObservationMode {
    /// Text/DOM plus accessibility only (text-only or non-visual models).
    DomAndAccessibility,
    /// DOM text + accessibility + viewport screenshot (MolmoWeb-class models).
    Multimodal,
    /// Screenshot-only fallback for canvas/visual-heavy pages.
    ScreenshotOnly,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelObservationCaps {
    pub vision: bool,
    pub tools: bool,
    pub prefers_visual_grounding: bool,
}

/// Choose the observation method from verified model capabilities, never from
/// a model name or a file extension.
pub fn choose_observation_mode(
    caps: ModelObservationCaps,
    screenshot_available: bool,
) -> ObservationMode {
    if caps.vision && screenshot_available {
        if caps.prefers_visual_grounding && !caps.tools {
            ObservationMode::ScreenshotOnly
        } else {
            ObservationMode::Multimodal
        }
    } else {
        ObservationMode::DomAndAccessibility
    }
}

/// A point in the normalized model visual space (0..1000, origin top-left).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelPoint {
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PagePoint {
    pub x_css: i32,
    pub y_css: i32,
    pub scroll_x_px: i32,
    pub scroll_y_px: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VisualError {
    StaleScreenshot { shown: u64, current: u64 },
    PointOutOfBounds,
    MissingScreenshot,
}

/// Convert normalized model coordinates to CSS pixels in the current viewport,
/// accounting for DPR (screenshot pixel size), zoom and scroll offsets. The
/// screenshot revision must equal the current observation revision.
pub fn model_point_to_page(
    point: ModelPoint,
    screenshot: Option<&ViewportScreenshot>,
    current_revision: u64,
) -> Result<PagePoint, VisualError> {
    let screenshot = screenshot.ok_or(VisualError::MissingScreenshot)?;
    if screenshot.revision != current_revision {
        return Err(VisualError::StaleScreenshot {
            shown: screenshot.revision,
            current: current_revision,
        });
    }
    if point.x > MODEL_VISUAL_COORDINATE_SPACE || point.y > MODEL_VISUAL_COORDINATE_SPACE {
        return Err(VisualError::PointOutOfBounds);
    }
    let zoom = (screenshot.zoom_milli.max(1) as f32 / 1000.0).max(0.1);
    let css_w = screenshot.css_width() as f32 / zoom;
    let css_h = screenshot.css_height() as f32 / zoom;
    let x_css = ((point.x as f32 / MODEL_VISUAL_COORDINATE_SPACE as f32) * css_w).round() as i32;
    let y_css = ((point.y as f32 / MODEL_VISUAL_COORDINATE_SPACE as f32) * css_h).round() as i32;
    Ok(PagePoint {
        x_css,
        y_css,
        scroll_x_px: screenshot.scroll_x_px,
        scroll_y_px: screenshot.scroll_y_px,
    })
}

/// Actions proposed by a visual model must be checked against the latest screen
/// before execution; a changed revision rejects the action.
pub fn verify_action_freshness(
    screenshot_revision: u64,
    current_revision: u64,
) -> Result<(), VisualError> {
    if screenshot_revision == current_revision {
        Ok(())
    } else {
        Err(VisualError::StaleScreenshot {
            shown: screenshot_revision,
            current: current_revision,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VisualAction {
    ClickModelPoint(ModelPoint),
    TypeText { target: String, text: String },
    Scroll { delta: i32 },
}

impl VisualAction {
    pub fn to_browser_action(
        &self,
        screenshot: Option<&ViewportScreenshot>,
        current_revision: u64,
    ) -> Result<Option<BrowserAction>, VisualError> {
        match self {
            Self::ClickModelPoint(point) => {
                let page = model_point_to_page(*point, screenshot, current_revision)?;
                // BrowserSession's typed click targets an element id; the real
                // Chrome backend maps a page coordinate through `click_point`.
                Ok(Some(BrowserAction::Click {
                    target: format!(
                        "point:{},{}",
                        page.x_css
                            .checked_add(page.scroll_x_px)
                            .ok_or(VisualError::PointOutOfBounds)?,
                        page.y_css
                            .checked_add(page.scroll_y_px)
                            .ok_or(VisualError::PointOutOfBounds)?
                    ),
                }))
            }
            Self::TypeText { target, text } => Ok(Some(BrowserAction::Type {
                target: target.clone(),
                text: text.clone(),
            })),
            Self::Scroll { delta } => Ok(Some(BrowserAction::Scroll { delta: *delta })),
        }
    }
}

/// Approximate image token cost for a patch-based visual encoder (MolmoWeb
/// style); the result is an estimate fed into `ContextBudgetService`, never a
/// billed-token claim.
pub fn estimate_image_tokens(width_px: u32, height_px: u32, patch_px: u32) -> u64 {
    let patch = patch_px.max(1) as u64;
    let cols = (width_px.max(1) as u64).div_ceil(patch);
    let rows = (height_px.max(1) as u64).div_ceil(patch);
    cols.saturating_mul(rows).max(1)
}

/// Measure the context cost of one visual observation including the screenshot
/// patches in the document bucket.
pub fn measure_visual_context(
    facts: &ContextBudgetFacts,
    screenshot: Option<&ViewportScreenshot>,
    patch_px: u32,
) -> ContextMeasurement {
    let mut facts = facts.clone();
    if let Some(screenshot) = screenshot {
        facts.document_tokens = facts.document_tokens.saturating_add(estimate_image_tokens(
            screenshot.width_px,
            screenshot.height_px,
            patch_px,
        ));
    }
    ContextBudgetService::measure(&facts)
}

/// Convert a text-only observation into a visual observation with no screenshot
/// (used when the browser backend runs in DOM mode).
pub fn visual_from_observation(observation: &BrowserObservation) -> VisualObservation {
    VisualObservation {
        url: observation.url.clone(),
        revision: observation.revision,
        dom_text: observation.text.clone(),
        elements: observation.elements.clone(),
        accessibility: Vec::new(),
        screenshot: None,
    }
}

/// Deterministic recording provider for scenario tests: returns scripted visual
/// actions and records every observation shown to it.
#[derive(Default)]
pub struct RecordingVisualProvider {
    pub scripted: std::collections::VecDeque<VisualAction>,
    pub seen_revisions: Vec<u64>,
    pub cost_estimates: Vec<u64>,
}

impl RecordingVisualProvider {
    pub fn script(&mut self, action: VisualAction) {
        self.scripted.push_back(action);
    }

    pub fn observe(&mut self, observation: &VisualObservation, patch_px: u32) {
        self.seen_revisions.push(observation.revision);
        let tokens = observation
            .screenshot
            .as_ref()
            .map(|shot| estimate_image_tokens(shot.width_px, shot.height_px, patch_px))
            .unwrap_or(0);
        self.cost_estimates.push(tokens);
    }

    /// Produce the next action only if the screenshot is still fresh.
    pub fn next_action(
        &mut self,
        screenshot: Option<&ViewportScreenshot>,
        current_revision: u64,
    ) -> Result<Option<BrowserAction>, VisualError> {
        let Some(action) = self.scripted.front() else {
            return Ok(None);
        };
        if let Some(shot) = screenshot {
            verify_action_freshness(shot.revision, current_revision)?;
        }
        let converted = action.to_browser_action(screenshot, current_revision)?;
        self.scripted.pop_front();
        Ok(converted)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context_budget::CapacitySource;

    fn shot(revision: u64) -> ViewportScreenshot {
        ViewportScreenshot {
            png_base64: String::new(),
            width_px: 1280,
            height_px: 720,
            device_pixel_ratio_milli: 1000,
            zoom_milli: 1000,
            scroll_x_px: 10,
            scroll_y_px: 40,
            revision,
        }
    }

    fn facts() -> ContextBudgetFacts {
        ContextBudgetFacts {
            max_context_tokens: Some(8192),
            max_input_tokens: None,
            max_output_tokens: Some(512),
            capacity_source: CapacitySource::OwnerConfigured,
            accuracy: Default::default(),
            instructions_tokens: 100,
            history_tokens: 0,
            document_tokens: 0,
            tool_schema_tokens: 0,
            tool_result_tokens: 0,
            active_turn_tokens: 20,
            other_overhead_tokens: 0,
            output_reserve_tokens: 512,
            reasoning_reserve_tokens: 0,
            reasoning_inside_output_budget: false,
            transport_limit_bytes: None,
            request_bytes: None,
            cumulative_billed_tokens: None,
        }
    }

    #[test]
    fn coordinates_map_through_dpr_zoom_scroll_and_reject_stale_screens() {
        // 1280x720 at DPR 2 -> 640x360 CSS; model point at center maps to center.
        let mut retina = shot(7);
        retina.device_pixel_ratio_milli = 2000;
        assert_eq!(retina.css_width(), 640);
        assert_eq!(retina.css_height(), 360);
        let page = model_point_to_page(ModelPoint { x: 500, y: 500 }, Some(&retina), 7).unwrap();
        assert_eq!(page.x_css, 320);
        assert_eq!(page.y_css, 180);
        assert_eq!(page.scroll_x_px, 10);
        assert_eq!(page.scroll_y_px, 40);
        // Zoom doubles CSS layout size; coordinates follow the visible viewport.
        let mut zoomed = shot(8);
        zoomed.zoom_milli = 2000;
        let page = model_point_to_page(ModelPoint { x: 1000, y: 1000 }, Some(&zoomed), 8).unwrap();
        assert_eq!(page.x_css, 640);
        assert_eq!(page.y_css, 360);
        // Out of range points and stale revisions are refused.
        assert_eq!(
            model_point_to_page(ModelPoint { x: 1001, y: 0 }, Some(&shot(1)), 1),
            Err(VisualError::PointOutOfBounds)
        );
        assert_eq!(
            model_point_to_page(ModelPoint { x: 10, y: 10 }, Some(&shot(1)), 2),
            Err(VisualError::StaleScreenshot {
                shown: 1,
                current: 2
            })
        );
        assert_eq!(
            verify_action_freshness(3, 4),
            Err(VisualError::StaleScreenshot {
                shown: 3,
                current: 4
            })
        );
        assert!(verify_action_freshness(4, 4).is_ok());
    }

    #[test]
    fn observation_mode_uses_verified_capabilities_and_visual_cost_is_measured() {
        assert_eq!(
            choose_observation_mode(
                ModelObservationCaps {
                    vision: true,
                    tools: true,
                    prefers_visual_grounding: false
                },
                true,
            ),
            ObservationMode::Multimodal
        );
        assert_eq!(
            choose_observation_mode(
                ModelObservationCaps {
                    vision: true,
                    tools: false,
                    prefers_visual_grounding: true
                },
                true,
            ),
            ObservationMode::ScreenshotOnly
        );
        assert_eq!(
            choose_observation_mode(
                ModelObservationCaps {
                    vision: true,
                    tools: true,
                    prefers_visual_grounding: true
                },
                false,
            ),
            ObservationMode::DomAndAccessibility
        );
        assert_eq!(
            choose_observation_mode(
                ModelObservationCaps {
                    vision: false,
                    tools: true,
                    prefers_visual_grounding: false
                },
                true,
            ),
            ObservationMode::DomAndAccessibility
        );
        // A 1280x720 screenshot at 28px patches costs 46*26 = 1196 image tokens.
        assert_eq!(estimate_image_tokens(1280, 720, 28), 46 * 26);
        let text_only = measure_visual_context(&facts(), None, 28);
        let visual = measure_visual_context(&facts(), Some(&shot(1)), 28);
        assert_eq!(
            visual.document_tokens,
            text_only.document_tokens.saturating_add(1196)
        );
        assert!(visual.total_tokens > text_only.total_tokens);
        assert!(visual.fits_window.unwrap_or(false));
    }

    #[test]
    fn recording_provider_scripts_visual_actions_and_rejects_a_changed_screen() {
        let mut provider = RecordingVisualProvider::default();
        let observation = VisualObservation {
            url: "https://example.test/".into(),
            revision: 5,
            dom_text: "text".into(),
            elements: vec![],
            accessibility: vec![],
            screenshot: Some(shot(5)),
        };
        provider.observe(&observation, 28);
        assert_eq!(provider.seen_revisions, vec![5]);
        assert_eq!(provider.cost_estimates, vec![1196]);
        provider.script(VisualAction::ClickModelPoint(ModelPoint { x: 500, y: 500 }));
        provider.script(VisualAction::Scroll { delta: 3 });
        let action = provider
            .next_action(observation.screenshot.as_ref(), 5)
            .unwrap()
            .unwrap();
        assert!(matches!(action, BrowserAction::Click { target } if target.starts_with("point:")));
        // Screen changed before the next scripted action: it is refused, not replayed.
        assert_eq!(
            provider.next_action(observation.screenshot.as_ref(), 6),
            Err(VisualError::StaleScreenshot {
                shown: 5,
                current: 6
            })
        );
        assert_eq!(
            provider.scripted.len(),
            1,
            "stale action is kept, not executed"
        );
        let visual = visual_from_observation(&crate::agent_browser::BrowserObservation {
            url: "https://example.test/".into(),
            origin: "https://example.test".into(),
            title: "t".into(),
            text: "text".into(),
            elements: vec![],
            revision: 5,
            page_count: 1,
            blocked: None,
            untrusted_instructions: vec![],
            network_denial: None,
        });
        assert!(visual.screenshot.is_none());
    }
}
