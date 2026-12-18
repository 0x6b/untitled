use rune::{El, ScrollSpec, col, icon, row, text};
use rune_kit::{Keybind, Kit, Placement, Popover, ScrollBar, glyphs::CHEVRON_RIGHT};
use untitled_core::editor::KeyHelp;

pub fn overlay(
    kit: &Kit,
    help: KeyHelp,
    width: f32,
    height: f32,
    pane: usize,
) -> Vec<El> {
    let cap = |key: &str| Keybind::new(&[key]).keep_case().build(kit);
    let chevron = || icon(&CHEVRON_RIGHT, 12.).color(kit.c.text_muted);
    let hints = help.hints();
    let mut header = row()
        .items_center()
        .gap(5.)
        .h(24.)
        .w_full()
        .border_sides([0., 0., 1., 0.], kit.c.border_muted);
    for (i, key) in help.prefix.iter().enumerate() {
        if i > 0 {
            header = header.child(chevron());
        }
        header = header.child(cap(key));
    }
    header = header.child(
        text(help.title)
            .font(kit.ty.ui)
            .color(kit.c.text_muted)
            .truncate()
            .shrink(),
    );

    let columns = if hints.len() > 8 && width >= 484. { 2 } else { 1 };
    let rows = hints.len().div_ceil(columns);
    let mut list = row().w_full().gap(12.);
    for group in hints.chunks(rows) {
        let mut column = col().grow(1.).min_w(0.);
        for hint in group {
            let mut entry = row().w_full().h(22.).items_center().gap(7.);
            for key in &hint.keys {
                entry = entry.child(cap(key));
            }
            entry = entry.child(
                text(hint.description)
                    .font(kit.ty.ui)
                    .color(kit.c.text_base)
                    .grow(1.)
                    .shrink()
                    .truncate(),
            );
            if hint.submenu {
                entry = entry.child(chevron());
            }
            column = column.child(entry);
        }
        list = list.child(column);
    }
    let mut layer = Vec::new();
    let desired = match (columns, hints.len()) {
        (2, _) => 504.,
        (_, 1) if hints[0].keys.is_empty() => 364.,
        (_, 1..=5) => 220.,
        _ => 272.,
    };
    Popover::new("key-help")
        .open(true)
        .content_key("key-hints")
        .label(help.title)
        .focus_return(false)
        .close_on_escape(false)
        .anchor_key("hint-caret")
        .boundary(format!("pane-{pane}"))
        .placement(Placement::BottomStart)
        .gutter(2.)
        .padding(7.)
        .width((width - 12.).clamp(1., desired))
        .child(header)
        .child(
            col()
                .key(help.prefix.join(" "))
                .h((rows as f32 * 22.).min((height - 52.).max(22.)))
                .scroll(ScrollSpec::default())
                .child(list)
                .scroll_bar(kit),
        )
        .build_overlay(kit, &mut layer);
    layer
}
