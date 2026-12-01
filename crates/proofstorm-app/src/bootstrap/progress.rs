//! Waits that give up only when nothing moves (PS-69). A slow install that
//! keeps advancing never fails; one that stops is reported after `window`
//! with what it was waiting for. Kubernetes uses the same idea for a
//! Deployment's progressDeadlineSeconds.
use std::time::{Duration, Instant};

/// How far a wait has come. Only a new best position restarts the clock, so a
/// pod that crashes and restarts, or a count that bounces, is not progress.
pub(crate) struct Progress<T> {
    best: Option<T>,
    since: Instant,
    window: Duration,
}

impl<T: PartialOrd> Progress<T> {
    pub(crate) fn new(window: Duration) -> Self {
        Self {
            best: None,
            since: Instant::now(),
            window,
        }
    }

    /// Record this poll's position.
    pub(crate) fn observe(&mut self, now: Instant, position: T) {
        if self.best.as_ref().is_none_or(|best| position > *best) {
            self.best = Some(position);
            self.since = now;
        }
    }

    /// True once nothing has advanced for the whole window.
    pub(crate) fn stalled(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.since) >= self.window
    }

    pub(crate) fn window(&self) -> Duration {
        self.window
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cmp::Reverse;

    #[test]
    fn steady_progress_never_stalls_and_silence_stalls_after_the_window() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut ready = Progress::new(Duration::from_secs(60));
        // 57 services becoming ready one every 50 s: slow, but always moving.
        for (count, seconds) in (0..57).zip((0..).step_by(50)) {
            ready.observe(at(seconds), count);
            assert!(!ready.stalled(at(seconds + 59)));
        }
        // Then nothing changes for a full window.
        assert!(ready.stalled(at(56 * 50 + 60)));
    }

    #[test]
    fn going_backwards_is_not_progress() {
        let start = Instant::now();
        let at = |seconds| start + Duration::from_secs(seconds);
        let mut controller = Progress::new(Duration::from_secs(60));
        controller.observe(at(0), 4); // running
        controller.observe(at(30), 2); // crashed back to scheduled
        controller.observe(at(50), 4); // running again, no further
        assert!(
            controller.stalled(at(60)),
            "a crash loop must not reset the clock"
        );
        // Counting down works the same way through Reverse.
        let mut stopping = Progress::new(Duration::from_secs(60));
        stopping.observe(at(0), Reverse(10));
        stopping.observe(at(55), Reverse(3));
        assert!(!stopping.stalled(at(100)));
        assert!(stopping.stalled(at(115)));
    }
}
