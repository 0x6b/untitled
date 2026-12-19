use rune::{El, ScrollSpec, col, icon, row, text};
use rune_kit::{Keybind, Kit, Placement, Popover, ScrollBar, glyphs::CHEVRON_RIGHT};
use untitled_core::editor::MenuRow;

pub fn overlay(
    kit: &Kit,
    prefix: &str,
    hints: &[MenuRow],
    width: f32,
    height: f32,
    pane: usize,
) -> Vec<El> {
    let cap = |key: &str| Keybind::new(&[key]).keep_case().build(kit);
    let chevron = || icon(&CHEVRON_RIGHT, 12.).color(kit.c.text_muted);
    let title = match prefix {
        "Space" => "Commands",
        "Ctrl-w" => "Window",
        "g" => "Go to",
        "z" => "View",
        "m" => "Match",
        "m i" => "Select inside",
        "m a" => "Select around",
        "m s" => "Add surround",
        "m d" => "Delete surround",
        "m r" => "Replace surround",
        _ => "Paragraph",
    };
    let mut header = row()
        .items_center()
        .gap(5.)
        .h(24.)
        .w_full()
        .border_sides([0., 0., 1., 0.], kit.c.border_muted);
    for (i, key) in prefix.split_whitespace().enumerate() {
        if i > 0 {
            header = header.child(chevron());
        }
        header = header.child(cap(key));
    }
    header = header.child(
        text(title)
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
            let mut label = hint.label.as_ref();
            let mut more = false;
            if let Some(range) = &hint.binding {
                let keys = &label[range.clone()];
                more = prefix == "m" || (prefix == "Space" && keys == "w");
                for key in keys.split(", ") {
                    entry = entry.child(cap(key));
                }
                label = label[range.end..].trim_start();
            }
            entry = entry.child(
                text(label.to_owned())
                    .font(kit.ty.ui)
                    .color(kit.c.text_base)
                    .grow(1.)
                    .shrink()
                    .truncate(),
            );
            if more {
                entry = entry.child(chevron());
            }
            column = column.child(entry);
        }
        list = list.child(column);
    }
    let mut layer = Vec::new();
    let desired = match (columns, hints.len()) {
        (2, _) => 504.,
        (_, 1) if hints[0].binding.is_none() => 364.,
        (_, 1..=5) => 220.,
        _ => 272.,
    };
    Popover::new("key-help")
        .open(true)
        .content_key("key-hints")
        .label(title)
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
                .key(prefix)
                .h((rows as f32 * 22.).min((height - 52.).max(22.)))
                .scroll(ScrollSpec::default())
                .child(list)
                .scroll_bar(kit),
        )
        .build_overlay(kit, &mut layer);
    layer
}
