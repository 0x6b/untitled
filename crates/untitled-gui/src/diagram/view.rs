use rune::{ChromeInsets, Color, Cursor, El, Icon, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonSkin, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Menu,
    MenuItem, Placement, TextArea,
};
use unicode_width::UnicodeWidthStr;

use super::{Action, Diagram, Shape, Stroke, TIPS, Tool, grid::SIZE};
use crate::{
    Workspace,
    icons::{CHECK, CLOSE, CONNECT, DELETE, LINE, POINTER, RECTANGLE, REDO, UNDO},
    view::{Metrics, solid_background},
};

impl Diagram {
    pub(crate) fn view(&self, k: &Kit, m: Metrics, w: f32, h: f32, chrome: ChromeInsets) -> El {
        let grid = self.preview();
        let available = w - chrome.leading - chrome.trailing;
        let active = if k.dark { Color::srgb(0x87caff) } else { Color::srgb(0x175fb4) };
        let paper = Color::srgb(m.theme["ui.background"].bg.unwrap());
        let button = |label: &'static str, shortcut: &str, icon: &'static Icon, action: Action| {
            let mut button = IconButton::new(icon)
                .label(label)
                .help(if shortcut.is_empty() {
                    label.into()
                } else {
                    format!("{label} ({shortcut})")
                })
                .variant(if matches!(action, Action::Apply) {
                    IconButtonVariant::Neutral
                } else {
                    IconButtonVariant::Ghost
                })
                .side(if available < 360. { 24. } else { 30. })
                .disabled(match action {
                    Action::Undo => self.undo.is_empty(),
                    Action::Redo => self.redo.is_empty(),
                    Action::Apply => grid.error.is_some() || self.items.is_empty(),
                    _ => false,
                });
            if let Action::Tool(tool) = action {
                button = button.pressed(
                    tool == self.tool
                        || matches!((tool, self.tool), (Tool::Box { .. }, Tool::Box { .. })),
                );
            }
            button
                .on_press(move |s: &mut Workspace, tx: &mut Tx| s.diagram_action(action, tx))
                .build(k)
                .key(label)
        };
        let mut tools = row()
            .size(w, 44.)
            .items_center()
            .pl(chrome.leading + 7.)
            .pr(chrome.trailing + 7.)
            .gap(4.)
            .window_drag();
        for (label, shortcut, icon, tool) in [
            ("Select", "Esc", &POINTER, Tool::Select),
            ("Box", "b, t without border", &RECTANGLE, Tool::Box { frame: true }),
            ("Connect", "a", &CONNECT, Tool::Connect),
            ("Line", "l", &LINE, Tool::Line),
        ] {
            tools = tools.child(button(label, shortcut, icon, Action::Tool(tool)));
        }
        let error = grid.error.or(self.message);
        let selected = self.selected.filter(|_| self.tool == Tool::Select);
        let stacked = selected.is_some() && available < 490.;
        let controls_width = if stacked { w } else { available };
        let height = (h - if stacked { 88. } else { 44. }).max(1.);
        let (cell, line) = (m.cell, m.line);
        let (cols, rows) = ((w / cell) as i32, (height / line) as i32);
        let (left, top) = self.offset;
        let mut canvas = solid_background(el(), paper)
            .key("diagram-canvas")
            .size(w, height)
            .on_drag(move |s: &mut Workspace, d, tx| {
                if let Some(diagram) = &mut s.diagram {
                    diagram.pointer(
                        (left + (d.x / cell).floor() as i32, top + (d.y / line).floor() as i32),
                        d.phase,
                        d.clicks as usize,
                        tx,
                    );
                    tx.instant();
                }
            })
            .on_wheel(move |s: &mut Workspace, event, tx| {
                if let Some(diagram) = &mut s.diagram {
                    let (dx, dy) =
                        if event.mods.shift { (event.dy, 0.) } else { (event.dx, event.dy) };
                    diagram.offset = (
                        (left - (dx / cell).round() as i32).clamp(0, (SIZE.0 - cols).max(0)),
                        (top - (dy / line).round() as i32).clamp(0, (SIZE.1 - rows).max(0)),
                    );
                    tx.instant();
                }
                true
            });
        let guide = if k.dark { Color::srgb(0x32363e) } else { Color::srgb(0xdfe2e6) };
        for x in 0..cols {
            if (left + x) % 4 == 0 {
                canvas =
                    canvas.child(el().absolute(x as f32 * cell, 0.).size(1., height).fill(guide));
            }
        }
        for y in 0..rows {
            if (top + y) % 2 == 0 {
                canvas = canvas.child(el().absolute(0., y as f32 * line).size(w, 1.).fill(guide));
            }
        }
        for (&(x, y), (i, g)) in &grid.cells {
            let (x, y) = (x - left, y - top);
            if g.is_empty() || !(0..cols).contains(&x) || !(0..rows).contains(&y) {
                continue;
            }
            let selected = self.selected == Some(*i);
            let ink = if selected { active } else { k.c.text_base };
            let bg = if selected {
                if k.dark { Color::srgb(0x243850) } else { Color::srgb(0xe0eeff) }
            } else {
                paper
            };
            let mut tile = solid_background(el(), bg)
                .key(format!("cell-{x}-{y}"))
                .absolute(x as f32 * cell, y as f32 * line)
                .size(cell * g.width() as f32, line)
                .child(
                    text(g.clone())
                        .font(m.grid_font(m.mono().lh(line)))
                        .color(ink)
                        .absolute(0., 0.),
                );
            if selected && self.tool == Tool::Select && self.label.is_none() {
                let edges = grid.resize_edges(*i, (x + left, y + top));
                let cursor = match edges {
                    (0, 0) if !matches!(self.items[*i].shape, Shape::Connector(..)) => Cursor::Move,
                    (0, 0) => Cursor::Default,
                    (0, _) => Cursor::ResizeNs,
                    (_, 0) => Cursor::ResizeEw,
                    (a, b) if a == b => Cursor::ResizeNwse,
                    _ => Cursor::ResizeNesw,
                };
                if cursor != Cursor::Default {
                    tile = tile.cursor(cursor);
                }
                if edges.0 != 0 && edges.1 != 0 {
                    let handle = if matches!(self.items[*i].shape, Shape::Node { frame: false, .. })
                    {
                        el().absolute(
                            if edges.0 < 0 { 0. } else { cell - 4. },
                            if edges.1 < 0 { 0. } else { line - 4. },
                        )
                        .size(4., 4.)
                    } else {
                        el().absolute((cell - 7.) / 2., (line - 7.) / 2.).size(7., 7.)
                    };
                    tile = tile.child(handle.fill(active));
                }
            }
            canvas = canvas.child(tile);
        }
        let endpoints = selected.and_then(|i| grid.endpoints.get(&i));
        if self.tool == Tool::Select
            && self.label.is_none()
            && endpoints.is_some()
            && let Some(i) = selected
        {
            for ((x, y), n, horizontal) in grid.handles(i) {
                let (x, y) = (x - left, y - top);
                if !(0..cols).contains(&x) || !(0..rows).contains(&y) {
                    continue;
                }
                canvas = canvas.child(
                    el().key(format!("bend-{n}"))
                        .absolute((x as f32 + 0.5) * cell - 4., (y as f32 + 0.5) * line - 4.)
                        .size(8., 8.)
                        .fill(active)
                        .cursor(if horizontal { Cursor::ResizeNs } else { Cursor::ResizeEw }),
                );
            }
        }
        if self.tool == Tool::Connect || endpoints.is_some() && self.label.is_none() {
            let chosen = [self.anchor, self.target].map(|p| p.and_then(|q| grid.target(q)));
            for (&id, ports) in &grid.ports {
                let dragging = endpoints.is_some_and(|points| {
                    self.anchor.is_some_and(|p| points.contains(&p) && ports.contains(&p))
                });
                for (side, &p) in ports.iter().enumerate() {
                    let endpoint = endpoints.is_some_and(|points| points.contains(&p));
                    if self.tool != Tool::Connect && !endpoint && !dragging {
                        continue;
                    }
                    let (x, y) = (p.0 - left, p.1 - top);
                    if !(0..cols).contains(&x) || !(0..rows).contains(&y) {
                        continue;
                    }
                    let hot = chosen.contains(&Some((id, Some(side))));
                    let size = if endpoint {
                        14.
                    } else if hot {
                        9.
                    } else {
                        7.
                    };
                    let mut handle = el()
                        .absolute(
                            (x as f32 + 0.5) * cell - size / 2.,
                            (y as f32 + 0.5) * line - size / 2.,
                        )
                        .size(size, size)
                        .radius(size / 2.)
                        .border(1.5, active)
                        .cursor(Cursor::Move);
                    if hot && !endpoint {
                        handle = handle.fill(active);
                    }
                    canvas = canvas.child(handle);
                }
            }
        }
        if let Some((x, y)) = self.anchor
            && self.tool == Tool::Line
        {
            canvas = canvas.child(
                el().absolute((x - left) as f32 * cell, (y - top) as f32 * line)
                    .size(cell, line)
                    .fill(active),
            );
        }
        let separator = || el().size(1., 18.).fill(k.c.layer_02);
        let mut layer = Vec::new();
        let mut controls = row().key("diagram-controls").gap(4.).items_center();
        if let Some(label) = &self.label {
            let input = &label.ime.input;
            if input.japanese_active_clause().is_some() {
                let (list, width) =
                    crate::pane::candidates(input.conversion_rows(input.rows), k, m);
                list.anchor("diagram-label")
                    .placement(Placement::BottomStart)
                    .width((width + 6.).min(w))
                    .padding(3.)
                    .max_height((height - 6.).max(line))
                    .build(k, &mut layer);
            }
            controls = controls.child(
                TextArea::new(&label.edit)
                    .read_only(true)
                    .rows(1)
                    .width(Some((controls_width - if stacked { 14. } else { 310. }).min(440.)))
                    .max_height(34.)
                    .on_edit(|s: &mut Workspace| {
                        &mut s.diagram.as_mut().unwrap().label.as_mut().unwrap().edit
                    })
                    .on_physical_input(Workspace::physical_input)
                    .build(k)
                    .key("diagram-label"),
            );
        } else if let Some(i) = selected {
            let item = &self.items[i];
            let label = item.text.lines().next().filter(|s| !s.is_empty()).unwrap_or("Text");
            let width = (controls_width - if stacked { 135. } else { 410. }).clamp(70., 120.);
            controls = controls.child(
                Button::new("Edit text")
                    .help("Edit text (i)")
                    .label_with({
                        let label = label.to_owned();
                        move |font, ink| text(label).font(font).color(ink).shrink().truncate_fade()
                    })
                    .control_size(ControlSize::Small)
                    .on_press(|s: &mut Workspace, tx: &mut Tx| s.diagram_action(Action::Edit, tx))
                    .build(k)
                    .size(width, 28.)
                    .key("Edit text"),
            );
            let font = m.grid_font(m.mono().lh(20.));
            // Two 8-point cells per icon, independent of the canvas zoom.
            let icon_font = rune::TextStyle::new(14., 400.).mono().tracking(8. - 14. * 0.6).lh(20.);
            let faint = ButtonSkin::for_variant(k, ButtonVariant::Ghost).disabled_opacity;
            let swatch = move |sample: String, action, ink: Color| {
                let ink = if action == Action::Stroke(None) { ink.alpha(faint) } else { ink };
                text(sample).font(font).color(ink)
            };
            let mut picker =
                |name: &'static str, current: Action, choices: Vec<(&str, String, Action)>| {
                    let open = self.menu == Some(name);
                    let &(label, ref sample, _) = choices.iter().find(|c| c.2 == current).unwrap();
                    let help = format!("{name}: {label}");
                    let line = !matches!(item.shape, Shape::Node { .. });
                    let sample = match current {
                        Action::Tip(0, tip) => format!(" {}", item.stroke.tip(tip, 2)),
                        Action::Tip(_, tip) => format!("{} ", item.stroke.tip(tip, 0)),
                        Action::Stroke(Some(Stroke::Rounded)) if line => "╭╮".into(),
                        Action::Stroke(Some(stroke)) if line => stroke.horizontal().repeat(2),
                        _ => sample.clone(),
                    };
                    let mut trigger = Button::new(help)
                        .help(name)
                        .label_with(move |_, ink| {
                            if line {
                                text(sample).font(icon_font).color(ink)
                            } else {
                                swatch(sample, current, ink)
                            }
                        })
                        .variant(ButtonVariant::Ghost)
                        .control_size(ControlSize::Small)
                        .on_press(move |s: &mut Workspace| {
                            if let Some(d) = &mut s.diagram {
                                d.menu = (!open).then_some(name);
                            }
                        })
                        .build(k);
                    if line {
                        trigger = trigger.px(0.).w(16.);
                    }
                    let mut menu = Menu::new(name)
                        .standard()
                        .label(name)
                        .trigger(trigger)
                        .open(open)
                        .placement(Placement::BottomStart)
                        .min_width(88.)
                        .on_close(|s: &mut Workspace| {
                            if let Some(d) = &mut s.diagram {
                                d.menu = None;
                            }
                        });
                    if open {
                        for (label, sample, action) in choices {
                            let entry = MenuItem::new("")
                                .a11y_label(label)
                                .key(format!("{name}-{label}"))
                                .lead(swatch(sample, action, k.c.text_base))
                                .radio(action == current)
                                .on_select_tx(move |s: &mut Workspace, tx| {
                                    s.diagram_action(action, tx)
                                });
                            menu = menu.item(entry);
                        }
                    }
                    menu.build(k, &mut layer)
                };
            let mut styles: Vec<_> = [
                ("Solid", Stroke::Solid),
                ("Rounded", Stroke::Rounded),
                ("Heavy", Stroke::Heavy),
                ("Double", Stroke::Double),
                ("Dashed", Stroke::Dashed),
            ]
            .into_iter()
            .map(|(label, stroke)| {
                let sample = if stroke == Stroke::Rounded {
                    "╭─╮".into()
                } else {
                    stroke.horizontal().repeat(3)
                };
                (label, sample, Action::Stroke(Some(stroke)))
            })
            .collect();
            if let Shape::Node { frame, .. } = item.shape {
                styles.push((
                    "No border",
                    Stroke::Solid.horizontal().repeat(3),
                    Action::Stroke(None),
                ));
                controls = controls.child(picker(
                    "Border",
                    Action::Stroke(frame.then_some(item.stroke)),
                    styles,
                ));
            } else {
                let tips = |n| {
                    let line = item.stroke.horizontal();
                    TIPS.into_iter()
                        .enumerate()
                        .map(|(t, (label, _))| {
                            let sample = if n == 0 {
                                format!("{}{line}", item.stroke.tip(t, 2))
                            } else {
                                format!("{line}{}", item.stroke.tip(t, 0))
                            };
                            (label, sample, Action::Tip(n, t))
                        })
                        .collect()
                };
                controls = controls.child(
                    row()
                        .child(picker("Start", Action::Tip(0, item.tips[0]), tips(0)))
                        .child(picker("Line style", Action::Stroke(Some(item.stroke)), styles))
                        .child(picker("End", Action::Tip(1, item.tips[1]), tips(1))),
                );
            }
            controls = controls.child(button("Delete", "d", &DELETE, Action::Delete));
        }
        let mut root = col().key("diagram").size(w, h).fill(if k.dark {
            Color::srgb(0x22252b)
        } else {
            Color::srgb(0xfafafa)
        });
        let second_row = if stacked {
            Some(controls.size(w, 44.).padding(7.))
        } else {
            if selected.is_some() {
                tools = tools.child(separator()).child(controls);
            }
            None
        };
        tools = tools.child(el().grow(1.));
        if available >= 290. {
            tools = tools
                .child(button("Undo", "u", &UNDO, Action::Undo))
                .child(button("Redo", "U", &REDO, Action::Redo))
                .child(separator());
        }
        tools = tools.child(button("Cancel", "", &CLOSE, Action::Cancel)).child(button(
            "Apply",
            if cfg!(target_os = "macos") { "⌘Enter" } else { "Ctrl+Enter" },
            &CHECK,
            Action::Apply,
        ));
        root = root.child(tools);
        if let Some(controls) = second_row {
            root = root.child(controls);
        }
        if let Some(message) = error {
            canvas = canvas.child(
                text(message)
                    .key("diagram-error")
                    .font(k.ty.ui)
                    .color(k.c.danger.fg)
                    .fill(paper)
                    .absolute(7., 4.),
            );
        }
        root.child(canvas).children(layer).on_paste_content(|s: &mut Workspace, content, tx| {
            if let Some(label) = s.diagram.as_mut().and_then(|d| d.label.as_deref_mut())
                && !content.text().is_empty()
            {
                label.ime.input.cancel_japanese();
                label.ime.sync(&mut label.edit);
                label.edit.insert(content.text());
                tx.instant();
            }
        })
    }
}
