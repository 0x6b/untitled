use std::{sync::Arc, thread::spawn};

use async_channel::{Sender, bounded};
use rune::{AppHandle, El, row, text};
use rune_kit::{Kit, ProgressCircle};
use untitled_assistant::{
    definitions::Turn,
    ed::{GitRequest, Message, chat_usage},
};

use crate::Workspace;

struct Input {
    messages: Vec<Message>,
    draft: String,
    selected: bool,
    turn: Option<Turn>,
    btw: bool,
}

pub(super) struct Meter {
    queue: Sender<Arc<Input>>,
    current: Option<Arc<Input>>,
    reading: Reading,
}

enum Reading {
    Pending,
    Unavailable,
    Estimate(f32),
}

impl Meter {
    pub fn new(handle: AppHandle<Workspace>) -> Self {
        // Initialising the vocabulary and counting long quotes must not block typing.
        // Keep only the latest edit while the previous one is being counted.
        let (queue, rx) = bounded::<Arc<Input>>(1);
        spawn(move || {
            let mut cached = None;
            let mut estimate = None;
            while let Ok(input) = rx.recv_blocking() {
                let git = GitRequest::from_prompt(&input.draft);
                let key = (input.selected, git, input.turn.clone(), input.btw);
                if cached.as_ref() != Some(&key) {
                    estimate = if input.btw {
                        untitled_assistant::ed::btw_usage()
                    } else {
                        input
                            .turn
                            .as_ref()
                            .and_then(|turn| chat_usage(input.selected, git, turn))
                    };
                    cached = Some(key);
                }
                let fraction = estimate.as_mut().map(|e| e.fraction(&input.messages, &input.draft));
                handle.update(move |s, tx| {
                    if let Some(side) = &mut s.chat.0
                        && side.usage.current.as_ref().is_some_and(|c| Arc::ptr_eq(c, &input))
                    {
                        side.usage.reading =
                            fraction.map_or(Reading::Unavailable, Reading::Estimate);
                        tx.instant();
                    }
                });
            }
        });
        Self { queue, current: None, reading: Reading::Pending }
    }

    pub fn update(
        &mut self,
        messages: Vec<Message>,
        draft: &str,
        selected: bool,
        turn: Option<Turn>,
        btw: bool,
    ) {
        if self.current.as_ref().is_some_and(|c| {
            c.btw == btw
                && c.selected == selected
                && c.turn == turn
                && c.draft == draft
                && c.messages == messages
        }) {
            return;
        }
        let input = Arc::new(Input { messages, draft: draft.into(), selected, turn, btw });
        self.reading = Reading::Pending;
        self.current = Some(input.clone());
        let _ = self.queue.force_send(input);
    }

    fn handoff(&self) -> bool {
        matches!(self.reading, Reading::Estimate(f) if f >= 0.8)
            && !self.current.as_ref().is_some_and(|c| c.btw)
    }

    pub fn width(&self, kit: &Kit) -> f32 {
        kit.text_size(if self.handoff() { 96. } else { 24. })
    }

    pub fn view(&self, kit: &Kit) -> El {
        let (label, indicator) = match self.reading {
            Reading::Estimate(fraction) => {
                let percent = if fraction < 0.01 {
                    "<1%".into()
                } else {
                    format!("≈{:.0}%", fraction * 100.)
                };
                let label = format!("Context: {percent} including draft");
                let ring = ProgressCircle::new(fraction)
                    .value_text(&label)
                    .color(kit.c.border_focus)
                    .build(kit);
                (label, ring)
            }
            Reading::Unavailable => {
                ("Context: unavailable".into(), text("?").font(kit.ty.ui).color(kit.c.text_muted))
            }
            Reading::Pending => {
                ("Estimating context…".into(), text("…").font(kit.ty.ui).color(kit.c.text_muted))
            }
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
