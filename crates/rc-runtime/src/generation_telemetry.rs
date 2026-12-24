//! Live generation telemetry (P3): active generation time, token rates and waits.
//!
//! The tracker is deliberately clock-injected: every event carries the monotonic
//! instant at which it was received from the provider, so painting the UI slowly or
//! polling an event channel late cannot distort the measured speed. Time spent
//! waiting for the provider, loading a model, preparing a prompt, running tools,
//! waiting for approval or waiting for another task is excluded from active
//! generation time. A detected stream silence pauses the active clock and keeps the
//! last usable rate instead of dropping it to zero.

use std::time::{Duration, Instant};

/// Conservative local character-to-token ratio used while streaming.
///
/// Provider-reported output tokens replace this estimate as soon as the round ends.
pub const LOCAL_CHARS_PER_TOKEN: f64 = 4.0;

/// Smallest silence before a stream is considered paused rather than merely slow.
const SILENCE_FLOOR: Duration = Duration::from_secs(15);
/// Multiple of the observed content interval before silence is treated as a pause.
const SILENCE_MULTIPLIER: u32 = 4;
/// Upper bound for the adaptive silence threshold.
const SILENCE_CEILING: Duration = Duration::from_secs(300);
/// Smoothing time constant of the current-rate EMA, in seconds.
const RATE_SMOOTHING_SECONDS: f64 = 3.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GenerationState {
    /// Sent or queued; no generated content has arrived yet.
    #[default]
    Waiting,
    /// Content (visible text or provider-supplied reasoning) is arriving.
    Generating,
    /// Content stopped for longer than the adaptive threshold.
    Paused,
    Completed,
    Interrupted,
}

impl GenerationState {
    pub fn code(self) -> &'static str {
        match self {
            Self::Waiting => "generation.state.waiting",
            Self::Generating => "generation.state.generating",
            Self::Paused => "generation.state.paused",
            Self::Completed => "generation.state.completed",
            Self::Interrupted => "generation.state.interrupted",
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, Self::Generating)
    }
}

/// Immutable numeric snapshot for one turn/attempt.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GenerationStats {
    pub state: GenerationState,
    pub requests: u64,
    pub input: u64,
    pub output: Option<u64>,
    pub input_estimated: bool,
    pub output_estimated: bool,
    /// Primary display rate: smoothed while generating, last usable when paused or
    /// waiting, provider-confirmed after completion when the provider supplied both
    /// output tokens and a generation duration.
    pub rate: Option<f64>,
    /// True when the primary rate is a local estimate rather than provider-confirmed.
    pub rate_estimated: bool,
    /// Average rate over active generation time only.
    pub average_rate: Option<f64>,
    /// Rate confirmed by provider token counts and provider generation duration.
    pub provider_rate: Option<f64>,
    /// Time from the request start to the first generated content.
    pub ttft: Option<Duration>,
    /// Time from the request start to the first visible answer content.
    pub first_visible: Option<Duration>,
    /// Active generation time only (excludes all waits and detected silences).
    pub active_duration: Duration,
    /// Known wait time (queue, provider start, load, prompt, tools, approvals).
    pub waiting_duration: Duration,
    /// Total elapsed time of the attempt.
    pub total_duration: Duration,
    pub reasoning_tokens: Option<u64>,
    pub cached_input_tokens: Option<u64>,
    /// Characters of generated content observed locally (text and reasoning).
    pub characters: u64,
    /// Localized i18n key for the current monotonic transport phase, when known.
    pub transport_phase_code: Option<&'static str>,
}

impl GenerationStats {
    /// True once any provider request was started.
    pub fn has_activity(&self) -> bool {
        self.requests > 0
            || self.input > 0
            || self.characters > 0
            || self.state != GenerationState::Waiting
    }
}

/// One attempt's live telemetry; independent per conversation, participant and turn.
#[derive(Debug, Default)]
pub struct GenerationTracker {
    state: GenerationState,
    started: Option<Instant>,
    round_started: Option<Instant>,
    round_open: bool,
    round_chars: u64,
    current_input: Option<u64>,
    requests: u64,
    input_total: u64,
    input_estimated: bool,
    completed_output: u64,
    output_estimated: bool,
    output_unknown: bool,
    characters: u64,
    visible_characters: u64,
    reasoning_total: Option<u64>,
    cached_total: Option<u64>,
    provider_rate_output: u64,
    provider_rate_duration: Duration,
    provider_rate_complete: bool,
    active_accumulated: Duration,
    active_started: Option<Instant>,
    active_at_last_content: Duration,
    last_content_at: Option<Instant>,
    waiting_accumulated: Duration,
    waiting_started: Option<Instant>,
    typical_interval: Option<Duration>,
    ema_rate: Option<f64>,
    last_rate: Option<f64>,
    ttft: Option<Duration>,
    first_visible: Option<Duration>,
    transport_phase_code: Option<&'static str>,
}

impl GenerationTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the current transport/protocol phase code for UI/telemetry display.
    pub fn set_transport_phase(&mut self, code: &'static str) {
        self.transport_phase_code = Some(code);
    }

    pub fn transport_phase_code(&self) -> Option<&'static str> {
        self.transport_phase_code
    }

    pub fn is_idle(&self) -> bool {
        self.started.is_none() && self.requests == 0 && self.state == GenerationState::Waiting
    }

    /// Record the send of one provider request. `estimated_input` is the prompt estimate.
    pub fn round_started(&mut self, at: Instant, estimated_input: u64) {
        if self.state == GenerationState::Generating {
            self.close_active_at(at);
        }
        if self.started.is_none() {
            self.started = Some(at);
            self.provider_rate_complete = true;
        }
        if self.round_open {
            // A late second start without an end: close the previous round as unknown.
            self.output_unknown = true;
            self.round_open = false;
            self.round_chars = 0;
        }
        if self.waiting_started.is_none() {
            self.waiting_started = Some(at);
        }
        if self.state != GenerationState::Completed && self.state != GenerationState::Interrupted {
            self.state = GenerationState::Waiting;
        }
        self.round_started = Some(at);
        self.round_open = true;
        self.round_chars = 0;
        self.current_input = Some(estimated_input);
        self.requests = self.requests.saturating_add(1);
        self.typical_interval = None;
    }

    /// Record a keep-alive or metadata event: liveness only, never generation.
    pub fn activity(&mut self, _at: Instant) {
        // Deliberately does not start the generation clock, update the rate or reset silence.
    }

    /// Record arrived generated content. `visible` is false for separate reasoning fields.
    pub fn content(&mut self, at: Instant, characters: usize, visible: bool) {
        if characters == 0
            || matches!(
                self.state,
                GenerationState::Completed | GenerationState::Interrupted
            )
        {
            return;
        }
        if self.started.is_none() {
            self.started = Some(at);
            self.provider_rate_complete = true;
        }
        match self.state {
            GenerationState::Waiting => {
                self.close_waiting(at);
                self.active_started = Some(at);
                self.active_at_last_content = self.active_accumulated;
                self.last_content_at = Some(at);
                self.typical_interval = None;
            }
            GenerationState::Paused => {
                self.active_started = Some(at);
                self.active_at_last_content = self.active_accumulated;
                self.last_content_at = Some(at);
            }
            GenerationState::Generating => {
                // If the observed silence exceeded the adaptive threshold, the gap is
                // excluded from active generation time on resume.
                let paused = self.last_content_at.is_some_and(|last| {
                    at.saturating_duration_since(last) > self.silence_threshold()
                });
                if paused {
                    if let Some(last) = self.last_content_at {
                        self.close_active_at(last);
                    }
                    self.active_started = Some(at);
                    self.active_at_last_content = self.active_accumulated;
                    self.last_content_at = Some(at);
                } else {
                    let start = self.active_started.unwrap_or(at);
                    let active_now = self.active_accumulated + at.saturating_duration_since(start);
                    let delta = active_now.saturating_sub(self.active_at_last_content);
                    if !delta.is_zero() {
                        let delta_seconds = delta.as_secs_f64();
                        if let Some(last) = self.last_content_at {
                            let wall = at.saturating_duration_since(last);
                            if !wall.is_zero() {
                                self.typical_interval = Some(match self.typical_interval {
                                    None => wall,
                                    Some(previous) => previous.mul_f64(0.8) + wall.mul_f64(0.2),
                                });
                            }
                        }
                        let instantaneous =
                            (characters as f64 / LOCAL_CHARS_PER_TOKEN) / delta_seconds;
                        let alpha = (delta_seconds / (delta_seconds + RATE_SMOOTHING_SECONDS))
                            .clamp(0.0, 1.0);
                        let smoothed = self.ema_rate.map_or(instantaneous, |previous| {
                            previous + alpha * (instantaneous - previous)
                        });
                        self.ema_rate = Some(smoothed);
                        self.last_rate = Some(smoothed);
                        self.active_at_last_content = active_now;
                    }
                    self.last_content_at = Some(at);
                }
            }
            GenerationState::Completed | GenerationState::Interrupted => return,
        }
        self.state = GenerationState::Generating;
        if self.active_started.is_none() {
            self.active_started = Some(at);
            self.active_at_last_content = self.active_accumulated;
            self.last_content_at = Some(at);
        }
        let elapsed = self
            .round_started
            .map(|start| at.saturating_duration_since(start));
        if self.ttft.is_none() {
            self.ttft = elapsed;
        }
        if visible && self.first_visible.is_none() {
            self.first_visible = elapsed;
        }
        self.round_chars = self.round_chars.saturating_add(characters as u64);
        self.characters = self.characters.saturating_add(characters as u64);
        if visible {
            self.visible_characters = self.visible_characters.saturating_add(characters as u64);
        }
    }

    /// Explicitly known waiting: tool execution, approval, MCP server, queue, etc.
    pub fn known_wait(&mut self, at: Instant) {
        if matches!(
            self.state,
            GenerationState::Completed | GenerationState::Interrupted
        ) {
            return;
        }
        if self.state == GenerationState::Generating {
            self.close_active_at(at);
            self.last_content_at = None;
        }
        if self.started.is_some() && self.waiting_started.is_none() {
            self.waiting_started = Some(at);
        }
        if self.started.is_some() {
            self.state = GenerationState::Waiting;
        }
    }

    /// Finish one provider round with the provider-reported usage, when it supplied any.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_round(
        &mut self,
        at: Instant,
        input: Option<u64>,
        output: Option<u64>,
        generation: Option<Duration>,
        reasoning: Option<u64>,
        cached: Option<u64>,
    ) {
        if !self.round_open {
            return;
        }
        if self.state == GenerationState::Generating {
            self.close_active_at(at);
        }
        self.close_waiting(at);
        let estimated_input = self.current_input.unwrap_or(0);
        self.input_total = self
            .input_total
            .saturating_add(input.unwrap_or(estimated_input));
        if input.is_none() {
            self.input_estimated = true;
        }
        if let Some(count) = output {
            self.completed_output = self.completed_output.saturating_add(count);
        } else if self.round_chars > 0 {
            self.completed_output = self
                .completed_output
                .saturating_add(self.round_chars.div_ceil(LOCAL_CHARS_PER_TOKEN as u64));
            self.output_estimated = true;
        } else {
            self.output_unknown = true;
        }
        let measured = generation.filter(|duration| !duration.is_zero());
        match (output, measured) {
            (Some(count), Some(duration)) => {
                self.provider_rate_output = self.provider_rate_output.saturating_add(count);
                self.provider_rate_duration = self.provider_rate_duration.saturating_add(duration);
            }
            _ => {
                self.provider_rate_complete = false;
            }
        }
        if let Some(count) = reasoning {
            self.reasoning_total = Some(self.reasoning_total.unwrap_or(0).saturating_add(count));
        }
        if let Some(count) = cached {
            self.cached_total = Some(self.cached_total.unwrap_or(0).saturating_add(count));
        }
        self.round_chars = 0;
        self.round_open = false;
        self.round_started = None;
        self.current_input = None;
        self.waiting_started = Some(at);
        if !matches!(
            self.state,
            GenerationState::Completed | GenerationState::Interrupted
        ) {
            self.state = GenerationState::Waiting;
        }
    }

    /// The turn completed successfully.
    pub fn complete(&mut self, at: Instant) {
        if matches!(self.state, GenerationState::Completed) {
            return;
        }
        if self.state == GenerationState::Generating {
            self.close_active_at(at);
            self.last_content_at = None;
        }
        self.close_waiting(at);
        if self.round_open {
            // A reply arrived without a usage event: keep the local estimate.
            self.finish_round(at, None, None, None, None, None);
        }
        self.state = GenerationState::Completed;
    }

    /// The turn was cancelled, interrupted or failed after it started.
    pub fn interrupt(&mut self, at: Instant) {
        if self.state == GenerationState::Completed {
            return;
        }
        if self.state == GenerationState::Generating {
            self.close_active_at(at);
            self.last_content_at = None;
        }
        self.close_waiting(at);
        if self.round_open {
            if self.round_chars > 0 {
                self.completed_output = self
                    .completed_output
                    .saturating_add(self.round_chars.div_ceil(LOCAL_CHARS_PER_TOKEN as u64));
                self.output_estimated = true;
            }
            self.round_chars = 0;
            self.round_open = false;
            self.round_started = None;
            self.current_input = None;
        }
        self.state = GenerationState::Interrupted;
    }

    fn close_active_at(&mut self, at: Instant) {
        if let Some(start) = self.active_started.take() {
            let end = if at >= start { at } else { start };
            self.active_accumulated = self
                .active_accumulated
                .saturating_add(end.saturating_duration_since(start));
        }
        self.active_at_last_content = self.active_accumulated;
    }

    fn close_waiting(&mut self, at: Instant) {
        if let Some(start) = self.waiting_started.take() {
            let end = if at >= start { at } else { start };
            self.waiting_accumulated = self
                .waiting_accumulated
                .saturating_add(end.saturating_duration_since(start));
        }
    }

    fn silence_threshold(&self) -> Duration {
        match self.typical_interval {
            Some(interval) => interval
                .saturating_mul(SILENCE_MULTIPLIER)
                .max(SILENCE_FLOOR)
                .min(SILENCE_CEILING),
            None => SILENCE_FLOOR,
        }
    }

    fn silence_detected(&self, now: Instant) -> bool {
        self.state == GenerationState::Generating
            && self
                .last_content_at
                .is_some_and(|last| now.saturating_duration_since(last) > self.silence_threshold())
    }

    /// Snapshot at `now` without mutating the tracker. Detects silence as a paused state
    /// and freezes active time at the last content receipt.
    pub fn snapshot(&self, now: Instant) -> GenerationStats {
        if self.started.is_none() && self.requests == 0 {
            return GenerationStats::default();
        }
        let paused = self.silence_detected(now);
        let state = if paused {
            GenerationState::Paused
        } else {
            self.state
        };
        let active_now = match (self.state, self.active_started) {
            (GenerationState::Generating, Some(start)) if !paused => {
                self.active_accumulated + now.saturating_duration_since(start)
            }
            (GenerationState::Generating, Some(start)) => {
                let end = self.last_content_at.unwrap_or(start);
                self.active_accumulated + end.max(start).saturating_duration_since(start)
            }
            _ => self.active_accumulated,
        };
        let waiting_now = match (self.state, self.waiting_started) {
            (GenerationState::Waiting, Some(start)) => {
                self.waiting_accumulated + now.saturating_duration_since(start)
            }
            _ => self.waiting_accumulated,
        };
        let total = self
            .started
            .map_or(Duration::ZERO, |start| now.saturating_duration_since(start));
        let live_round_tokens = self.round_chars.div_ceil(LOCAL_CHARS_PER_TOKEN as u64);
        let output = if self.output_unknown && self.completed_output == 0 && live_round_tokens == 0
        {
            None
        } else {
            Some(self.completed_output.saturating_add(live_round_tokens))
        };
        let output_estimated = self.output_estimated || self.round_open || self.round_chars > 0;
        let input = self.input_total.saturating_add(if self.round_open {
            self.current_input.unwrap_or(0)
        } else {
            0
        });
        let input_estimated = self.input_estimated || self.round_open;

        let estimated_tokens = self.characters as f64 / LOCAL_CHARS_PER_TOKEN;
        let completed_tokens = if self.output_unknown {
            estimated_tokens
        } else if self.output_estimated || self.round_open {
            self.completed_output as f64 + self.round_chars as f64 / LOCAL_CHARS_PER_TOKEN
        } else {
            self.completed_output as f64
        };
        let average_rate = if active_now.is_zero() {
            None
        } else {
            let tokens = if state == GenerationState::Generating || self.round_open {
                estimated_tokens
            } else {
                completed_tokens
            };
            (tokens > 0.0).then_some(tokens / active_now.as_secs_f64())
        };
        let provider_rate = if self.provider_rate_complete
            && !self.round_open
            && !self.provider_rate_duration.is_zero()
            && self.provider_rate_output > 0
        {
            Some(self.provider_rate_output as f64 / self.provider_rate_duration.as_secs_f64())
        } else {
            None
        };
        let current_rate = self.ema_rate.or(self.last_rate);
        let (rate, rate_estimated) = match state {
            GenerationState::Generating => (current_rate.or(average_rate), true),
            GenerationState::Paused | GenerationState::Waiting => {
                (current_rate.or(average_rate), true)
            }
            GenerationState::Completed | GenerationState::Interrupted => {
                if let Some(exact) = provider_rate {
                    (Some(exact), false)
                } else {
                    (average_rate, true)
                }
            }
        };
        GenerationStats {
            state,
            requests: self.requests,
            input,
            output,
            input_estimated,
            output_estimated,
            rate,
            rate_estimated: rate.is_some() && rate_estimated,
            average_rate,
            provider_rate,
            ttft: self.ttft,
            first_visible: self.first_visible,
            active_duration: active_now,
            waiting_duration: waiting_now,
            total_duration: total,
            reasoning_tokens: self.reasoning_total,
            cached_input_tokens: self.cached_total,
            characters: self.characters,
            transport_phase_code: self.transport_phase_code,
        }
    }
}

/// Format a duration for compact UI labels; `None` stays an explicit dash.
pub fn format_duration(duration: Option<Duration>) -> String {
    match duration {
        None => "—".into(),
        Some(duration) if duration.as_secs_f64() < 1.0 => {
            format!("{:.0}ms", duration.as_secs_f64() * 1000.0)
        }
        Some(duration) => format!("{:.1}s", duration.as_secs_f64()),
    }
}

/// Format a rate with the precision needed for both very slow and very fast models.
/// Returns `None` when no measurement is available.
pub fn format_rate(rate: Option<f64>, estimated: bool) -> Option<String> {
    let rate = rate.filter(|value| value.is_finite() && *value >= 0.0)?;
    let digits = if rate < 10.0 { 2 } else { 1 };
    let number = format!("{rate:.digits$}");
    Some(if estimated {
        format!("≈ {number}")
    } else {
        number
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Instant {
        Instant::now()
    }

    fn ms(ms: u64) -> Duration {
        Duration::from_millis(ms)
    }

    fn stream_rate(rate: f64) -> GenerationStats {
        // One token (4 ASCII characters) per interval; measured over 10 tokens.
        let interval = Duration::from_secs_f64(1.0 / rate);
        let base = base();
        let mut tracker = GenerationTracker::new();
        tracker.round_started(base, 100);
        for index in 1..=10u32 {
            let at = base + interval.mul_f64(f64::from(index)).max(ms(1));
            tracker.content(at, 4, true);
            if index == 5 {
                let live = tracker.snapshot(at);
                assert_eq!(live.state, GenerationState::Generating);
                assert!(
                    live.rate.is_some(),
                    "live rate must be present while generating at {rate} tok/s"
                );
                assert!(live.rate_estimated);
                assert!(live.ttft.is_some());
            }
        }
        let end = base + interval.mul_f64(10.0).max(ms(10));
        tracker.finish_round(
            end,
            Some(100),
            Some(10),
            Some(interval.mul_f64(10.0)),
            None,
            None,
        );
        tracker.complete(end + ms(1));
        tracker.snapshot(end + ms(1))
    }

    #[test]
    fn live_rates_cover_slow_to_fast_streams_without_waiting_for_completion() {
        for rate in [0.1, 0.5, 1.4, 20.0, 150.0, 300.0, 1000.0] {
            let done = stream_rate(rate);
            assert_eq!(done.state, GenerationState::Completed);
            assert_eq!(done.requests, 1);
            assert_eq!(done.output, Some(10));
            assert!(!done.output_estimated);
            let measured = done.rate.expect("provider-confirmed rate");
            assert!(
                (measured - rate).abs() / rate < 0.05,
                "measured {measured} should match {rate}"
            );
            assert!(!done.rate_estimated);
            assert_eq!(done.provider_rate, Some(measured));
        }
    }

    #[test]
    fn thirty_second_tool_wait_is_excluded_from_active_generation_time() {
        let base = base();
        let mut tracker = GenerationTracker::new();
        tracker.round_started(base, 100);
        tracker.content(base + ms(100), 8, true);
        tracker.content(base + ms(300), 8, true);
        tracker.finish_round(base + ms(400), Some(100), Some(10), None, None, None);
        tracker.known_wait(base + ms(400));
        tracker.round_started(base + ms(30_400), 200);
        tracker.content(base + ms(30_500), 8, true);
        tracker.finish_round(base + ms(30_600), Some(200), Some(10), None, None, None);
        tracker.complete(base + ms(30_610));
        let stats = tracker.snapshot(base + ms(30_610));
        assert!(stats.active_duration < ms(1_000));
        assert!(stats.waiting_duration >= ms(29_900));
        assert!(stats.total_duration >= ms(30_000));
        assert_eq!(stats.requests, 2);
        assert_eq!(stats.output, Some(20));
        assert!(
            stats.rate.is_some(),
            "last rate is preserved through the wait"
        );
        assert!(
            stats.rate_estimated,
            "no provider duration => qualified estimate"
        );
    }

    #[test]
    fn reasoning_before_visible_text_counts_once_and_first_visible_is_separate() {
        let base = base();
        let mut tracker = GenerationTracker::new();
        tracker.round_started(base, 50);
        tracker.content(base + ms(200), 12, false);
        let after_reasoning = tracker.snapshot(base + ms(300));
        assert_eq!(after_reasoning.state, GenerationState::Generating);
        assert!(after_reasoning.ttft.is_some());
        assert!(after_reasoning.first_visible.is_none());
        assert!(after_reasoning.rate.is_some());
        tracker.content(base + ms(500), 20, true);
        let visible = tracker.snapshot(base + ms(500));
        assert_eq!(visible.first_visible, Some(ms(500)));
        assert!(visible.ttft.unwrap() < visible.first_visible.unwrap());
        tracker.finish_round(
            base + ms(600),
            Some(50),
            Some(8),
            Some(ms(600)),
            Some(3),
            None,
        );
        tracker.complete(base + ms(610));
        let done = tracker.snapshot(base + ms(610));
        assert_eq!(
            done.output,
            Some(8),
            "reasoning inside output is not added twice"
        );
        assert_eq!(done.reasoning_tokens, Some(3));
        assert!(done.rate.is_some());
    }

    #[test]
    fn missing_provider_duration_keeps_a_locally_measured_estimate() {
        let base = base();
        let mut tracker = GenerationTracker::new();
        tracker.round_started(base, 100);
        tracker.content(base + ms(100), 8, true);
        tracker.content(base + ms(1_100), 8, true);
        let live = tracker.snapshot(base + ms(1_100));
        assert!(live.rate.is_some());
        assert!(live.rate_estimated);
        tracker.finish_round(base + ms(1_200), Some(100), Some(4), None, None, None);
        tracker.complete(base + ms(1_210));
        let done = tracker.snapshot(base + ms(1_210));
        assert_eq!(done.output, Some(4));
        assert!(done.provider_rate.is_none());
        let rate = done
            .rate
            .expect("local estimate replaces missing provider duration");
        assert!(rate > 0.0);
        assert!(done.rate_estimated);
    }

    #[test]
    fn missing_token_counts_fall_back_to_a_local_character_estimate_and_mark_it() {
        let base = base();
        let mut tracker = GenerationTracker::new();
        tracker.round_started(base, 100);
        tracker.content(base + ms(100), 40, true);
        tracker.finish_round(base + ms(500), None, None, Some(ms(400)), None, None);
        tracker.complete(base + ms(510));
        let done = tracker.snapshot(base + ms(510));
        assert_eq!(done.output, Some(10));
        assert!(done.output_estimated);
        assert!(done.input_estimated);
        assert!(done.rate.is_some());
        assert!(done.rate_estimated);
    }

    #[test]
    fn silence_beyond_the_adaptive_threshold_pauses_without_dropping_the_last_rate() {
        let base = base();
        let mut tracker = GenerationTracker::new();
        tracker.round_started(base, 100);
        // 1.4 tok/s ~= 714 ms/token; first few tokens establish a typical interval.
        for (index, at) in [ms(200), ms(900), ms(1_600), ms(2_300)]
            .into_iter()
            .enumerate()
        {
            tracker.content(base + at, 4, true);
            if index > 0 {
                assert!(tracker.snapshot(base + at).rate.is_some(), "step {index}");
            }
        }
        tracker.activity(base + ms(3_000)); // keep-alive only
        let steady = tracker.snapshot(base + ms(3_000));
        assert_eq!(steady.state, GenerationState::Generating);
        let last_rate = steady.rate.expect("rate before silence");
        // Adaptive threshold: max(15s, 4 * 0.7s) = 15s; 1.4 tok/s is not harmed.
        let slow_still_active = tracker.snapshot(base + ms(14_000));
        assert_eq!(slow_still_active.state, GenerationState::Generating);
        let paused = tracker.snapshot(base + ms(40_000));
        assert_eq!(paused.state, GenerationState::Paused);
        assert_eq!(
            paused.rate,
            Some(last_rate),
            "last useful rate is preserved"
        );
        // Resume after the silence excludes the gap from active time.
        tracker.content(base + ms(41_000), 4, true);
        let resumed = tracker.snapshot(base + ms(41_000));
        assert_eq!(resumed.state, GenerationState::Generating);
        assert!(resumed.active_duration < ms(5_000));
    }

    #[test]
    fn irregular_blocks_and_keepalives_do_not_inflate_the_rate() {
        let base = base();
        let mut tracker = GenerationTracker::new();
        tracker.round_started(base, 100);
        tracker.activity(base + ms(100));
        let waiting = tracker.snapshot(base + ms(100));
        assert_eq!(waiting.requests, 1);
        assert_eq!(waiting.state, GenerationState::Waiting);
        assert!(
            waiting.rate.is_none(),
            "keepalive must not start generation"
        );
        tracker.content(base + ms(200), 40, true);
        tracker.activity(base + ms(300));
        tracker.content(base + ms(1_200), 4, true);
        tracker.activity(base + ms(1_300));
        tracker.content(base + ms(1_400), 80, true);
        let live = tracker.snapshot(base + ms(1_400));
        assert!(live.rate.is_some());
        assert_eq!(live.output, Some(31));
        assert!(live.output_estimated);
    }

    #[test]
    fn two_instances_of_the_same_model_have_independent_counters() {
        let base = base();
        let mut a = GenerationTracker::new();
        let mut b = GenerationTracker::new();
        a.round_started(base, 100);
        b.round_started(base + ms(50), 100);
        a.content(base + ms(100), 40, true);
        b.content(base + ms(150), 8, true);
        let sa = a.snapshot(base + ms(200));
        let sb = b.snapshot(base + ms(200));
        assert_eq!(sa.output, Some(10));
        assert_eq!(sb.output, Some(2));
        assert_eq!(sb.requests, 1);
        assert_ne!(sa.active_duration, sb.active_duration);
    }

    #[test]
    fn interruption_keeps_the_statistics_of_the_partial_turn() {
        let base = base();
        let mut tracker = GenerationTracker::new();
        tracker.round_started(base, 100);
        tracker.content(base + ms(100), 40, true);
        tracker.content(base + ms(600), 40, true);
        tracker.interrupt(base + ms(700));
        let stats = tracker.snapshot(base + ms(700));
        assert_eq!(stats.state, GenerationState::Interrupted);
        assert_eq!(stats.output, Some(20));
        assert!(stats.output_estimated);
        assert!(stats.active_duration >= ms(500));
        assert!(stats.rate.is_some());
    }

    #[test]
    fn transport_phase_is_reported_in_the_live_snapshot_without_starting_generation() {
        let base = base();
        let mut tracker = GenerationTracker::new();
        tracker.round_started(base, 100);
        tracker.set_transport_phase("transport.phase.first_content");
        let waiting = tracker.snapshot(base + ms(100));
        assert_eq!(waiting.state, GenerationState::Waiting);
        assert_eq!(
            waiting.transport_phase_code,
            Some("transport.phase.first_content")
        );
        assert!(waiting.active_duration.is_zero());
        tracker.content(base + ms(300), 8, true);
        tracker.set_transport_phase("transport.phase.generating");
        let live = tracker.snapshot(base + ms(300));
        assert_eq!(live.state, GenerationState::Generating);
        assert_eq!(
            live.transport_phase_code,
            Some("transport.phase.generating")
        );
    }

    #[test]
    fn formatting_distinguishes_exact_approximate_and_unavailable() {
        assert_eq!(format_rate(Some(312.8), false), Some("312.8".into()));
        assert_eq!(format_rate(Some(312.8), true), Some("≈ 312.8".into()));
        assert_eq!(format_rate(Some(0.1), true), Some("≈ 0.10".into()));
        assert_eq!(format_rate(None, false), None);
        assert_eq!(format_duration(Some(Duration::from_millis(250))), "250ms");
        assert_eq!(format_duration(Some(Duration::from_secs(2))), "2.0s");
        assert_eq!(format_duration(None), "—");
    }
}
