use untitled_core::theme::Theme;

use super::*;

#[derive(Default)]
pub(super) struct TabStrip {
    wheel: f32,
    scroll: ScrollHandle,
    revealed: Option<(usize, Pixels)>,
    caption_press: Option<MouseDownEvent>,
}

impl TabStrip {
    pub(super) fn press_caption(&mut self, event: &MouseDownEvent) {
        // Keep the first click in GPUI until we know it is a drag. Starting the
        // Windows move loop on mouse-down can swallow the click sequence.
        self.caption_press = Some(event.clone());
    }

    pub(super) fn drag_caption(&mut self, event: &MouseMoveEvent) -> Option<MouseDownEvent> {
        if !event.dragging() {
            self.caption_press = None;
        }
        let press = self.caption_press.as_ref()?;
        if press.click_count != 2 && (event.position - press.position).magnitude() > 2. {
            return self.caption_press.take();
        }
        None
    }

    pub(super) fn cancel_caption(&mut self) {
        self.caption_press = None;
    }

    pub(super) fn release_caption(&mut self) -> bool {
        self.caption_press.take().is_some_and(|press| press.click_count == 2)
    }

    pub(super) fn wheel(
        line_height: f32,
    ) -> impl Fn(&mut Workspace, &ScrollWheelEvent, &mut Window, &mut Context<Workspace>) + Copy
    {
        move |v: &mut Workspace,
              ev: &ScrollWheelEvent,
              _: &mut Window,
              cx: &mut Context<Workspace>| {
            let n = v.session.tabs.len();
            if ev.modifiers.control || n < 2 || v.composition.is_active() || v.terminal.composing()
            {
                return;
            }
            v.tabs.wheel += wheel_steps(ev.delta, line_height);
            let steps = v.tabs.wheel as isize;
            if steps != 0 {
                v.tabs.wheel -= steps as f32;
                let index = v.session.panes.active() as isize;
                v.session
                    .panes
                    .select((index - steps).rem_euclid(n as isize) as usize);
                v.terminal.blur();
                v.changed(cx);
            }
        }
    }
    pub(super) fn render(
        &mut self,
        s: &Session,
        ghosttext: &GhostText,
        theme: &'static Theme,
        line_height: f32,
        w: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Div {
        let index = s.panes.active();
        let active = theme["ui.bufferline.active"];
        let inactive = theme["ui.statusline.inactive"];
        let width = w.viewport_size().width;
        let previous = self.revealed.replace((index, width));
        if previous.map(|(i, _)| i) != Some(index) {
            self.scroll.scroll_to_item(index);
        }
        if previous.map(|(_, w)| w) != Some(width) {
            // The scroll handle gets its new viewport bounds during prepaint.
            cx.on_next_frame(w, |v, _, cx| {
                v.tabs.scroll.scroll_to_item(v.session.panes.active());
                cx.notify();
            });
        }
        let tab_wheel = Self::wheel(line_height);
        let mut bar = div()
            .id("tab-strip")
            .overflow_x_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .when(CAPTION_TABS, |bar| bar.on_mouse_down(MouseButton::Left, drag_window))
            .min_w_0()
            .h(px(tab_height(line_height)))
            .line_height(px(tab_height(line_height)))
            .bg(rgb(inactive.bg.unwrap()));
        bar.style().restrict_scroll_to_axis = Some(true);
        for (i, e) in s.tabs.iter().enumerate() {
            let tab = if i == index { active } else { inactive };
            let title = e.title();
            let host = title.strip_prefix('👻').filter(|_| e.ghosttext_source.is_some());
            let fg = rgb(tab.fg.unwrap());
            let favicon = e.ghosttext_connected.then(|| ghosttext.favicon(e)).flatten();
            let has_favicon = favicon.is_some();
            bar = bar.child(
                div()
                    .id(("editor-tab", i))
                    .flex_none()
                    .whitespace_nowrap()
                    .px_3()
                    .bg(rgb(tab.bg.unwrap()))
                    .text_color(fg)
                    .when_some(favicon, |tab, icon| {
                        tab.flex().items_center().child(img(icon).size(px(16.)).mr_1())
                    })
                    .when(host.is_some() && !has_favicon, |tab| {
                        tab.flex().child(
                            div()
                                .relative()
                                .child(
                                    div()
                                        .when(!e.ghosttext_connected, |d| d.opacity(0.5))
                                        .child("👻"),
                                )
                                .when(!e.ghosttext_connected, |icon| {
                                    icon.child(
                                        canvas(
                                            |_, _, _| (),
                                            move |b, (), w, _| {
                                                let center = b.center();
                                                let mut slash = PathBuilder::stroke(px(1.5));
                                                slash.move_to(center + point(px(-6.), px(6.)));
                                                slash.line_to(center + point(px(6.), px(-6.)));
                                                if let Ok(path) = slash.build() {
                                                    w.paint_path(path, fg);
                                                }
                                            },
                                        )
                                        .absolute()
                                        .top_0()
                                        .left_0()
                                        .size_full(),
                                    )
                                }),
                        )
                    })
                    .child(format!(
                        "{}{}{}",
                        host.unwrap_or(&title),
                        if e.buffer.is_dirty() { " •" } else { "" },
                        if e.disk_conflict { " [disk!]" } else { "" }
                    ))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, _, w, cx| {
                            v.composition = Composition::Idle;
                            v.terminal.blur();
                            v.session.panes.select(i);
                            v.handle.focus(w);
                            v.changed(cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Middle,
                        cx.listener(move |v, _, w, cx| {
                            w.prevent_default();
                            cx.stop_propagation();
                            v.close_tab(i, LastTab::NewScratch, w, cx);
                        }),
                    ),
            );
        }
        div()
            .flex()
            .min_w_0()
            .when(!CAPTION_TABS, Styled::flex_none)
            .when(!CAPTION_TABS, |bar| bar.on_scroll_wheel(cx.listener(tab_wheel)))
            .bg(rgb(inactive.bg.unwrap()))
            .child(bar)
            .child(
                div()
                    .id("new-scratch-tab")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(px(28.))
                    .h(px(tab_height(line_height)))
                    .cursor_pointer()
                    .text_color(rgb(inactive.fg.unwrap()))
                    .hover(move |s| {
                        s.bg(rgb(active.bg.unwrap())).text_color(rgb(active.fg.unwrap()))
                    })
                    .child(button_glyph("+"))
                    .on_click(cx.listener(|v, _, w, cx| {
                        v.composition = Composition::Idle;
                        v.terminal.blur();
                        v.session.new_scratch();
                        v.handle.focus(w);
                        v.changed(cx);
                    })),
            )
    }
}

#[core::prelude::v1::test]
fn caption_clicks_do_not_start_the_window_move_loop() {
    let mut tabs = TabStrip::default();
    let mut press = MouseDownEvent {
        button: MouseButton::Left,
        position: point(px(120.), px(12.)),
        click_count: 1,
        ..Default::default()
    };
    let motion = |x| MouseMoveEvent {
        pressed_button: Some(MouseButton::Left),
        position: point(px(x), px(12.)),
        ..Default::default()
    };

    tabs.press_caption(&press);
    assert!(tabs.drag_caption(&motion(122.)).is_none());
    assert!(!tabs.release_caption());
    assert!(tabs.drag_caption(&motion(130.)).is_none());
    press.click_count = 2;
    tabs.press_caption(&press);
    assert!(tabs.drag_caption(&motion(130.)).is_none());
    assert!(tabs.release_caption());
    assert!(!tabs.release_caption());
    tabs.press_caption(&press);
    tabs.cancel_caption();
    assert!(!tabs.release_caption());

    press.click_count = 1;
    tabs.press_caption(&press);
    assert!(tabs.drag_caption(&motion(117.)).is_some());
    assert!(tabs.drag_caption(&motion(110.)).is_none());
    assert!(!tabs.release_caption());
}
