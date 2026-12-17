use crossterm::event::ModifierKeyCode;
use untitled_core::editor::Buffer;
use untitled_layout::ResolvedRange;

use super::*;

enum InputText<'a> {
    Document(&'a Buffer),
    Plain(&'a str),
}

impl<'a> InputText<'a> {
    fn utf16(&self, range: Range<usize>) -> Range<usize> {
        match self {
            Self::Document(buffer) => buffer.utf16_range(range).0,
            Self::Plain(s) => Utf16Range::from_bytes(s, range).0,
        }
    }

    fn resolve(self, range: Range<usize>) -> (&'a str, ResolvedRange) {
        let range = Utf16Range(range);
        match self {
            Self::Document(buffer) => (buffer.text(), buffer.resolve_utf16(range)),
            Self::Plain(s) => (s, range.resolve(s, Surrogate::After)),
        }
    }
}

pub(super) enum Composition {
    Idle,
    Inline(Range<usize>),
    Overlay(String),
}

impl Composition {
    pub(super) fn is_active(&self) -> bool {
        !matches!(self, Self::Idle)
    }

    fn marked(&self) -> Option<Range<usize>> {
        match self {
            Self::Idle => None,
            Self::Inline(range) => Some(range.clone()),
            Self::Overlay(text) => Some(0..text.len()),
        }
    }

    fn update_overlay(&mut self, range: Option<Range<usize>>, text: &str) {
        let Self::Overlay(preedit) = self else {
            *self = if text.is_empty() { Self::Idle } else { Self::Overlay(text.into()) };
            return;
        };
        if let Some(range) = range {
            preedit.replace_range(Utf16Range(range).resolve(preedit, Surrogate::After).bytes, text);
        } else {
            text.clone_into(preedit);
        }
        if preedit.is_empty() {
            *self = Self::Idle;
        }
    }
}

#[derive(Default, PartialEq)]
pub(super) enum ShiftTap {
    #[default]
    Idle,
    Armed,
    Cancelled,
}

impl ShiftTap {
    pub(super) fn cancel(&mut self) {
        if *self == Self::Armed {
            *self = Self::Cancelled;
        }
    }

    fn update(&mut self, mods: Modifiers) -> bool {
        if !mods.shift {
            return take(self) == Self::Armed && mods == Modifiers::default();
        }
        if mods.number_of_modifiers() != 1 {
            *self = Self::Cancelled;
        } else if *self == Self::Idle {
            *self = Self::Armed;
        }
        false
    }
}

impl Workspace {
    pub(super) fn modifiers_changed(&mut self, ev: &ModifiersChangedEvent, cx: &mut Context<Self>) {
        if self.terminal.focused().is_some()
            || self.composition.is_active()
            || !self.session.active().japanese_enabled()
        {
            self.shift_tap = ShiftTap::Idle;
            return;
        }
        let mods = ev.modifiers;
        let tap = self.shift_tap.update(mods);
        if !mods.shift {
            let editor = self.session.active();
            if editor.japanese_shift_released()
                || tap
                    && editor.japanese_key(
                        KeyCode::Modifier(ModifierKeyCode::LeftShift),
                        KeyModifiers::NONE,
                    )
            {
                self.changed(cx);
            }
        }
    }

    fn input(&self) -> (InputText<'_>, usize) {
        if let Some(term) = self.terminal.focused() {
            let s = &term.preedit;
            return (InputText::Plain(s), s.len());
        }
        if let Composition::Overlay(s) = &self.composition {
            return (InputText::Plain(s), s.len());
        }
        let e = &self.session.tabs[self.session.panes.active()];
        if e.mode().status_label().is_none() {
            (InputText::Plain(&e.cmd), e.prompt_pos())
        } else {
            (InputText::Document(&e.buffer), e.buffer.head())
        }
    }
    fn replacement(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        committed: bool,
    ) -> Range<usize> {
        let (input, head) = self.input();
        let range = r
            .map(|r| input.resolve(r).1.bytes)
            .or_else(|| self.composition.marked())
            .or_else(|| {
                let e = &self.session.tabs[self.session.panes.active()];
                (e.mode() == Mode::Insert).then(|| e.buffer.primary_range())
            })
            .unwrap_or(head..head);
        let e = self.session.active();
        if e.mode().status_label().is_none() {
            e.prompt_replace(range.clone(), text);
        } else {
            return e.replace_with_origin(
                range.start,
                range.end,
                text,
                committed.then_some(InputOrigin::Typed),
            );
        }
        range.start..range.start + text.len()
    }
}
impl EntityInputHandler for Workspace {
    fn selected_text_range(
        &mut self,
        _: bool,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if let Some((prompt, _)) = self.sidebar_input(w) {
            let n = prompt.cmd[..prompt.prompt_pos()].encode_utf16().count();
            return Some(UTF16Selection { range: n..n, reversed: false });
        }
        let (input, i) = self.input();
        let e = &self.session.tabs[self.session.panes.active()];
        if let InputText::Document(buffer) = input
            && e.mode() == Mode::Insert
        {
            let r = buffer.primary_range();
            let reversed = !r.is_empty() && i == r.start;
            return Some(UTF16Selection { range: buffer.utf16_range(r).0, reversed });
        }
        Some(UTF16Selection { range: input.utf16(i..i), reversed: false })
    }
    fn text_for_range(
        &mut self,
        r: Range<usize>,
        actual: &mut Option<Range<usize>>,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let input = self
            .sidebar_input(w)
            .map_or_else(|| self.input().0, |(p, _)| InputText::Plain(&p.cmd));
        let (s, resolved) = input.resolve(r);
        *actual = Some(resolved.actual.0);
        Some(s[resolved.bytes].into())
    }
    fn marked_text_range(&self, w: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        if let Some((prompt, marked)) = self.sidebar_input(w) {
            let s = &prompt.cmd;
            return marked.map(|r| Utf16Range::from_bytes(s, r.clone()).0);
        }
        if let Some(term) = self.terminal.focused() {
            let s = &term.preedit;
            return (!s.is_empty()).then(|| 0..s.encode_utf16().count());
        }
        self.composition.marked().map(|r| self.input().0.utf16(r))
    }
    fn unmark_text(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        if self.chat_focused(w) {
            self.sidebar.chat.as_mut().unwrap().marked = None;
            cx.notify();
            return;
        }
        if self.sidebar_input(w).is_some() {
            self.sidebar.browser.as_mut().unwrap().marked = None;
            cx.notify();
            return;
        }
        if let Some(term) = self.terminal.focused_mut() {
            term.preedit.clear();
            return;
        }
        self.composition = Composition::Idle;
        cx.notify();
    }
    fn replace_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.replace_sidebar(r.clone(), text, false, w, cx) {
            return;
        }
        if let Some(t) = self.terminal.focused_mut() {
            t.preedit.clear();
            t.write(text);
            cx.notify();
            return;
        }
        if !self.composition.is_active() && self.session.active().japanese_active_clause().is_some()
        {
            return;
        }
        let before = self.session.active().buffer.text_version().clone();
        if matches!(self.composition, Composition::Overlay(_)) {
            self.composition = Composition::Idle;
            if !text.is_empty() {
                self.replacement(None, text, true);
            }
        } else if text.is_empty() && r.is_none() && !self.composition.is_active() {
            return;
        } else if self.session.active().mode() == Mode::Insert
            && !self.composition.is_active()
            && r.is_none()
            && let Some(c) = text.chars().next().filter(|c| c.len_utf8() == text.len())
        {
            self.session
                .active()
                .key_with_register(KeyCode::Char(c), &mut self.register);
        } else if !matches!(self.session.active().mode(), Mode::Normal | Mode::Select) {
            self.replacement(r, text, true);
        }
        self.composition = Composition::Idle;
        self.changed(cx);
        self.nes_after_input(&before, w, cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        r: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.replace_sidebar(r.clone(), text, true, w, cx) {
            return;
        }
        if let Some(term) = self.terminal.focused_mut() {
            text.clone_into(&mut term.preedit);
            cx.notify();
            return;
        }
        self.nes.clear();
        let e = self.session.active();
        e.cancel_japanese();
        if matches!(self.composition, Composition::Overlay(_))
            || (!self.composition.is_active()
                && e.mode() == Mode::Insert
                && e.buffer.has_selected_text())
        {
            // The IME owns the marked string; leave the selected cell (and its undo history)
            // untouched until a committed replacement arrives.
            self.composition.update_overlay(r, text);
            cx.notify();
            return;
        }
        let r = self.replacement(r, text, false);
        self.composition = if r.is_empty() { Composition::Idle } else { Composition::Inline(r) };
        self.changed(cx);
    }
    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        bounds: Bounds<Pixels>,
        w: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if self.sidebar_input(w).is_some() {
            return Some(bounds);
        }
        let (cell_width, line_height) = self.cell_metrics(w);
        if let Some(term) = self.terminal.focused() {
            let editor_height = w.viewport_size().height * 0.6;
            let (x, y) = term.cursor();
            return Some(Bounds::new(
                point(
                    px(8. + x as f32 * cell_width),
                    editor_height + px((y + 1) as f32 * line_height),
                ),
                size(px(cell_width), px(line_height)),
            ));
        }
        self.ime_caret.get()
    }
    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::{Composition, Modifiers, ShiftTap};

    #[test]
    fn overlay_replacements_use_utf16_and_clear_the_mark_when_empty() {
        let mut state = Composition::Idle;
        state.update_overlay(Some(7..9), "猫😀a");
        assert_eq!(state.marked(), Some(0..8));
        state.update_overlay(Some(1..3), "犬");
        assert!(matches!(&state, Composition::Overlay(s) if s == "猫犬a"));
        state.update_overlay(Some(0..3), "");
        assert!(!state.is_active());
    }

    #[test]
    fn shift_chords_stay_cancelled_until_release() {
        let mut tap = ShiftTap::Idle;
        let shift = Modifiers { shift: true, ..Default::default() };
        assert!(!tap.update(shift));
        tap.cancel();
        assert!(!tap.update(shift));
        assert!(!tap.update(Modifiers::default()));
        assert!(!tap.update(Modifiers { control: true, ..shift }));
        assert!(!tap.update(shift));
        assert!(!tap.update(Modifiers::default()));
        assert!(!tap.update(shift));
        assert!(tap.update(Modifiers::default()));
    }
}
