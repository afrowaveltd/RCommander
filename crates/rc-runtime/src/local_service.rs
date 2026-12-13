//! Local inference provider lifecycle: identify, plan, start, verify (LIS.1–LIS.5).
//!
//! A local engine is not always running. Before this module the application could only say so: a
//! request to a configured loopback provider failed with a transport error and the owner had to
//! leave the window, find the server's own command in a terminal and come back. The headless half of
//! the answer is here, and it is deliberately *provider-neutral* — one lifecycle contract with a
//! small table of engines — because a Strata-shaped exception in the window would have to be written
//! again for the next local service:
//!
//! * [`identify`] turns one bounded read-only probe into a [`ServiceState`]: nothing listening, the
//!   engine answering but still booting, the engine ready, something else answering, or not a local
//!   endpoint at all;
//! * [`start_plan`] turns a configured [`rc_core::providers::ProviderConnection`] into an exact
//!   [`StartPlan`] — program, arguments, environment and run configuration — or into a refusal that
//!   names what is missing;
//! * [`launch`] starts that plan as a supervised child and waits, bounded and cancellable, until the
//!   endpoint identifies itself as ready.
//!
//! Four rules are enforced here rather than documented in prose:
//!
//! 1. **Nothing is started automatically.** There is no timer, no scheduler and no retry in this
//!    module: a start happens because a caller asked and an owner approved, and the call site in the
//!    application holds the reviewed dialog. Automatic start remains out of scope (see the plan's
//!    LIS section and PCX.4; the status entry keeps evidence separate).
//! 2. **A start is only ever for an endpoint this build does not find running.** An endpoint that
//!    answers is never "restarted", and a [`ServiceState::Foreign`] listener is a refusal rather
//!    than a target: replacing another product's server is not this feature.
//! 3. **Only loopback is probed or started.** A LAN or public endpoint is [`ServiceState::Remote`];
//!    this build does not know what runs there, cannot start it, and must not try.
//! 4. **The supervisor owns only what it started.** [`Supervised`] stops its own child when it is
//!    dropped, so a service this application started is a service it stops. An engine the owner
//!    started is never adopted, stopped or restarted — there is no adoption path at all.
//!
//! What this module never does: install or update an engine or a model, download weights, load a
//! model into memory on the owner's behalf, send a credential, perform inference to decide a state,
//! or decide that a *remote* provider should be reached. An engine that would need guessed arguments
//! is reported as unavailable ([`PlanError`]) rather than started.

mod engines;
mod plan;
mod probes;
mod process;
mod profiles;

#[cfg(test)]
mod tests;

pub use engines::{LocalEngine, ServiceState, identify};
pub use plan::{
    PlanError, StartOptions, StartPlan, find_program, may_start_automatically, plan_for, start_plan,
};
pub use probes::{Answer, HttpProbe, Probe};
pub use process::{LaunchRequest, StartError, Supervised, launch};
pub use profiles::{CliProfiles, Profiles, RunProfile};

/// How long the readiness loop waits between two identifications.
///
/// One second is short enough that the owner sees the state change promptly and long enough that a
/// four minute cold start costs a few hundred reads rather than a few hundred thousand.
pub const POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1_000);
