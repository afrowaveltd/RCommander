//! Bounded, cancellable name resolution for the shared transport (Phase 37.1).
//!
//! The transport must never let a slow or hostile resolver decide how long a
//! request lives, how many threads exist or whether an abandoned request still
//! dials. This module therefore provides:
//!
//! * a [`Resolver`] contract with a polled [`Lookup`] handle, so the caller keeps
//!   its own deadline and cancellation decision;
//! * a shared [`LookupPool`] with a fixed worker count and a fixed queue, so the
//!   number of concurrent lookups is bounded for the whole process instead of
//!   growing with the number of requests;
//! * the ability to substitute a deterministic resolver in fixtures, which is how
//!   mixed answers, answer changes and resolver failures are tested without real
//!   DNS.
//!
//! A lookup that the caller abandoned keeps running inside its worker until the
//! operating system returns, because a blocking `getaddrinfo` call cannot be
//! interrupted. The abandoned answer is dropped and can never be dialed; the
//! worker becomes available again as soon as the platform call returns. When
//! every worker is busy and the queue is full, [`ResolveError::Busy`] is
//! returned instead of queueing without limit.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// How long a waiter sleeps before it re-checks cancellation and the deadline.
const POLL: Duration = Duration::from_millis(40);

/// Default number of concurrent lookups for the whole process.
pub const DEFAULT_WORKERS: usize = 4;

/// Default number of lookups waiting for a free worker.
pub const DEFAULT_QUEUE: usize = 64;

/// Why a lookup produced no addresses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolveError {
    /// The platform resolver failed or the name genuinely does not exist.
    Failed(String),
    /// Every worker is busy and the bounded queue is full.
    Busy,
    /// The caller cancelled before an answer arrived.
    Cancelled,
    /// The caller's deadline passed before an answer arrived.
    TimedOut,
}

impl ResolveError {
    /// Stable machine-readable code for audit records and diagnostics.
    pub fn code(&self) -> &'static str {
        match self {
            ResolveError::Failed(_) => "dns.failed",
            ResolveError::Busy => "dns.busy",
            ResolveError::Cancelled => "dns.cancelled",
            ResolveError::TimedOut => "dns.timed_out",
        }
    }
}

impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolveError::Failed(detail) => write!(f, "name resolution failed: {detail}"),
            ResolveError::Busy => f.write_str("too many pending name resolutions"),
            ResolveError::Cancelled => f.write_str("name resolution cancelled"),
            ResolveError::TimedOut => f.write_str("name resolution timed out"),
        }
    }
}

impl std::error::Error for ResolveError {}

/// One in-flight lookup.
///
/// Dropping the handle abandons the lookup: the worker still finishes the
/// platform call, but its answer is discarded and is never dialed.
#[derive(Debug)]
pub struct Lookup {
    receiver: Receiver<Result<Vec<SocketAddr>, ResolveError>>,
}

impl Lookup {
    /// Wait for the answer while respecting a hard deadline and cancellation.
    ///
    /// A late answer that arrives after cancellation or after the deadline is
    /// refused here, so the caller cannot dial a socket the user already
    /// stopped.
    pub fn wait(
        &self,
        deadline: Instant,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<SocketAddr>, ResolveError> {
        loop {
            if cancelled() {
                return Err(ResolveError::Cancelled);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(ResolveError::TimedOut);
            }
            match self.receiver.recv_timeout(remaining.min(POLL)) {
                Ok(Ok(addresses)) => {
                    if cancelled() {
                        return Err(ResolveError::Cancelled);
                    }
                    if Instant::now() >= deadline {
                        return Err(ResolveError::TimedOut);
                    }
                    return Ok(addresses);
                }
                Ok(Err(error)) => return Err(error),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(ResolveError::Failed(
                        "the resolution worker stopped without an answer".to_string(),
                    ));
                }
            }
        }
    }
}

/// Starts lookups without blocking the caller.
pub trait Resolver: Send + Sync {
    /// Begin resolving `host:port`. The returned handle is polled by the caller.
    fn start(&self, host: String, port: u16) -> Result<Lookup, ResolveError>;
}

/// The platform resolver. Connectivity and privacy settings are the user's.
fn system_lookup(host: &str, port: u16) -> Result<Vec<SocketAddr>, ResolveError> {
    use std::net::ToSocketAddrs;
    match (host, port).to_socket_addrs() {
        Ok(addresses) => {
            let addresses: Vec<SocketAddr> = addresses.collect();
            if addresses.is_empty() {
                Err(ResolveError::Failed("no addresses returned".to_string()))
            } else {
                Ok(addresses)
            }
        }
        Err(_) => Err(ResolveError::Failed(
            "the platform resolver returned no answer".to_string(),
        )),
    }
}

type LookupFn = dyn Fn(&str, u16) -> Result<Vec<SocketAddr>, ResolveError> + Send + Sync;

struct Job {
    host: String,
    port: u16,
    reply: SyncSender<Result<Vec<SocketAddr>, ResolveError>>,
}

/// The bounded hand-off between callers and workers, rate-limited by capacity.
struct Queue {
    jobs: Mutex<VecDeque<Job>>,
    ready: Condvar,
    capacity: usize,
    /// Jobs queued or running. Bounding this, not just the queue, is what keeps
    /// the number of concurrent lookups a property of the application.
    in_flight: std::sync::atomic::AtomicUsize,
}

fn queue_lock(queue: &Queue) -> std::sync::MutexGuard<'_, VecDeque<Job>> {
    queue
        .jobs
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// A fixed set of lookup workers with a bounded queue.
///
/// The pool is reusable and shareable: one instance serves every request in the
/// process, so the concurrency ceiling is a property of the application rather
/// than of a single caller.
pub struct LookupPool {
    queue: Arc<Queue>,
    workers: usize,
}

impl LookupPool {
    /// Create a pool with `workers` threads and `queue` waiting jobs.
    pub fn new(workers: usize, queue: usize) -> Result<Self, ResolveError> {
        Self::with_lookup(workers, queue, Arc::new(system_lookup))
    }

    /// Create a pool over a substitute lookup function.
    ///
    /// This exists so that address changes, mixed answers and resolver failures
    /// can be exercised deterministically, and so an embedder can supply its own
    /// resolution policy. It performs no network activity of its own.
    pub fn with_lookup(
        workers: usize,
        queue_capacity: usize,
        lookup: Arc<LookupFn>,
    ) -> Result<Self, ResolveError> {
        let workers = workers.clamp(1, 64);
        let queue = Arc::new(Queue {
            jobs: Mutex::new(VecDeque::new()),
            ready: Condvar::new(),
            capacity: queue_capacity,
            in_flight: std::sync::atomic::AtomicUsize::new(0),
        });
        for index in 0..workers {
            let lookup = Arc::clone(&lookup);
            let queue = Arc::clone(&queue);
            std::thread::Builder::new()
                .name(format!("rc-network-dns-{index}"))
                .spawn(move || {
                    loop {
                        let job = {
                            let mut jobs = queue_lock(&queue);
                            loop {
                                if let Some(job) = jobs.pop_front() {
                                    break job;
                                }
                                jobs = queue
                                    .ready
                                    .wait(jobs)
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                            }
                        };
                        // A caller that gave up dropped its receiver; sending then
                        // fails harmlessly and this worker takes the next job.
                        let _ = job.reply.send(lookup(&job.host, job.port));
                        queue
                            .in_flight
                            .fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                    }
                })
                .map_err(|_| {
                    ResolveError::Failed("could not start a resolution worker".to_string())
                })?;
        }
        Ok(LookupPool { queue, workers })
    }

    /// A pool over a substitute lookup closure: the form fixtures and embedders use.
    pub fn scripted<F>(workers: usize, queue: usize, lookup: F) -> Result<Self, ResolveError>
    where
        F: Fn(&str, u16) -> Result<Vec<SocketAddr>, ResolveError> + Send + Sync + 'static,
    {
        Self::with_lookup(workers, queue, Arc::new(lookup))
    }

    /// Number of worker threads in this pool.
    pub fn workers(&self) -> usize {
        self.workers
    }
}

impl Resolver for LookupPool {
    fn start(&self, host: String, port: u16) -> Result<Lookup, ResolveError> {
        use std::sync::atomic::Ordering;
        // Bound queued *and* running lookups together, so a saturated pool says
        // so immediately instead of growing without limit.
        let limit = self.workers.saturating_add(self.queue.capacity);
        if self.queue.in_flight.fetch_add(1, Ordering::AcqRel) >= limit {
            self.queue.in_flight.fetch_sub(1, Ordering::AcqRel);
            return Err(ResolveError::Busy);
        }
        let (reply, receiver) = mpsc::sync_channel(1);
        let mut jobs = queue_lock(&self.queue);
        jobs.push_back(Job { host, port, reply });
        drop(jobs);
        self.queue.ready.notify_one();
        Ok(Lookup { receiver })
    }
}

/// The process-wide resolver used by the shared transport.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemResolver;

static POOL: OnceLock<Option<Arc<LookupPool>>> = OnceLock::new();

fn shared_pool() -> Option<&'static Arc<LookupPool>> {
    POOL.get_or_init(|| {
        // A failure to start a worker is reported as a typed resolver failure by
        // every caller instead of degrading to unbounded per-request threads.
        LookupPool::new(DEFAULT_WORKERS, DEFAULT_QUEUE)
            .ok()
            .map(Arc::new)
    })
    .as_ref()
}

impl Resolver for SystemResolver {
    fn start(&self, host: String, port: u16) -> Result<Lookup, ResolveError> {
        match shared_pool() {
            Some(pool) => pool.start(host, port),
            None => Err(ResolveError::Failed(
                "the shared resolver could not start a worker".to_string(),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use std::sync::atomic::{AtomicBool, Ordering};

    fn address(last: u8) -> SocketAddr {
        (Ipv4Addr::new(192, 0, 2, last), 80).into()
    }

    #[test]
    fn a_pool_answers_and_can_stop() {
        let pool = LookupPool::with_lookup(
            1,
            1,
            Arc::new(|host, port| {
                assert_eq!(host, "example.test");
                Ok(vec![SocketAddr::new(
                    IpAddr::V4(Ipv4Addr::new(192, 0, 2, 9)),
                    port,
                )])
            }),
        )
        .unwrap();
        assert_eq!(pool.workers(), 1);
        let lookup = pool.start("example.test".to_string(), 8080).unwrap();
        let addresses = lookup
            .wait(Instant::now() + Duration::from_secs(2), &|| false)
            .unwrap();
        assert_eq!(addresses, vec![address_with_port(9, 8080)]);
    }

    fn address_with_port(last: u8, port: u16) -> SocketAddr {
        (Ipv4Addr::new(192, 0, 2, last), port).into()
    }

    #[test]
    fn failures_are_typed_not_panics() {
        let pool = LookupPool::with_lookup(
            1,
            1,
            Arc::new(|_, _| Err(ResolveError::Failed("no such name".to_string()))),
        )
        .unwrap();
        let lookup = pool.start("missing.test".to_string(), 80).unwrap();
        assert_eq!(
            lookup.wait(Instant::now() + Duration::from_secs(2), &|| false),
            Err(ResolveError::Failed("no such name".to_string()))
        );
    }

    #[test]
    fn cancellation_and_deadlines_win_over_a_slow_answer() {
        let (release, released) = mpsc::channel::<()>();
        let released = Arc::new(std::sync::Mutex::new(released));
        let pool = LookupPool::with_lookup(
            1,
            4,
            Arc::new(move |_, _| {
                let released = released.lock().unwrap();
                let _ = released.recv_timeout(Duration::from_secs(5));
                Ok(vec![address(1)])
            }),
        )
        .unwrap();
        let release = Arc::new(std::sync::Mutex::new(release));

        let cancelled = AtomicBool::new(true);
        let lookup = pool.start("slow.test".to_string(), 80).unwrap();
        assert_eq!(
            lookup.wait(Instant::now() + Duration::from_secs(5), &|| {
                cancelled.load(Ordering::Acquire)
            }),
            Err(ResolveError::Cancelled)
        );

        let lookup = pool.start("slow.test".to_string(), 80).unwrap();
        let started = Instant::now();
        assert_eq!(
            lookup.wait(Instant::now() + Duration::from_millis(120), &|| false),
            Err(ResolveError::TimedOut)
        );
        assert!(started.elapsed() < Duration::from_secs(2));

        // Let the abandoned workers finish so the test does not leak them.
        for _ in 0..2 {
            let _ = release.lock().unwrap().send(());
        }
    }

    #[test]
    fn a_full_queue_reports_busy_instead_of_queueing_without_limit() {
        // One worker, no queue capacity: the first job occupies the worker and
        // the second cannot be accepted.
        let (release, released) = mpsc::channel::<()>();
        let released = Arc::new(std::sync::Mutex::new(released));
        let pool = Arc::new(
            LookupPool::with_lookup(
                1,
                0,
                Arc::new(move |_, _| {
                    let released = released.lock().unwrap();
                    let _ = released.recv_timeout(Duration::from_secs(5));
                    Ok(vec![address(2)])
                }),
            )
            .unwrap(),
        );
        let first = pool.start("one.test".to_string(), 80).unwrap();
        // Wait until the worker is definitely inside the lookup.
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(
            pool.start("two.test".to_string(), 80).unwrap_err(),
            ResolveError::Busy
        );
        drop(first);
        release.send(()).unwrap();
    }

    #[test]
    fn the_system_resolver_answers_for_loopback_names() {
        let resolver = SystemResolver;
        let lookup = resolver.start("localhost".to_string(), 9).unwrap();
        let addresses = lookup
            .wait(Instant::now() + Duration::from_secs(5), &|| false)
            .unwrap();
        assert!(
            addresses.iter().any(|address| address.ip().is_loopback()),
            "{addresses:?}"
        );
        let _ = Ipv6Addr::LOCALHOST;
    }

    #[test]
    fn codes_are_stable() {
        assert_eq!(ResolveError::Busy.code(), "dns.busy");
        assert_eq!(ResolveError::TimedOut.code(), "dns.timed_out");
        assert_eq!(ResolveError::Cancelled.code(), "dns.cancelled");
        assert_eq!(ResolveError::Failed(String::new()).code(), "dns.failed");
    }
}
