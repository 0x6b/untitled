use super::*;

pub(super) const COMMANDS: &[(&str, &str)] = &[
    ("/new", "Start a new chat"),
    ("/handoff", "Continue in a new chat"),
    ("/history", "Browse conversations"),
    ("/search", "Search all chats"),
    ("/copy", "Copy chat as Markdown"),
    ("/quote", "Quote selection"),
    ("/commit", "Review this file locally before committing"),
];

pub(super) const MANAGEMENT: &[(&str, &str)] = &[
    ("/ed reload", "Reload saved definitions"),
    ("/ed skills", "List loaded skills"),
    ("/ed open-directory", "Open Ed folder"),
];

struct Item {
    group: &'static str,
    name: String,
    description: String,
}

#[derive(Default)]
pub(super) struct Completion {
    query: String,
    items: Vec<Item>,
    selected: Option<usize>,
}

impl Completion {
    pub(super) fn update(&mut self, input: &Editor, definitions: Option<&Definitions>) {
        let cmd = &input.cmd;
        if !cmd.starts_with('/') || input.prompt_pos() != cmd.len() || cmd.contains('\n') {
            *self = Self::default();
            return;
        }
        if self.query == *cmd {
            return;
        }
        self.query.clone_from(cmd);
        self.dismiss();
        let mut add = |group, name: &str, description: &str| {
            if name.starts_with(cmd) {
                self.items.push(Item {
                    group,
                    name: name.to_owned(),
                    description: description.replace(['\r', '\n'], " "),
                });
            }
        };
        if cmd == "/ed" || cmd.starts_with("/ed ") {
            for &(name, description) in MANAGEMENT {
                add("Ed", name, description);
            }
        } else if !cmd.contains(char::is_whitespace) {
            for &(name, description) in COMMANDS {
                add("Chat", name, description);
            }
            add("Settings", "/ed", "Manage Ed");
            if let Some(definitions) = definitions {
                for (name, description) in definitions.skill_descriptions() {
                    add("Skills", &format!("/{name}"), description);
                }
            }
        }
    }

    fn accept(&mut self, input: &mut Editor, index: usize) {
        let name = &self.items[index].name;
        let mut value = name.clone();
        if name == "/search" || name == "/ed" || self.items[index].group == "Skills" {
            value.push(' ');
        }
        input.prompt_replace(0..input.cmd.len(), &value);
        self.items.clear();
        self.query.clear();
        if value != "/ed " {
            self.query = value;
        }
    }

    pub(super) fn dismiss(&mut self) {
        self.items.clear();
        self.selected = None;
    }

    pub(super) fn key(&mut self, key: K, input: &mut Editor) -> bool {
        let count = self.items.len();
        if count == 0 || input.has_japanese_preedit() {
            return false;
        }
        match key {
            K::Esc => self.dismiss(),
            K::Down => self.selected = Some(self.selected.map_or(0, |i| (i + 1) % count)),
            K::Up => {
                self.selected =
                    Some(self.selected.unwrap_or(0).checked_sub(1).unwrap_or(count - 1));
            }
            K::Tab if self.selected.is_some() || count == 1 => {
                self.accept(input, self.selected.unwrap_or(0));
            }
            K::Tab => {
                let mut prefix = self.items[0].name.as_str();
                for item in &self.items[1..] {
                    while !item.name.starts_with(prefix) {
                        prefix = &prefix[..prefix.len() - 1];
                    }
                }
                input.prompt_replace(0..input.cmd.len(), prefix);
            }
            _ => return false,
        }
        true
    }

    pub(super) fn panel(&self, kit: &Kit, line: f32, rows: usize, width: f32) -> Option<El> {
        if self.items.is_empty() {
            return None;
        }
        let limit = rows.saturating_sub(6).clamp(1, 9);
        let first = self
            .selected
            .unwrap_or(0)
            .saturating_sub(limit / 2)
            .min(self.items.len().saturating_sub(limit));
        let mut menu = col()
            .key("ed-completion")
            .w_full()
            .py(4.)
            .px(4.)
            .radius(8.)
            .fill(kit.c.layer_01.mix(kit.c.layer_02, 0.32))
            .border(1., kit.c.border_muted);
        let longest = self.items.iter().map(|item| item.name.len()).max().unwrap();
        let column = (longest as f32 * kit.ty.ui.size * 0.6 + 4.).min(width * 0.52);
        let mut group = "";
        for (i, item) in self.items.iter().enumerate().skip(first).take(limit) {
            if group != item.group {
                group = item.group;
                menu = menu.child(
                    row().h(line + 2.).px(6.).items_center().child(
                        text(group)
                            .font(TextStyle::new(kit.ty.ui_compact.size, 700.))
                            .color(kit.c.text_muted),
                    ),
                );
            }
            let mut entry = row()
                .key(format!("complete-{}", item.name))
                .w_full()
                .h(line + 3.)
                .items_center()
                .gap(10.)
                .px(6.)
                .radius(4.)
                .child(
                    text(item.name.clone())
                        .w(column)
                        .font(kit.ty.ui.mono())
                        .color(kit.c.text_base)
                        .truncate(),
                )
                .child(
                    text(item.description.clone())
                        .font(kit.ty.ui_compact)
                        .color(kit.c.text_muted)
                        .shrink()
                        .truncate(),
                );
            if self.selected == Some(i) {
                entry = entry.fill(kit.c.layer_01.mix(kit.c.border_focus, 0.13));
            }
            menu = menu.child(entry.on_press(move |s: &mut Workspace, tx: &mut Tx| {
                if !s.composing()
                    && let Some(side) = &mut s.chat.0
                    && side.completion.items.get(i).is_some()
                    && !side.prompt.has_japanese_preedit()
                {
                    side.completion.accept(&mut side.prompt, i);
                    side.save();
                    s.changed(tx);
                }
            }));
        }
        let hint = if width < 330. {
            "↑↓ Select  Tab Fill  Esc Close"
        } else {
            "↑↓ Select    Tab Complete    Esc Close"
        };
        let mut footer = row().w_full().h(line + 4.).px(6.).items_center().child(
            text(hint)
                .font(kit.ty.ui_compact)
                .color(kit.c.text_muted)
                .grow(1.)
                .truncate(),
        );
        if self.items.len() > limit {
            let position = self.selected.map_or(first + 1, |i| i + 1);
            footer = footer.child(
                text(format!("{position}/{}", self.items.len()))
                    .font(kit.ty.ui_compact)
                    .color(kit.c.text_muted),
            );
        }
        Some(menu.child(footer))
    }
}
