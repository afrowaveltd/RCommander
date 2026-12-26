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

/// Privacy masking report attached to every visual observation. Raw sensitive
/// text is redacted before this report is returned, and screenshots are masked
/// by the browser backend before capture bytes are accepted.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualPrivacyReport {
    pub masked: bool,
    pub masked_text_segments: usize,
    pub masked_elements: usize,
    pub masked_accessibility: usize,
    pub screenshot_masked: bool,
    pub masked_regions: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VisualObservation {
    pub url: String,
    #[serde(default)]
    pub title: String,
    pub revision: u64,
    pub dom_text: String,
    pub elements: Vec<Element>,
    pub accessibility: Vec<AccessibilityNode>,
    pub screenshot: Option<ViewportScreenshot>,
    #[serde(default)]
    pub privacy: VisualPrivacyReport,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ObservationMode {
    /// Runtime chooses the cheapest safe observation from capabilities and needs.
    Automatic,
    /// Text/DOM only, without accessibility or screenshot.
    DomOnly,
    /// Accessibility tree (and structured text when available), no screenshot.
    AccessibilityTree,
    /// Text/DOM plus accessibility only (text-only or non-visual models).
    DomAndAccessibility,
    /// DOM text + accessibility + viewport screenshot (MolmoWeb-class models).
    Multimodal,
    /// Screenshot-only fallback for canvas/visual-heavy pages.
    ScreenshotOnly,
}

impl ObservationMode {
    pub fn code(self) -> &'static str {
        match self {
            Self::Automatic => "automatic",
            Self::DomOnly => "dom_only",
            Self::AccessibilityTree => "accessibility_tree",
            Self::DomAndAccessibility => "dom_and_accessibility",
            Self::Multimodal => "hybrid",
            Self::ScreenshotOnly => "screenshot",
        }
    }

    pub fn from_code(code: &str) -> Option<Self> {
        match code.trim().to_ascii_lowercase().as_str() {
            "automatic" | "auto" => Some(Self::Automatic),
            "dom_only" | "dom" => Some(Self::DomOnly),
            "accessibility_tree" | "accessibility" | "ax" => Some(Self::AccessibilityTree),
            "dom_and_accessibility" | "structured" => Some(Self::DomAndAccessibility),
            "hybrid" | "multimodal" | "combined" => Some(Self::Multimodal),
            "screenshot" | "screenshot_only" | "visual" => Some(Self::ScreenshotOnly),
            _ => None,
        }
    }

    pub fn wants_screenshot(self) -> bool {
        matches!(self, Self::Multimodal | Self::ScreenshotOnly)
    }
}

/// Inputs the runtime considers when Automatic mode picks an observation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ObservationConsideration {
    pub screenshot_available: bool,
    pub privacy_allows_screenshot: bool,
    pub structured_useful: bool,
    pub page_complex: bool,
    pub previous_action_failed: bool,
    pub force_visual: bool,
    pub remaining_context_tokens: Option<u64>,
    pub estimated_image_tokens: u64,
}

/// Choose an observation mode while verifying model capability, privacy and
/// context capacity. A text-only model always remains usable without screenshots.
pub fn choose_observation_mode_for(
    caps: ModelObservationCaps,
    requested: ObservationMode,
    need: &ObservationConsideration,
) -> ObservationMode {
    let screenshot_ok = caps.vision
        && need.screenshot_available
        && need.privacy_allows_screenshot
        && need
            .remaining_context_tokens
            .is_none_or(|remaining| remaining >= need.estimated_image_tokens.max(1));
    match requested {
        ObservationMode::Automatic => {
            if !screenshot_ok {
                return ObservationMode::DomAndAccessibility;
            }
            if need.force_visual
                || need.previous_action_failed
                || need.page_complex
                || !need.structured_useful
            {
                if caps.prefers_visual_grounding && !caps.tools {
                    ObservationMode::ScreenshotOnly
                } else {
                    ObservationMode::Multimodal
                }
            } else {
                // Structured data is sufficient: avoid an unnecessary screenshot.
                ObservationMode::DomAndAccessibility
            }
        }
        ObservationMode::DomOnly => ObservationMode::DomOnly,
        ObservationMode::AccessibilityTree => ObservationMode::AccessibilityTree,
        ObservationMode::DomAndAccessibility => ObservationMode::DomAndAccessibility,
        ObservationMode::ScreenshotOnly => {
            if screenshot_ok {
                ObservationMode::ScreenshotOnly
            } else {
                ObservationMode::DomAndAccessibility
            }
        }
        ObservationMode::Multimodal => {
            if screenshot_ok {
                ObservationMode::Multimodal
            } else {
                ObservationMode::DomAndAccessibility
            }
        }
    }
}

/// Mask likely secrets before they reach a provider, evidence store, diagnostic
/// or ordinary log. Conservative over-masking is intentional.
pub fn mask_sensitive_text(input: &str) -> (String, usize) {
    let mut masked = String::with_capacity(input.len());
    let mut count = 0usize;
    let mut in_private_key = false;
    for line in input.split_inclusive('\n') {
        let (content, newline) = match line.strip_suffix('\n') {
            Some(content) => (content, "\n"),
            None => (line, ""),
        };
        if content.contains("-----BEGIN") && content.contains("PRIVATE KEY-----") {
            in_private_key = true;
            masked.push_str("[REDACTED PRIVATE KEY]");
            masked.push_str(newline);
            count += 1;
            continue;
        }
        if in_private_key {
            if content.contains("-----END") && content.contains("PRIVATE KEY-----") {
                in_private_key = false;
            }
            if !newline.is_empty() {
                masked.push_str(newline);
            }
            continue;
        }
        let (line_masked, line_count) = mask_line(content);
        masked.push_str(&line_masked);
        masked.push_str(newline);
        count += line_count;
    }
    (masked, count)
}

fn mask_line(line: &str) -> (String, usize) {
    const KEYWORDS: &[&str] = &[
        "password",
        "passwd",
        "pwd",
        "token",
        "secret",
        "api_key",
        "api key",
        "apikey",
        "authorization",
        "bearer",
        "one-time code",
        "verification code",
        "otp",
        "cvv",
        "cvc",
        "card number",
        "private key",
    ];
    let lower = line.to_ascii_lowercase();
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for keyword in KEYWORDS {
        let mut offset = 0usize;
        while let Some(found) = lower[offset..].find(keyword) {
            let start = offset + found + keyword.len();
            let rest = &line[start..];
            let trimmed_start = rest.len()
                - rest
                    .trim_start_matches(|ch: char| {
                        ch == ' ' || ch == '\t' || matches!(ch, ':' | '=' | '-' | '—')
                    })
                    .len();
            let mut value_start = start + trimmed_start;
            if lower[value_start..].starts_with("is ") {
                value_start += 3;
                let after_is = &line[value_start..];
                value_start += after_is.len() - after_is.trim_start().len();
            }
            if value_start < line.len()
                && !lower[value_start..].starts_with("mismatch")
                && !lower[value_start..].starts_with("required")
                && !lower[value_start..].starts_with("missing")
            {
                let value_end = line[value_start..]
                    .find(|ch: char| {
                        ch.is_whitespace() || matches!(ch, ',' | ';' | ')' | ']' | '}')
                    })
                    .map(|end| value_start + end)
                    .unwrap_or(line.len());
                if value_end > value_start {
                    ranges.push((value_start, value_end));
                }
            }
            offset = start;
            if offset >= lower.len() {
                break;
            }
        }
    }
    for (start, end) in card_number_ranges(line) {
        ranges.push((start, end));
    }
    for (start, end) in email_ranges(line) {
        ranges.push((start, end));
    }
    ranges.sort_by_key(|(start, _)| *start);
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (start, end) in ranges {
        if let Some(last) = merged.last_mut()
            && start <= last.1
        {
            last.1 = last.1.max(end);
            continue;
        }
        merged.push((start, end));
    }
    if merged.is_empty() {
        return (line.to_string(), 0);
    }
    let bytes = line.as_bytes();
    let mut out = String::with_capacity(line.len());
    let mut cursor = 0usize;
    for (start, end) in &merged {
        if *start < cursor || *end > bytes.len() {
            continue;
        }
        out.push_str(&line[cursor..*start]);
        out.push_str("***");
        cursor = *end;
    }
    out.push_str(&line[cursor..]);
    (out, merged.len())
}

fn card_number_ranges(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut ranges = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if !bytes[index].is_ascii_digit() {
            index += 1;
            continue;
        }
        let start = index;
        let mut digits = 0usize;
        let mut end = index;
        let mut allowed_separator = false;
        while end < bytes.len() {
            let byte = bytes[end];
            if byte.is_ascii_digit() {
                digits += 1;
                allowed_separator = true;
                end += 1;
            } else if matches!(byte, b' ' | b'-') && allowed_separator {
                allowed_separator = false;
                end += 1;
            } else {
                break;
            }
        }
        if (13..=19).contains(&digits) {
            ranges.push((start, end));
            index = end;
        } else {
            index = start + 1;
        }
    }
    ranges
}

fn email_ranges(line: &str) -> Vec<(usize, usize)> {
    let bytes = line.as_bytes();
    let mut ranges = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'@' {
            let mut start = index;
            while start > 0
                && (bytes[start - 1].is_ascii_alphanumeric()
                    || matches!(bytes[start - 1], b'.' | b'_' | b'+' | b'-'))
            {
                start -= 1;
            }
            let mut end = index + 1;
            while end < bytes.len()
                && (bytes[end].is_ascii_alphanumeric() || matches!(bytes[end], b'.' | b'-'))
            {
                end += 1;
            }
            if start < index && end > index + 1 && bytes[start..end].contains(&b'.') {
                ranges.push((start, end));
                index = end;
                continue;
            }
        }
        index += 1;
    }
    ranges
}

pub fn is_sensitive_label(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    [
        "password",
        "passwd",
        "token",
        "secret",
        "otp",
        "one-time",
        "verification code",
        "cvv",
        "cvc",
        "card number",
        "private key",
        "ssn",
        "pin",
    ]
    .iter()
    .any(|keyword| lower.contains(keyword))
}

/// Mask structured data in place and attach a privacy report.
pub fn mask_visual_observation(
    visual: &mut VisualObservation,
    screenshot_masked: bool,
    masked_regions: usize,
) {
    let (dom, dom_masked) = mask_sensitive_text(&visual.dom_text);
    visual.dom_text = dom;
    let (title, title_masked) = mask_sensitive_text(&visual.title);
    visual.title = title;
    let mut elements_masked = 0usize;
    for element in &mut visual.elements {
        if is_sensitive_label(&element.label) {
            element.label = "[masked]".into();
            elements_masked += 1;
        } else {
            let (label, count) = mask_sensitive_text(&element.label);
            if count > 0 {
                element.label = label;
                elements_masked += 1;
            }
        }
    }
    let mut accessibility_masked = 0usize;
    for node in &mut visual.accessibility {
        if is_sensitive_label(&node.label) || matches!(node.role.as_str(), "password") {
            node.label = "[masked]".into();
            accessibility_masked += 1;
        } else {
            let (label, count) = mask_sensitive_text(&node.label);
            if count > 0 {
                node.label = label;
                accessibility_masked += 1;
            }
        }
    }
    let masked_text_segments = dom_masked + title_masked;
    visual.privacy = VisualPrivacyReport {
        masked: masked_text_segments > 0
            || elements_masked > 0
            || accessibility_masked > 0
            || screenshot_masked,
        masked_text_segments,
        masked_elements: elements_masked,
        masked_accessibility: accessibility_masked,
        screenshot_masked,
        masked_regions,
    };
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
        title: observation.title.clone(),
        revision: observation.revision,
        dom_text: observation.text.clone(),
        elements: observation.elements.clone(),
        accessibility: Vec::new(),
        screenshot: None,
        privacy: VisualPrivacyReport::default(),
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
            title: "Example".into(),
            revision: 5,
            dom_text: "text".into(),
            elements: vec![],
            accessibility: vec![],
            screenshot: Some(shot(5)),
            privacy: VisualPrivacyReport::default(),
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

    #[test]
    fn sensitive_text_and_labels_are_masked_before_visual_output() {
        let raw = "login page\npassword=Sup3rSecret!\ntoken: abc123\nAuthorization: Bearer live-token-xyz\ncard 4111 1111 1111 1111\nuser alice@example.com\n-----BEGIN PRIVATE KEY-----\nMIIEsecret\n-----END PRIVATE KEY-----\nnormal text";
        let (masked, count) = mask_sensitive_text(raw);
        assert!(count >= 5, "{masked}");
        assert!(!masked.contains("Sup3rSecret"));
        assert!(!masked.contains("abc123"));
        assert!(!masked.contains("live-token-xyz"));
        assert!(!masked.contains("4111 1111 1111 1111"));
        assert!(!masked.contains("alice@example.com"));
        assert!(!masked.contains("MIIEsecret"));
        assert!(masked.contains("login page"));
        assert!(masked.contains("normal text"));
        assert!(is_sensitive_label("Password field"));
        assert!(is_sensitive_label("One-time code"));
        assert!(!is_sensitive_label("Search docs"));
        let mut visual = visual_from_observation(&BrowserObservation {
            url: "https://docs.example".into(),
            origin: "https://docs.example".into(),
            title: "Password reset".into(),
            text: "Your one-time code is 918273".into(),
            elements: vec![Element {
                id: "el:0".into(),
                role: "input".into(),
                label: "Password".into(),
            }],
            revision: 4,
            page_count: 1,
            blocked: None,
            untrusted_instructions: Vec::new(),
            network_denial: None,
        });
        visual.accessibility.push(AccessibilityNode {
            id: "ax:1".into(),
            role: "textbox".into(),
            label: "Enter OTP".into(),
            bounds_css: Some((0, 0, 100, 30)),
        });
        mask_visual_observation(&mut visual, true, 2);
        assert!(visual.privacy.masked);
        assert!(visual.privacy.screenshot_masked);
        assert_eq!(visual.privacy.masked_regions, 2);
        assert!(!visual.dom_text.contains("918273"));
        assert_eq!(visual.elements[0].label, "[masked]");
        assert_eq!(visual.accessibility[0].label, "[masked]");
        assert!(visual.privacy.masked_elements >= 1);
        assert!(visual.privacy.masked_accessibility >= 1);
        // Debug formatting never exposes screenshot bytes.
        assert!(!format!("{visual:?}").contains("iVBORw0KGgo"));
    }

    #[test]
    fn automatic_observation_mode_respects_capabilities_privacy_and_context() {
        let text_only = ModelObservationCaps {
            vision: false,
            tools: true,
            prefers_visual_grounding: false,
        };
        let visual = ModelObservationCaps {
            vision: true,
            tools: true,
            prefers_visual_grounding: false,
        };
        let grounding = ModelObservationCaps {
            vision: true,
            tools: false,
            prefers_visual_grounding: true,
        };
        let needs = |structured: bool, complex: bool, failed: bool| ObservationConsideration {
            screenshot_available: true,
            privacy_allows_screenshot: true,
            structured_useful: structured,
            page_complex: complex,
            previous_action_failed: failed,
            force_visual: false,
            remaining_context_tokens: Some(20_000),
            estimated_image_tokens: 4_000,
        };
        // Text-only models always remain usable with DOM/AX.
        assert_eq!(
            choose_observation_mode_for(
                text_only,
                ObservationMode::Automatic,
                &needs(true, true, true)
            ),
            ObservationMode::DomAndAccessibility
        );
        assert_eq!(
            choose_observation_mode_for(
                text_only,
                ObservationMode::ScreenshotOnly,
                &needs(false, true, false)
            ),
            ObservationMode::DomAndAccessibility
        );
        // Automatic avoids a screenshot when structured data is sufficient.
        assert_eq!(
            choose_observation_mode_for(
                visual,
                ObservationMode::Automatic,
                &needs(true, false, false)
            ),
            ObservationMode::DomAndAccessibility
        );
        // Visual fallback for complex pages, failed actions or unhelpful structured data.
        assert_eq!(
            choose_observation_mode_for(
                visual,
                ObservationMode::Automatic,
                &needs(false, false, false)
            ),
            ObservationMode::Multimodal
        );
        assert_eq!(
            choose_observation_mode_for(
                visual,
                ObservationMode::Automatic,
                &needs(true, false, true)
            ),
            ObservationMode::Multimodal
        );
        assert_eq!(
            choose_observation_mode_for(
                visual,
                ObservationMode::Automatic,
                &needs(true, true, false)
            ),
            ObservationMode::Multimodal
        );
        // Grounding models without tools can use screenshot-only.
        assert_eq!(
            choose_observation_mode_for(
                grounding,
                ObservationMode::Automatic,
                &needs(false, true, false)
            ),
            ObservationMode::ScreenshotOnly
        );
        // Privacy refusal or insufficient context capacity falls back to structured data.
        let mut blocked = needs(false, true, false);
        blocked.privacy_allows_screenshot = false;
        assert_eq!(
            choose_observation_mode_for(visual, ObservationMode::Automatic, &blocked),
            ObservationMode::DomAndAccessibility
        );
        let mut tight = needs(false, true, false);
        tight.remaining_context_tokens = Some(1_000);
        assert_eq!(
            choose_observation_mode_for(visual, ObservationMode::Automatic, &tight),
            ObservationMode::DomAndAccessibility
        );
        // Explicit structured requests remain structured; modes round-trip through codes.
        assert_eq!(
            choose_observation_mode_for(
                visual,
                ObservationMode::DomOnly,
                &needs(false, true, false)
            ),
            ObservationMode::DomOnly
        );
        assert_eq!(
            choose_observation_mode_for(
                visual,
                ObservationMode::AccessibilityTree,
                &needs(false, true, false)
            ),
            ObservationMode::AccessibilityTree
        );
        for mode in [
            ObservationMode::Automatic,
            ObservationMode::DomOnly,
            ObservationMode::AccessibilityTree,
            ObservationMode::DomAndAccessibility,
            ObservationMode::Multimodal,
            ObservationMode::ScreenshotOnly,
        ] {
            assert_eq!(ObservationMode::from_code(mode.code()), Some(mode));
        }
    }
}
