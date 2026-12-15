use std::time::{Duration, Instant};

/// The first edit sets the deadline. Taking it before preparing the snapshot
/// lets edits during the write request another checkpoint.
#[derive(Default)]
pub struct CheckpointSchedule(Option<Instant>);

impl CheckpointSchedule {
    pub const INTERVAL: Duration = Duration::from_millis(500);

    pub fn schedule(&mut self, now: Instant) {
        self.0.get_or_insert_with(|| now + Self::INTERVAL);
    }

    pub fn delay(&self, now: Instant) -> Option<Duration> {
        self.0.map(|due| due.saturating_duration_since(now))
    }

    pub fn is_pending(&self) -> bool {
        self.0.is_some()
    }

    pub fn take_due(&mut self, now: Instant) -> bool {
        self.0.take_if(|due| *due <= now).is_some()
    }

    pub fn clear(&mut self) {
        self.0 = None;
    }
}

#[test]
fn continuous_edits_do_not_defer_a_snapshot_or_lose_the_next_one() {
    let mut schedule = CheckpointSchedule::default();
    let start = Instant::now();
    let at = |ms| start + Duration::from_millis(ms);
    schedule.schedule(start);
    schedule.schedule(at(499));
    assert_eq!(schedule.delay(at(499)), Some(Duration::from_millis(1)));
    assert!(!schedule.take_due(at(499)));
    assert!(schedule.take_due(at(500)));
    assert!(!schedule.is_pending());
    assert!(!schedule.take_due(at(500)));
    schedule.schedule(at(510));
    assert!(schedule.is_pending());
    assert_eq!(schedule.delay(at(1200)), Some(Duration::ZERO));
    assert!(schedule.take_due(at(1200)));
    schedule.schedule(at(1210));
    schedule.clear();
    assert_eq!(schedule.delay(at(2000)), None);
}
