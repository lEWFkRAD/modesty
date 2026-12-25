//! Keeps a side service that stopped answering from holding up every turn.
//!
//! Turn setup asks two optional services for help before the first model request:
//! Hindsight for a reflex and the decision router for a fast path. Both have a time
//! limit, but a service that hangs would cost every turn that full limit. After one
//! timeout or connection failure the gate stops waiting: turns go on without the
//! service while a background request checks whether it is back.

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Pause after the first failure. It doubles with each failed check up to [`MAX_PAUSE`].
const FIRST_PAUSE: Duration = Duration::from_secs(2);
const MAX_PAUSE: Duration = Duration::from_secs(60);

/// The request got no HTTP answer in time: a timeout, a refused or a dropped connection.
/// An error status is an answer, because it does not hold up the turn.
#[derive(Debug)]
pub(crate) struct NoAnswer;

impl NoAnswer {
    /// True when `error` means that no complete answer arrived, as opposed to an answer
    /// that could not be parsed.
    pub(crate) fn caused(error: &reqwest::Error) -> bool {
        error.is_timeout() || !error.is_decode()
    }
}

/// Shared by all clones of a service client, so every session sees the same state.
#[derive(Clone)]
pub(crate) struct SideServiceGate {
    service: &'static str,
    first_pause: Duration,
    state: Arc<Mutex<GateState>>,
}

#[derive(Default)]
struct GateState {
    /// Failures in a row. Zero means turns wait for the service as usual.
    failures: u32,
    next_check: Option<Instant>,
    checking: bool,
}

enum Step {
    Wait,
    Check(CheckGuard),
    Skip,
}

/// Lets another check start once this one ends, also when its task is dropped.
struct CheckGuard(SideServiceGate);

impl Drop for CheckGuard {
    fn drop(&mut self) {
        self.0.state().checking = false;
    }
}

impl SideServiceGate {
    pub(crate) fn new(service: &'static str) -> Self {
        Self::with_first_pause(service, FIRST_PAUSE)
    }

    fn with_first_pause(service: &'static str, first_pause: Duration) -> Self {
        Self {
            service,
            first_pause,
            state: Arc::default(),
        }
    }

    /// Run `request` and wait for it while the service is healthy. After a failure,
    /// return `None` at once and let at most one background request at a time find out
    /// whether the service answers again. `request` must enforce its own time limit.
    pub(crate) async fn ask<T, R, F>(&self, request: R) -> Option<T>
    where
        T: Send + 'static,
        R: Fn() -> F + Send + Sync + 'static,
        F: Future<Output = Result<T, NoAnswer>> + Send + 'static,
    {
        match self.next_step() {
            Step::Wait => match request().await {
                Ok(answer) => {
                    self.note_answer();
                    Some(answer)
                }
                Err(NoAnswer) => {
                    // Check once more soon without waiting for the next turn, so that a
                    // single slow answer does not cost that turn its help.
                    if let Some(guard) = self.note_first_failure() {
                        let pause = self.first_pause;
                        tokio::spawn(async move {
                            tokio::time::sleep(pause).await;
                            guard.run(request()).await;
                        });
                    }
                    None
                }
            },
            Step::Check(guard) => {
                tokio::spawn(async move { guard.run(request()).await });
                None
            }
            Step::Skip => None,
        }
    }

    fn state(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn next_step(&self) -> Step {
        let mut state = self.state();
        if state.failures == 0 {
            return Step::Wait;
        }
        if state.checking || state.next_check.is_some_and(|at| Instant::now() < at) {
            return Step::Skip;
        }
        state.checking = true;
        Step::Check(CheckGuard(self.clone()))
    }

    fn note_answer(&self) {
        let mut state = self.state();
        if state.failures > 0 {
            tracing::info!(service = self.service, "side service answers again");
        }
        state.failures = 0;
        state.next_check = None;
    }

    /// Several turns can wait on the same hung service. Only the first one to give up
    /// changes the state, so one outage does not count as many failures.
    fn note_first_failure(&self) -> Option<CheckGuard> {
        let mut state = self.state();
        if state.failures > 0 {
            return None;
        }
        tracing::warn!(
            service = self.service,
            "side service did not answer in time; turns go on without it until it does"
        );
        state.failures = 1;
        state.next_check = Some(Instant::now() + self.first_pause);
        if state.checking {
            return None;
        }
        state.checking = true;
        Some(CheckGuard(self.clone()))
    }

    fn note_failed_check(&self) {
        let mut state = self.state();
        state.failures = state.failures.saturating_add(1);
        state.next_check = Some(Instant::now() + pause_after(self.first_pause, state.failures));
    }
}

impl CheckGuard {
    async fn run<T>(self, request: impl Future<Output = Result<T, NoAnswer>>) {
        match request.await {
            Ok(_) => self.0.note_answer(),
            Err(NoAnswer) => self.0.note_failed_check(),
        }
    }
}

fn pause_after(first: Duration, failures: u32) -> Duration {
    first
        .saturating_mul(2u32.saturating_pow(failures.saturating_sub(1)))
        .min(MAX_PAUSE)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[derive(Clone, Default)]
    struct FakeService {
        up: Arc<AtomicBool>,
        requests: Arc<AtomicUsize>,
    }

    impl FakeService {
        async fn ask(&self, gate: &SideServiceGate) -> Option<&'static str> {
            let fake = self.clone();
            gate.ask(move || {
                let fake = fake.clone();
                async move {
                    fake.requests.fetch_add(1, Ordering::SeqCst);
                    if fake.up.load(Ordering::SeqCst) {
                        Ok("help")
                    } else {
                        Err(NoAnswer)
                    }
                }
            })
            .await
        }

        fn requests(&self) -> usize {
            self.requests.load(Ordering::SeqCst)
        }
    }

    async fn until(what: &str, done: impl Fn() -> bool) {
        for _ in 0..500 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    #[tokio::test]
    async fn healthy_service_is_asked_every_time() {
        let gate = SideServiceGate::new("test");
        let fake = FakeService::default();
        fake.up.store(true, Ordering::SeqCst);
        for n in 1..=5 {
            assert_eq!(fake.ask(&gate).await, Some("help"));
            assert_eq!(fake.requests(), n);
        }
    }

    #[tokio::test]
    async fn failed_service_is_skipped_during_the_pause() {
        let gate = SideServiceGate::with_first_pause("test", Duration::from_secs(30));
        let fake = FakeService::default();
        for _ in 0..5 {
            assert_eq!(fake.ask(&gate).await, None);
        }
        assert_eq!(fake.requests(), 1);
    }

    #[tokio::test]
    async fn one_missed_answer_is_checked_again_without_another_turn() {
        let gate = SideServiceGate::with_first_pause("test", Duration::from_millis(20));
        let fake = FakeService::default();
        assert_eq!(fake.ask(&gate).await, None);
        fake.up.store(true, Ordering::SeqCst);
        until("the follow-up check", || gate.state().failures == 0).await;
        assert_eq!(fake.requests(), 2);
        assert_eq!(fake.ask(&gate).await, Some("help"));
    }

    #[tokio::test]
    async fn a_check_does_not_hold_up_the_turn_and_only_one_runs() {
        let gate = SideServiceGate::with_first_pause("test", Duration::ZERO);
        {
            let mut state = gate.state();
            state.failures = 1;
        }
        let started = Arc::new(AtomicUsize::new(0));
        for _ in 0..3 {
            let started_in_request = Arc::clone(&started);
            let answer: Option<()> = gate
                .ask(move || {
                    started_in_request.fetch_add(1, Ordering::SeqCst);
                    std::future::pending()
                })
                .await;
            assert!(answer.is_none());
        }
        until("the check to start", || started.load(Ordering::SeqCst) == 1).await;
        assert!(gate.state().checking);
    }

    #[tokio::test]
    async fn turns_giving_up_together_count_as_one_failure() {
        let gate = SideServiceGate::with_first_pause("test", Duration::from_secs(30));
        let fake = FakeService::default();
        let slow = || {
            let fake = fake.clone();
            gate.ask(move || {
                let fake = fake.clone();
                async move {
                    fake.requests.fetch_add(1, Ordering::SeqCst);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Err::<(), _>(NoAnswer)
                }
            })
        };
        tokio::join!(slow(), slow(), slow());
        assert_eq!(fake.requests(), 3);
        assert_eq!(gate.state().failures, 1);
    }

    #[test]
    fn pause_grows_and_stops_at_the_limit() {
        let pauses: Vec<u64> = (1..=7)
            .map(|n| pause_after(FIRST_PAUSE, n).as_secs())
            .collect();
        assert_eq!(pauses, [2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(pause_after(FIRST_PAUSE, u32::MAX), MAX_PAUSE);
    }
}
