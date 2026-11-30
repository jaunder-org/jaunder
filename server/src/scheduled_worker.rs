//! The loop behind every scheduled server worker: one task per worker, at most
//! one run at a time, drained on shutdown (`docs/adr/drafts/scheduled-worker-loop.md`).

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use host::error::{self, ErrorClass, ErrorKind, SwallowedSource};
use tokio::{
    task::JoinHandle,
    time::{self, Instant},
};
use tokio_util::sync::CancellationToken;

/// When a worker runs.
pub(crate) trait Timing: Send + 'static {
    /// Waits for the next run, counted from now: times that passed while a run
    /// was going are skipped. `false` means there is no further run.
    fn due(&mut self) -> impl Future<Output = bool> + Send;
}

/// A fixed grid of times on the monotonic clock. Tokio's own interval is not
/// used because it makes up for missed times with one run at once.
pub(crate) struct Every {
    next: Instant,
    period: Duration,
    fired: bool,
}

impl Timing for Every {
    async fn due(&mut self) -> bool {
        if self.fired {
            let now = Instant::now();
            while self.next <= now {
                self.next += self.period;
            }
        }
        time::sleep_until(self.next).await;
        self.fired = true;
        true
    }
}

/// Runs at `first` and every `period`, which must be non-zero, after it.
pub(crate) fn every(first: Instant, period: Duration) -> Every {
    Every {
        next: first,
        period,
        fired: false,
    }
}

/// Owns one worker's task. Dropping it stops the worker without waiting.
pub(crate) struct ScheduledWorkerGuard {
    stop: CancellationToken,
    task: JoinHandle<()>,
    context: &'static str,
}

impl ScheduledWorkerGuard {
    /// Runs `work` whenever `timing` is due, until stopped. A panicking run is
    /// reported under `context` and does not end the worker.
    pub(crate) fn spawn<T, W, F>(context: &'static str, mut timing: T, work: W) -> Self
    where
        T: Timing,
        W: Fn() -> F + Send + Sync + 'static,
        F: Future<Output = ()> + Send + 'static,
    {
        let stop = CancellationToken::new();
        let stopped = stop.clone();
        let work = Arc::new(work);
        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    () = stopped.cancelled() => break,
                    due = timing.due() => if !due { break },
                }
                // Outside the select: an admitted run finishes before stop is
                // observed. Its own task contains a panic.
                let work = Arc::clone(&work);
                report_panic(context, tokio::spawn(async move { work().await })).await;
            }
        });
        Self {
            stop,
            task,
            context,
        }
    }

    /// Admits no further run.
    pub(crate) fn stop(&self) {
        self.stop.cancel();
    }

    /// Stops the worker and waits for a run in progress.
    pub(crate) async fn shutdown(mut self) {
        self.stop();
        report_panic(self.context, &mut self.task).await;
    }
}

impl Drop for ScheduledWorkerGuard {
    fn drop(&mut self) {
        // Drop cannot await a run in progress, but on an error path it must
        // keep the detached task from starting another.
        self.stop();
    }
}

/// Awaits a task that nothing aborts, so its only failure is a panic. The panic
/// text is arbitrary, so it is not exported.
async fn report_panic(
    context: &'static str,
    task: impl Future<Output = Result<(), tokio::task::JoinError>>,
) {
    if task.await.is_err() {
        error::report_swallowed(
            ErrorKind::Internal,
            ErrorClass::Bug,
            context,
            SwallowedSource::Redacted,
        );
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    };

    use tokio::sync::Notify;

    use super::*;
    use crate::test_support::{trace_capture, trace_text};

    const PERIOD: Duration = Duration::from_secs(10);

    /// A worker recording when each run starts, in seconds from now.
    fn recording(
        first: Duration,
        run_for: Duration,
    ) -> (ScheduledWorkerGuard, Arc<Mutex<Vec<u64>>>) {
        let start = Instant::now();
        let runs = Arc::new(Mutex::new(Vec::new()));
        let recorded = Arc::clone(&runs);
        let guard = ScheduledWorkerGuard::spawn(
            "server.test.run",
            every(start + first, PERIOD),
            move || {
                recorded.lock().unwrap().push(start.elapsed().as_secs());
                time::sleep(run_for)
            },
        );
        (guard, runs)
    }

    #[tokio::test(start_paused = true)]
    async fn runs_at_the_first_time_and_every_period_after_it() {
        let (guard, runs) = recording(PERIOD, Duration::ZERO);
        time::sleep(Duration::from_secs(35)).await;
        guard.shutdown().await;
        assert_eq!(*runs.lock().unwrap(), [10, 20, 30]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_long_run_skips_the_times_it_covers() {
        let (guard, runs) = recording(Duration::ZERO, Duration::from_secs(25));
        time::sleep(Duration::from_secs(65)).await;
        guard.shutdown().await;
        assert_eq!(*runs.lock().unwrap(), [0, 30, 60]);
    }

    #[tokio::test(start_paused = true)]
    async fn stop_wins_over_a_time_already_due() {
        // Repeated, because without the bias a tie would go either way.
        for _ in 0..64 {
            let (guard, runs) = recording(Duration::ZERO, Duration::ZERO);
            guard.stop();
            time::sleep(PERIOD * 3).await;
            guard.shutdown().await;
            assert!(runs.lock().unwrap().is_empty());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn dropping_the_guard_stops_the_worker() {
        let (guard, runs) = recording(PERIOD, Duration::ZERO);
        drop(guard);
        time::sleep(PERIOD * 3).await;
        assert!(runs.lock().unwrap().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_of_an_idle_worker_does_not_wait_for_its_next_time() {
        let (guard, _runs) = recording(PERIOD, Duration::ZERO);
        // Let the worker begin its wait.
        time::sleep(Duration::from_secs(1)).await;
        let before = Instant::now();
        guard.shutdown().await;
        assert!(before.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn shutdown_waits_for_the_run_in_progress_and_admits_no_other() {
        let started = Arc::new(Notify::new());
        let release = Arc::new(Notify::new());
        let finished = Arc::new(AtomicUsize::new(0));
        let guard =
            ScheduledWorkerGuard::spawn("server.test.run", every(Instant::now(), PERIOD), {
                let (started, release) = (Arc::clone(&started), Arc::clone(&release));
                let finished = Arc::clone(&finished);
                move || {
                    let (started, release) = (Arc::clone(&started), Arc::clone(&release));
                    let finished = Arc::clone(&finished);
                    async move {
                        started.notify_one();
                        release.notified().await;
                        finished.fetch_add(1, Ordering::SeqCst);
                    }
                }
            });
        started.notified().await;

        let mut shutdown = tokio::spawn(guard.shutdown());
        assert!(time::timeout(PERIOD * 3, &mut shutdown).await.is_err());
        release.notify_one();
        shutdown.await.expect("shutdown");
        assert_eq!(finished.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_panicking_run_is_reported_without_its_text_and_later_runs_happen() {
        let (trace, output) = trace_capture();
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        let guard = ScheduledWorkerGuard::spawn(
            "server.test.run",
            every(Instant::now(), PERIOD),
            move || {
                let run = counted.fetch_add(1, Ordering::SeqCst);
                async move { assert!(run > 0, "secret panic text") }
            },
        );
        time::sleep(PERIOD * 2 + PERIOD / 2).await;
        guard.shutdown().await;
        drop(trace);

        assert_eq!(runs.load(Ordering::SeqCst), 3);
        let trace = trace_text(&output);
        assert_eq!(
            trace
                .matches(r#""error.context":"server.test.run""#)
                .count(),
            1,
            "{trace}"
        );
        assert!(!trace.contains("secret"), "{trace}");
    }

    struct Never;

    impl Timing for Never {
        async fn due(&mut self) -> bool {
            false
        }
    }

    struct Panics;

    impl Timing for Panics {
        async fn due(&mut self) -> bool {
            panic!("secret timing text")
        }
    }

    #[tokio::test]
    async fn a_worker_with_no_further_run_stays_idle_until_shutdown() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&runs);
        let guard = ScheduledWorkerGuard::spawn("server.test.run", Never, move || {
            counted.fetch_add(1, Ordering::SeqCst);
            std::future::ready(())
        });
        tokio::task::yield_now().await;
        guard.shutdown().await;
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn a_panic_in_the_loop_is_reported_at_shutdown() {
        let (trace, output) = trace_capture();
        let guard =
            ScheduledWorkerGuard::spawn("server.test.run", Panics, || std::future::ready(()));
        tokio::task::yield_now().await;
        guard.shutdown().await;
        drop(trace);
        let trace = trace_text(&output);
        assert!(trace.contains("server.test.run"), "{trace}");
        assert!(!trace.contains("secret"), "{trace}");
    }
}
