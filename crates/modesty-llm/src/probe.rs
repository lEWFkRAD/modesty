//! One shared probe for a service whose state many callers ask about.
//!
//! A service that accepts connections and never answers costs every caller the full request
//! timeout. Here callers share one request that runs in the background, and choose between
//! waiting for it ([`SharedProbe::fresh`]) and taking what is known after a short wait
//! ([`SharedProbe::latest`]).

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

/// How long an answer may stand in for a newer one that has not arrived. After this the
/// service counts as unknown. It has to cover one polling gap (3.5 s) plus the answer time of
/// a slow service, or that service would be reported as down while it works.
const TRUST_FOR: Duration = Duration::from_secs(10);
/// Wait for a new probe when a trusted answer can be given instead. A healthy service answers
/// within this, so its callers still get a live answer.
const SHORT_WAIT: Duration = Duration::from_millis(250);
/// Wait for a new probe when nothing is known.
const UNKNOWN_WAIT: Duration = Duration::from_secs(2);
/// `latest` stops relying on a probe that has been silent this long and sends another, so a
/// service that comes back is not hidden behind a request that was lost.
const RESEND_AFTER: Duration = Duration::from_secs(5);
/// `fresh` only shares a probe that started this recently, because an older one may have been
/// sent while the service was still down.
const SHARE_WITHIN: Duration = Duration::from_millis(1500);

struct Flight {
    started: Instant,
    /// Until when `latest` waits for this probe. Counted from its start, so callers that
    /// arrive later do not add up waits.
    wait_until: Instant,
    /// Closes when the probe has ended, whether or not it stored an answer.
    done: watch::Receiver<()>,
}

struct State<T> {
    last: Option<(Instant, T)>,
    flight: Option<Flight>,
    /// Number of the newest probe that was started.
    started: u64,
    /// Answers from probes up to this number are outdated and are dropped.
    settled: u64,
}

pub struct SharedProbe<T> {
    fresh_for: Duration,
    state: Arc<Mutex<State<T>>>,
}

impl<T> Clone for SharedProbe<T> {
    fn clone(&self) -> Self {
        Self {
            fresh_for: self.fresh_for,
            state: Arc::clone(&self.state),
        }
    }
}

enum Begin<T> {
    Known(T),
    Wait(Instant, watch::Receiver<()>),
}

impl<T: Clone + Send + 'static> SharedProbe<T> {
    /// `fresh_for`: how long an answer is reused without asking the service again.
    pub fn new(fresh_for: Duration) -> Self {
        Self {
            fresh_for,
            state: Arc::new(Mutex::new(State {
                last: None,
                flight: None,
                started: 0,
                settled: 0,
            })),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State<T>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The last answer and its age, however old, without asking the service.
    pub fn cached(&self) -> Option<(Duration, T)> {
        let state = self.lock();
        state.last.as_ref().map(|(at, v)| (at.elapsed(), v.clone()))
    }

    /// Forget the last answer and ignore the answers of probes that are still running.
    pub fn invalidate(&self) {
        let mut state = self.lock();
        state.last = None;
        state.flight = None;
        state.settled = state.started;
    }

    /// A live answer: waits until the probe ends. `None` only when it ended without one.
    pub async fn fresh<F, Fut>(&self, probe: F) -> Option<T>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = T> + Send + 'static,
    {
        // The second round is for an answer that `invalidate` dropped meanwhile.
        for _ in 0..2 {
            match self.begin(SHARE_WITHIN, &probe) {
                Begin::Known(value) => return Some(value),
                Begin::Wait(_, mut done) => while done.changed().await.is_ok() {},
            }
            if let Some((_, value)) = self.cached() {
                return Some(value);
            }
        }
        None
    }

    /// What is known after a short wait, while the probe goes on in the background. `None`
    /// when no answer arrived recently enough to be passed on.
    pub async fn latest<F, Fut>(&self, probe: F) -> Option<T>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = T> + Send + 'static,
    {
        for _ in 0..2 {
            let ended = match self.begin(RESEND_AFTER, &probe) {
                Begin::Known(value) => return Some(value),
                Begin::Wait(until, mut done) => {
                    tokio::time::timeout_at(until, async { while done.changed().await.is_ok() {} })
                        .await
                        .is_ok()
                }
            };
            let trusted = self.cached().filter(|(age, _)| *age < TRUST_FOR);
            if trusted.is_some() || !ended {
                return trusted.map(|(_, value)| value);
            }
        }
        None
    }

    /// Return a fresh answer, or the running probe, or start one if none is running that is
    /// younger than `share_within`.
    fn begin<F, Fut>(&self, share_within: Duration, probe: &F) -> Begin<T>
    where
        F: Fn() -> Fut,
        Fut: Future<Output = T> + Send + 'static,
    {
        let mut state = self.lock();
        let mut trusted = false;
        if let Some((at, value)) = &state.last {
            if at.elapsed() < self.fresh_for {
                return Begin::Known(value.clone());
            }
            trusted = at.elapsed() < TRUST_FOR;
        }
        // A closed channel means that the probe has ended.
        let running = state
            .flight
            .as_ref()
            .filter(|flight| flight.done.has_changed().is_ok());
        if let Some(flight) = running {
            if flight.started.elapsed() < share_within {
                return Begin::Wait(flight.wait_until, flight.done.clone());
            }
        }

        // Someone already waited for the silent probe that this one replaces.
        let wait = if trusted || running.is_some() {
            SHORT_WAIT
        } else {
            UNKNOWN_WAIT
        };
        let now = Instant::now();
        let (done_tx, done) = watch::channel(());
        state.started += 1;
        let number = state.started;
        state.flight = Some(Flight {
            started: now,
            wait_until: now + wait,
            done: done.clone(),
        });
        drop(state);

        let shared = self.clone();
        let answer = probe();
        tokio::spawn(async move {
            let value = answer.await;
            let mut state = shared.lock();
            if number > state.settled {
                state.settled = number;
                state.last = Some((Instant::now(), value));
            }
            drop(state);
            drop(done_tx);
        });
        Begin::Wait(now + wait, done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

    /// A service that answers "up" after `delay_ms`, and counts how often it is asked.
    #[derive(Default)]
    struct Service {
        delay_ms: AtomicU64,
        asked: AtomicUsize,
    }

    impl Service {
        fn set_delay(&self, delay: Duration) {
            self.delay_ms
                .store(delay.as_millis() as u64, Ordering::SeqCst);
        }

        /// One request with the 10 s limit of the engine's status call. `false` is "down".
        fn ask(self: &Arc<Self>) -> impl Future<Output = bool> + Send + 'static {
            self.asked.fetch_add(1, Ordering::SeqCst);
            let delay = Duration::from_millis(self.delay_ms.load(Ordering::SeqCst));
            async move {
                tokio::time::timeout(Duration::from_secs(10), tokio::time::sleep(delay))
                    .await
                    .is_ok()
            }
        }
    }

    const HUNG: Duration = Duration::from_secs(3600);
    const TTL: Duration = Duration::from_millis(1500);

    async fn timed<T>(f: impl Future<Output = T>) -> (Duration, T) {
        let start = Instant::now();
        let out = f.await;
        (start.elapsed(), out)
    }

    #[tokio::test(start_paused = true)]
    async fn many_callers_share_one_request_and_one_short_wait() {
        let probe = SharedProbe::new(TTL);
        let service = Arc::new(Service::default());
        service.set_delay(HUNG);
        let calls = (0..10).map(|_| timed(probe.latest(|| service.ask())));
        for (took, answer) in futures_util::future::join_all(calls).await {
            assert_eq!(answer, None);
            assert!(took <= UNKNOWN_WAIT + SHORT_WAIT, "waited {took:?}");
        }
        assert_eq!(service.asked.load(Ordering::SeqCst), 1);
        let (took, _) = timed(probe.latest(|| service.ask())).await;
        assert!(took < SHORT_WAIT, "a later caller waited {took:?} again");
    }

    #[tokio::test(start_paused = true)]
    async fn a_service_that_stops_answering_is_not_reported_up_for_long() {
        let probe = SharedProbe::new(TTL);
        let service = Arc::new(Service::default());
        assert_eq!(probe.latest(|| service.ask()).await, Some(true));
        service.set_delay(HUNG);
        let died = Instant::now();
        while probe.latest(|| service.ask()).await == Some(true) {
            assert!(died.elapsed() < TRUST_FOR + Duration::from_secs(1));
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        // It stays down, and no call waits long, over several rounds of failed probes.
        for _ in 0..60 {
            let (took, answer) = timed(probe.latest(|| service.ask())).await;
            assert_ne!(answer, Some(true));
            assert!(took <= SHORT_WAIT + Duration::from_millis(5), "{took:?}");
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_answer_is_not_passed_on_after_a_quiet_time() {
        let probe = SharedProbe::new(TTL);
        let service = Arc::new(Service::default());
        assert_eq!(probe.latest(|| service.ask()).await, Some(true));
        service.set_delay(HUNG);
        tokio::time::sleep(Duration::from_secs(60)).await;
        let (took, answer) = timed(probe.latest(|| service.ask())).await;
        assert_eq!(answer, None);
        assert!(took <= UNKNOWN_WAIT + Duration::from_millis(5), "{took:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_service_that_comes_back_is_seen_although_a_request_was_lost() {
        let probe = SharedProbe::new(TTL);
        let service = Arc::new(Service::default());
        service.set_delay(HUNG);
        assert_eq!(probe.latest(|| service.ask()).await, None);
        service.set_delay(Duration::ZERO);
        let back = Instant::now();
        while probe.latest(|| service.ask()).await != Some(true) {
            assert!(back.elapsed() < RESEND_AFTER + Duration::from_secs(1));
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        // The lost request fails later and must not overrule the newer answer.
        for _ in 0..30 {
            assert_eq!(probe.latest(|| service.ask()).await, Some(true));
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_service_stays_up_once_it_has_answered() {
        for delay in [1500, 4000] {
            let probe = SharedProbe::new(TTL);
            let service = Arc::new(Service::default());
            service.set_delay(Duration::from_millis(delay));
            assert_eq!(probe.fresh(|| service.ask()).await, Some(true));
            for _ in 0..40 {
                tokio::time::sleep(Duration::from_millis(3500)).await;
                let (took, answer) = timed(probe.latest(|| service.ask())).await;
                assert_eq!(answer, Some(true), "delay {delay} ms");
                assert!(took <= SHORT_WAIT + Duration::from_millis(5), "{took:?}");
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn fresh_waits_for_a_live_answer() {
        let probe = SharedProbe::new(TTL);
        let service = Arc::new(Service::default());
        service.set_delay(Duration::from_secs(4));
        let (took, answer) = timed(probe.fresh(|| service.ask())).await;
        assert_eq!(answer, Some(true));
        assert!(took >= Duration::from_secs(4), "{took:?}");
        service.set_delay(HUNG);
        tokio::time::sleep(TTL).await;
        assert_eq!(probe.fresh(|| service.ask()).await, Some(false));
    }

    #[tokio::test(start_paused = true)]
    async fn fresh_does_not_rely_on_a_request_from_before_the_recovery() {
        let probe = SharedProbe::new(TTL);
        let service = Arc::new(Service::default());
        service.set_delay(HUNG);
        assert_eq!(probe.latest(|| service.ask()).await, None);
        service.set_delay(Duration::ZERO);
        assert_eq!(probe.fresh(|| service.ask()).await, Some(true));
    }

    #[tokio::test(start_paused = true)]
    async fn invalidate_drops_the_answer_of_a_running_probe() {
        let probe = SharedProbe::new(TTL);
        assert_eq!(
            probe
                .latest(|| async {
                    tokio::time::sleep(Duration::from_secs(3)).await;
                    "old engine"
                })
                .await,
            None
        );
        probe.invalidate();
        assert_eq!(
            probe.latest(|| async { "new engine" }).await,
            Some("new engine")
        );
        tokio::time::sleep(Duration::from_secs(4)).await;
        assert_eq!(probe.cached().map(|(_, v)| v), Some("new engine"));
    }

    #[tokio::test]
    async fn a_probe_that_panics_does_not_block_the_next_one() {
        let probe = SharedProbe::new(TTL);
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let ask = || {
            let fail = Arc::clone(&fail);
            async move {
                assert!(!fail.load(Ordering::SeqCst), "expected test panic");
                true
            }
        };
        assert_eq!(probe.latest(ask).await, None);
        fail.store(false, Ordering::SeqCst);
        assert_eq!(probe.latest(ask).await, Some(true));
    }
}
