use rune::{El, row, text};
use rune_kit::{Kit, ProgressCircle};

pub(super) struct Meter {
    pub fraction: Option<f32>,
    pub btw: bool,
}

impl Meter {
    fn handoff(&self) -> bool {
        !self.btw && self.fraction.is_some_and(|f| f >= 0.8)
    }

    pub fn width(&self, kit: &Kit) -> f32 {
        kit.text_size(if self.handoff() { 96. } else { 24. })
    }

    pub fn view(&self, kit: &Kit) -> El {
        let (label, indicator) = match self.fraction {
            Some(fraction) => {
                let percent = if fraction < 0.01 {
                    "<1%".into()
                } else {
                    format!("≈{:.0}%", fraction * 100.)
                };
                let label = format!("Last response: {percent} of context");
                let ring = ProgressCircle::new(fraction)
                    .value_text(&label)
                    .color(kit.c.border_focus)
                    .build(kit);
                (label, ring)
            }
            None => (
                "Last response: usage unavailable".into(),
                text("?").font(kit.ty.ui).color(kit.c.text_muted),
            ),
        };
        let mut meter = row()
            .key("chat-usage")
            .label(&label)
            .focusable(true)
            .help(label)
            .w(self.width(kit))
            .justify_center()
            .items_center()
            .gap(6.)
            .h(kit.text_size(24.))
            .radius(4.);
        if self.handoff() {
            meter = meter.child(text("/handoff").font(kit.ty.ui).color(kit.c.text_base));
        }
        meter.child(indicator)
    }
}
