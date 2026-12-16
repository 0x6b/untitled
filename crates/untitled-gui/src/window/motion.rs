use super::*;
pub(super) enum MotionOrigin {
    Scroll { row: usize, clipped: f32 },
    Caret { pos: Point<Pixels>, horizontal_row: Option<usize> },
}

pub(super) struct Motion {
    pub(super) version: TextVersion,
    pub(super) start: Instant,
    pub(super) from: MotionOrigin,
}

impl Motion {
    pub(super) fn caret(
        pos: Point<Pixels>,
        version: TextVersion,
        horizontal_row: Option<usize>,
    ) -> Self {
        Self {
            version,
            start: Instant::now(),
            from: MotionOrigin::Caret { pos, horizontal_row },
        }
    }
}

impl MotionOrigin {
    pub(super) fn caret_frame(
        &self,
        target: Point<Pixels>,
        row: usize,
        remaining: f32,
    ) -> Option<Point<Pixels>> {
        let Self::Caret { pos, horizontal_row } = self else { return None };
        // Even a vertical slide would briefly put the caret at the start of the old row.
        if *pos == target || horizontal_row.is_some_and(|old| old != row) {
            return None;
        }
        Some(target + (*pos - target) * remaining)
    }

    pub(super) fn remaining(&self, elapsed: Duration) -> f32 {
        let ms = elapsed.as_secs_f32() * 1000.;
        match self {
            // VS Code starts 10 ms into a 135 ms ease-out, leaving 125 ms to run.
            Self::Scroll { .. } => ((125. - ms).max(0.) / 135.).powi(3),
            Self::Caret { .. } => {
                // CSS ease: cubic-bezier(0.25, 0.1, 0.25, 1). Solve x(t) for
                // elapsed time with Newton's method, then return 1 - y(t).
                let time = (ms / 80.).min(1.);
                let mut t = time;
                for _ in 0..5 {
                    let x = t * (0.75 + t * (t - 0.75));
                    let slope = 0.75 + t * (3. * t - 1.5);
                    t -= (x - time) / slope;
                }
                (1. - t).powi(2) * (1. + 1.7 * t)
            }
        }
    }
}

#[core::prelude::v1::test]
fn horizontal_motion_skips_the_sweep_only_across_display_rows() {
    let pos = point(px(310.), px(10.));
    let right = MotionOrigin::Caret { pos, horizontal_row: Some(3) };
    let start = point(px(20.), px(30.));
    assert_eq!(right.caret_frame(start, 4, 1.), None);
    assert_eq!(right.caret_frame(start, 4, 0.5), None);
    let left = MotionOrigin::Caret { pos: start, horizontal_row: Some(4) };
    assert_eq!(left.caret_frame(pos, 3, 0.5), None);
    assert_eq!(right.caret_frame(point(px(20.), pos.y), 4, 0.5), None);
    let next = point(px(30.), px(30.));
    assert_eq!(left.caret_frame(next, 4, 0.5), Some(point(px(25.), px(30.))));
    let down = MotionOrigin::Caret { pos, horizontal_row: None };
    assert_eq!(down.caret_frame(start, 4, 0.5), Some(point(px(165.), px(20.))));
}

#[core::prelude::v1::test]
fn caret_and_wheel_follow_vscode_timing() {
    let caret = MotionOrigin::Caret { pos: Point::default(), horizontal_row: None };
    let wheel = MotionOrigin::Scroll { row: 0, clipped: 0. };
    assert_eq!(caret.remaining(Duration::ZERO), 1.);
    // The midpoint of the Bézier curve is (0.3125, 0.5375).
    assert!((caret.remaining(Duration::from_millis(25)) - 0.4625).abs() < 0.00001);
    assert_eq!(caret.remaining(Duration::from_millis(80)), 0.);
    assert!((wheel.remaining(Duration::ZERO) - 0.793832).abs() < 0.00001);
    assert!((wheel.remaining(Duration::from_millis(50)) - 0.171468).abs() < 0.00001);
    assert_eq!(wheel.remaining(Duration::from_millis(125)), 0.);
}

pub(super) fn wheel_steps(delta: ScrollDelta, line_height: f32) -> f32 {
    match delta {
        ScrollDelta::Lines(d) => d.y.clamp(-1., 1.),
        ScrollDelta::Pixels(d) => f32::from(d.y) / line_height,
    }
}
