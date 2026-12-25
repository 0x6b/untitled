use owner::Owner;

use super::*;

pub(super) const COMMANDS: &[(&str, &str)] = &[
    ("/new", "Start a new chat"),
    ("/btw", "Ask a side question using this conversation"),
    ("/handoff", "Continue in a new chat"),
    ("/history", "Browse conversations"),
    ("/search", "Search all chats"),
    ("/web", "Search the web with the first line only"),
    ("/copy", "Copy chat as Markdown"),
    ("/quote", "Quote selection"),
    ("/commit", "Review this file before committing on its owner"),
    ("/ed", "Manage Ed"),
];

pub(super) const MANAGEMENT: &[(&str, &str)] = &[
    ("/ed reload", "Reload saved definitions"),
    ("/ed skills", "List loaded skills"),
    ("/ed open-directory", "Open Ed folder"),
    ("/ed restore-defaults", "Preview bundled defaults"),
    ("/ed conflicts", "Review conflicting Ed settings"),
];

struct Item {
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
    pub(super) fn dismiss(&mut self) {
        self.items.clear();
        self.selected = None;
    }

    pub(super) fn update(
        &mut self,
        input: &Editor,
        definitions: Option<&Definitions>,
        btw: bool,
        owner: &Owner,
    ) {
        let cmd = input.buffer.text();
        if input.mode() != Mode::Insert
            || !cmd.starts_with(['/', '$'])
            || input.buffer.head() != cmd.len()
            || cmd.contains('\n')
        {
            *self = Self::default();
            return;
        }
        if self.query == cmd {
            return;
        }
        cmd.clone_into(&mut self.query);
        self.dismiss();
        let web_skill = cmd.strip_prefix("/web $");
        let management = cmd == "/ed" || cmd.starts_with("/ed ");
        let query = if management {
            cmd.strip_prefix("/ed ").unwrap_or("")
        } else {
            web_skill.unwrap_or(&cmd[1..])
        };
        if query.contains(char::is_whitespace) {
            return;
        }
        let mut add = |prefix: &str, name: &str, description: &str, hint: Option<&str>| {
            if name.contains(query) {
                let description = description.replace(['\r', '\n'], " ");
                self.items.push(Item {
                    name: format!("{prefix}{name}"),
                    description: match hint {
                        Some(hint) => format!("{hint}  {description}"),
                        None => description,
                    },
                });
            }
        };
        if btw && cmd.starts_with('/') {
            add("/", "back", "Return to the main chat", None);
            for &(name, description) in COMMANDS {
                if matches!(name, "/history" | "/search" | "/quote" | "/copy" | "/new") {
                    add("/", &name[1..], description, None);
                }
            }
        } else if btw {
        } else if cmd.starts_with('$') || web_skill.is_some() {
            if owner.remote() {
                for (name, description, hint) in &owner.skills {
                    add(
                        if web_skill.is_some() { "/web $" } else { "$" },
                        name,
                        description,
                        hint.as_deref(),
                    );
                }
            } else if let Some(definitions) = definitions {
                for (name, description, hint) in definitions.skill_descriptions() {
                    add(if web_skill.is_some() { "/web $" } else { "$" }, name, description, hint);
                }
            }
        } else {
            let (prefix, commands) =
                if management { ("/ed ", MANAGEMENT) } else { ("/", COMMANDS) };
            for &(name, description) in commands {
                if owner.remote() && (name == "/handoff" || management && name != "/ed skills") {
                    continue;
                }
                add(prefix, &name[prefix.len()..], description, None);
            }
        }
    }

    fn accept(&mut self, input: &mut Editor, index: usize) {
        let name = &self.items[index].name;
        let mut value = name.clone();
        if matches!(name.as_str(), "/search" | "/btw" | "/ed" | "/web") || name.contains('$') {
            value.push(' ');
        }
        input.replace(0, input.buffer.text().len(), &value);
        self.items.clear();
        self.query.clear();
        if value != "/ed " {
            self.query = value;
        }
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
                        prefix = &prefix[..prefix.char_indices().next_back().unwrap().0];
                    }
                }
                if prefix.starts_with(input.buffer.text()) {
                    input.replace(0, input.buffer.text().len(), prefix);
                }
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
            .fill(kit.c.surface_raised)
            .border(1., kit.alpha(kit.c.std_border, 0.5));
        let longest = self.items.iter().map(|item| item.name.len()).max().unwrap();
        let column = (longest as f32 * kit.ty.ui.size * 0.6 + 4.).min(width * 0.52);
        for (i, item) in self.items.iter().enumerate().skip(first).take(limit) {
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
                        .min_w(column)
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
                entry = entry.fill(kit.c.hover);
            } else {
                entry = entry.hover(kit.c.hover);
            }
            menu = menu.child(entry.on_press(move |s: &mut Workspace, tx: &mut Tx| {
                if let Some(side) = &mut s.chat.0
                    && side.completion.items.get(i).is_some()
                    && !side.prompt.has_japanese_preedit()
                {
                    side.completion.accept(&mut side.prompt, i);
                    side.save();
                    s.changed(tx);
                }
            }));
        }
        if self.items.len() > limit {
            let position = self.selected.map_or(first + 1, |i| i + 1);
            menu = menu.child(
                row().w_full().px(6.).child(row().grow(1.)).child(
                    text(format!("{position}/{}", self.items.len()))
                        .font(kit.ty.ui_compact)
                        .color(kit.c.text_muted),
                ),
            );
        }
        Some(menu)
    }
}
