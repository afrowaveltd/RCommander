//! Provider-neutral capacity readings from adapters (Phase 25.11.1–25.11.2).
//!
//! The executor's threshold acts on [`rc_core::provider_capacity::Snapshot`], which is
//! deliberately narrow. This module is where a *reading* is produced, and every provider-specific
//! detail stops here: the workload executor never learns a provider's name, its protocol or its
//! notion of a quota.
//!
//! Two adapters ship in this increment:
//!
//! * [`codex`] reads the documented, installed Codex App Server protocol
//!   (`account/rateLimits/read`), which reports real quota windows, reset times and a credit
//!   balance.
//! * [`local_report`] turns the one capacity fact a local inference server can honestly state —
//!   whether it answers at all — into the same neutral shape, so a local provider is displayed on
//!   equal terms instead of being given a quota it does not have.
//!
//! Provider-reported *context* capacity is a different fact and is not duplicated here: it already
//! arrives as [`rc_core::generation::ContextCapacity`] with `ContextSource::ProviderReported`,
//! which is what the routing and the settings surface read.
//!
//! What no adapter here does: consume a reset credit, buy credits, email a nudge, call an
//! undocumented billing endpoint, or bypass a provider limit. Every request is a read.

pub mod codex;
#[cfg(test)]
mod tests;
pub use codex::{AppServer, CodexCapacity, ProcessAppServer};

use rc_core::provider_capacity::{Availability, Exhaustion, Reader, Report, Snapshot};

/// The neutral reading for a local binding: answered, or not answered, and nothing else.
///
/// A local server meters nothing, so its percentage, credit balance and exhaustion stay unknown
/// by construction. [`Report::snapshot`] therefore returns `None`, the executor's threshold does
/// nothing, and a status surface shows "unknown" rather than an invented allowance.
pub fn local_report(provider: impl Into<String>, answered: bool, observed_at: i64) -> Report {
    Report {
        provider: provider.into(),
        availability: if answered {
            Availability::Answered
        } else {
            Availability::Unanswered {
                reason: "the local provider did not answer".into(),
            }
        },
        // A local server has no quota window and no credit balance to report.
        windows: Vec::new(),
        credit: None,
        exhaustion: Exhaustion::NotReported,
        ordinary_usage: None,
        observed_at,
        stale_at: None,
    }
}

/// A planner that also answers the executor's capacity question from a real adapter.
///
/// This is the seam that connects a provider to a workload without teaching the executor anything
/// about providers: [`rc_core::executor::run`] asks its [`rc_core::executor::Planner`] for a
/// reading before every step, the decorator forwards the planning to the planner the caller built,
/// and the answer comes from whatever adapter the caller installed.
///
/// The decorator adds nothing of its own. It does not estimate, it does not remember a previous
/// reading, and it cannot decide that work may continue: an unanswered or stale reading becomes
/// `None`, which the executor treats as "no capacity evidence" and never as permission.
pub struct CapacityPlanner<P> {
    inner: P,
    reader: Box<dyn Reader>,
    clock: Box<dyn Fn() -> i64 + Send>,
}

impl<P> CapacityPlanner<P> {
    /// Wrap `inner`, answering capacity from `reader`.
    ///
    /// `clock` is a parameter rather than a call to the system clock so a test can place a reading
    /// in time, and so a caller that already knows "now" does not get two different times.
    pub fn new(
        inner: P,
        reader: Box<dyn Reader>,
        clock: impl Fn() -> i64 + Send + 'static,
    ) -> Self {
        Self {
            inner,
            reader,
            clock: Box::new(clock),
        }
    }

    /// The inner planner, for a caller that wants it back.
    pub fn into_inner(self) -> P {
        self.inner
    }

    /// The inner planner by reference, which is how a run re-points the planner after a handover
    /// without rebuilding the decorator and losing the adapter it holds.
    pub fn inner_mut(&mut self) -> &mut P {
        &mut self.inner
    }

    /// The inner planner, for a caller that needs to read from it.
    pub fn inner(&self) -> &P {
        &self.inner
    }
}

impl<P: rc_core::executor::Planner> rc_core::executor::Planner for CapacityPlanner<P> {
    fn plan(
        &mut self,
        spec: &rc_core::workload::StepSpec,
    ) -> Result<Vec<rc_core::executor::PlannedOperation>, String> {
        self.inner.plan(spec)
    }

    fn capacity(&mut self, _provider: &str) -> Option<Snapshot> {
        // The provider is the adapter's business, not the executor's, so the argument is ignored:
        // one decorator answers for the provider it was built with.
        let now = (self.clock)();
        self.reader.read(now).snapshot(now)
    }
}

/// A reader that keeps the last reading where a status surface can find it.
///
/// A run needs the provider's [`Report`] for the owner — provenance, windows, reset times — but the
/// executor only ever consumes the derived [`Snapshot`]. Rather than read the provider twice, which
/// would double the probes and could show two different readings, the adapter is wrapped in this
/// cell: the executor's question and the owner's question are answered from the same read.
pub struct CachedReader {
    inner: Box<dyn Reader>,
    last: std::sync::Arc<std::sync::Mutex<Option<Report>>>,
}

impl CachedReader {
    /// Wrap `inner`, publishing every reading into `last` where the caller can read it back.
    pub fn new(
        inner: Box<dyn Reader>,
        last: std::sync::Arc<std::sync::Mutex<Option<Report>>>,
    ) -> Self {
        Self { inner, last }
    }
}

impl Reader for CachedReader {
    fn read(&mut self, now: i64) -> Report {
        let report = self.inner.read(now);
        // A poisoned cell loses the display value, never the reading: the answer the executor
        // receives is the one the adapter gave.
        let mut slot = self.last.lock().unwrap_or_else(|error| error.into_inner());
        *slot = Some(report.clone());
        drop(slot);
        report
    }
}

/// The neutral report for a provider that could not be asked, with the bounded reason.
///
/// A local inference server meters nothing, so "did it answer" is the only capacity fact it can
/// honestly report; the reason a probe failed is transport evidence, kept short and stripped of
/// control characters before it can reach a status surface.
pub fn unanswered_report(provider: impl Into<String>, reason: &str, observed_at: i64) -> Report {
    let cleaned: String = reason
        .chars()
        .filter(|character| !character.is_control())
        .take(200)
        .collect();
    Report::unanswered(provider, cleaned.trim(), observed_at)
}

/// Reads the one capacity fact a local inference server can honestly state.
///
/// A local server meters nothing, so this adapter never reports a percentage, a credit balance, a
/// reset time or an exhaustion verdict: it reports whether a read-only listing succeeded and, when
/// it did not, the bounded transport label. That is what makes "unknown" visible on the status
/// surface instead of inventing an allowance, and it is a real request over the owner's own
/// transport — the same proxy, TLS and scoping every other exchange uses.
pub struct AvailabilityReader {
    provider: Box<dyn rc_llm::Provider>,
    label: String,
}

impl AvailabilityReader {
    /// Read availability from `provider`, labelled with the connection it belongs to.
    pub fn new(provider: Box<dyn rc_llm::Provider>, label: impl Into<String>) -> Self {
        Self {
            provider,
            label: label.into(),
        }
    }
}

impl Reader for AvailabilityReader {
    fn read(&mut self, now: i64) -> Report {
        match self.provider.list_models() {
            // Answering the listing is the whole fact. How many models came back is provenance the
            // owner may read elsewhere; it is not capacity and is never turned into one.
            Ok(_) => local_report(self.label.clone(), true, now),
            Err(error) => unanswered_report(self.label.clone(), &error.to_string(), now),
        }
    }
}
