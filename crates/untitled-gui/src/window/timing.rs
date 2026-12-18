use std::time::Duration;

pub fn scroll_remaining(elapsed: Duration) -> f32 {
    // VS Code starts 10 ms into a 135 ms ease-out, leaving 125 ms to run.
    let ms = elapsed.as_secs_f32() * 1000.;
    ((125. - ms).max(0.) / 135.).powi(3)
}

pub fn caret_remaining(elapsed: Duration) -> f32 {
    // CSS ease: cubic-bezier(0.25, 0.1, 0.25, 1). Solve x(t) for
    // elapsed time with Newton's method, then return 1 - y(t).
    let time = (elapsed.as_secs_f32() * 1000. / 80.).min(1.);
    let mut t = time;
    for _ in 0..5 {
        let x = t * (0.75 + t * (t - 0.75));
        let slope = 0.75 + t * (3. * t - 1.5);
        t -= (x - time) / slope;
    }
    (1. - t).powi(2) * (1. + 1.7 * t)
}
