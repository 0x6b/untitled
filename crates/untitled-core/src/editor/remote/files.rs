use std::{
    borrow::Cow,
    hash::{Hash, Hasher},
    sync::Arc,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use owner::{valid_path, visible_name};
use percent_encoding::percent_decode_str;
use untitled_network::ImageReader;
pub use untitled_workspace::ExplorerMetadata;
use untitled_workspace::ExplorerTree;

use super::*;

// Resolve URL segments before handing the owner a canonical project-relative
// name. Never use host path semantics (including Windows drive prefixes).
fn relative(document: &str, path: &str) -> Result<String> {
    let invalid = || Error::other("Expected a relative link within the project");
    if !valid_path(document)
        || path.contains([':', '\\', '?', '#'])
        || path.contains(char::is_control)
    {
        return Err(invalid());
    }
    let mut parts: Vec<_> = document.split('/').collect();
    parts.pop();
    for part in path.split('/') {
        match part {
            "." => (),
            ".." => {
                parts.pop().ok_or_else(invalid)?;
            }
            "" => return Err(invalid()),
            name if name.starts_with('.') || name.ends_with(['.', ' ']) => return Err(invalid()),
            name => parts.push(name),
        }
    }
    Ok(parts.join("/"))
}

#[derive(Clone, PartialEq, Eq)]
pub struct ProjectImages {
    reader: ImageReader,
    workspace: WorkspaceId,
    document: String,
}

impl Hash for ProjectImages {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.workspace.hash(state);
        self.document.hash(state);
    }
}

impl Editor {
    pub fn remote_file_path(&self) -> Option<&str> {
        let path = &self.context.remote.as_ref()?.path;
        valid_path(path).then_some(path)
    }

    pub fn project_images(&self) -> Option<ProjectImages> {
        let binding = self.context.remote.as_ref()?;
        Some(ProjectImages {
            reader: self.context.image_reader.clone()?,
            workspace: binding.workspace.clone(),
            document: binding.path.clone(),
        })
    }
}

impl ProjectImages {
    /// The caller has already URL-decoded the image address once.
    pub async fn read(&self, address: &str) -> Result<Vec<u8>> {
        let Remote { peer, project, .. } = &self.workspace else {
            return Err(Error::other("Not a remote project"));
        };
        let path = relative(&self.document, address)?;
        let encoded = self.reader.read(peer, project, &path).await?;
        STANDARD.decode(encoded).map_err(Error::other)
    }
}

impl Session {
    pub(super) fn cached_remote_files(&self, target: &WorkspaceId) -> Vec<String> {
        let mut paths: Vec<_> = self
            .tabs
            .iter()
            .filter_map(|e| e.context.remote.as_ref())
            .map(|b| (&b.workspace, &b.path))
            .chain(self.closed_remote.values().map(|(id, path)| (id, path)))
            .filter(|(id, _)| *id == target)
            .map(|(_, path)| path.clone())
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }

    /// Subscribe only the visible Explorer. Relists share the picker's owner request,
    /// but never open a picker or change the active document.
    pub fn explorer_files(&mut self, network: &Network, visible: bool) -> Option<Arc<[String]>> {
        let Some(target @ Remote { peer, .. }) = visible.then(|| self.workspace_id()) else {
            self.network.explorer = None;
            self.network.explorer_metadata.clear();
            self.network.preview = None;
            return None;
        };
        if let Some((id, rows)) = &self.network.explorer
            && id == target
        {
            return Some(rows.clone());
        }
        let target = target.clone();
        let args = Args::Relist { folders: true, metadata: true };
        let peer = peer.clone();
        self.network.explorer_generation += 1;
        self.network.explorer_metadata.clear();
        self.network.preview = None;
        let mut paths = self.cached_remote_files(&target);
        paths.retain(|p| valid_path(p));
        if let Some((_, folders)) = self.remote_folders.iter().find(|(id, _)| *id == target) {
            paths.extend(folders.iter().cloned());
            paths.sort();
        }
        let request = self.network.projects.iter().any(|p| p.id == target).then(|| Call {
            target: target.clone(),
            revision: Some(self.network.explorer_generation),
            ..Call::background_for(&peer, Op::Relist, args)
        });
        let rows: Arc<[String]> = paths.into();
        self.network.explorer = Some((target, rows.clone()));
        if let Some(call) = request {
            self.network.queue.push_back(call);
            network.waker().wake();
        }
        Some(rows)
    }

    pub(super) fn refresh_listing(&mut self, call: Call, tree: ExplorerTree) -> bool {
        let target = call.target;
        if call
            .revision
            .is_some_and(|generation| generation != self.network.explorer_generation)
        {
            return false;
        }
        let ExplorerTree { mut paths, mut metadata } = tree;
        let mut changed = false;
        if let Some((id, rows)) = &mut self.network.explorer
            && *id == target
            && call.revision.is_some()
        {
            let tree: Vec<_> = paths
                .iter()
                .filter(|p| valid_path(p) || p.strip_suffix('/').is_some_and(visible_name))
                .cloned()
                .collect();
            metadata.retain(|name, _| valid_path(name));
            if **rows != tree || self.network.explorer_metadata != metadata {
                // Keep directory structure, but never offer an uncached manuscript
                // offline or present old Git marks as the owner's current state.
                let folders: Vec<_> = tree.iter().filter(|p| p.ends_with('/')).cloned().collect();
                self.remote_folders.retain(|(id, _)| *id != target);
                if !folders.is_empty() {
                    self.remote_folders.push((target.clone(), folders));
                }
                if self.network.preview.as_ref().is_some_and(|(name, _)| {
                    self.network.explorer_metadata.get(name) != metadata.get(name)
                }) {
                    self.network.preview = None;
                }
                self.network.explorer_metadata = metadata;
                *rows = tree.into();
                changed = true;
            }
        }
        paths.retain(|p| valid_path(p) || p.starts_with("draft:"));
        self.refresh_remote_files(target, paths) || changed
    }

    pub fn explorer_metadata(&self, path: &str) -> ExplorerMetadata {
        self.network.explorer_metadata.get(path).copied().unwrap_or_default()
    }

    pub fn explorer_preview(&mut self, network: &Network, path: Option<&str>) -> Option<Arc<str>> {
        let Some(path) = path.filter(|p| valid_path(p)) else {
            self.network.preview = None;
            self.network.queue.retain(|c| c.tool != Op::Preview);
            return None;
        };
        let (target, rows) = self.network.explorer.as_ref()?;
        if target != self.workspace_id() {
            return None;
        }
        if let Some((name, text)) = &self.network.preview
            && name == path
        {
            return Some(text.clone());
        }
        let Remote { peer, .. } = target else { return None };
        if !rows.iter().any(|name| name == path) {
            return None;
        }
        if !self.network.projects.iter().any(|p| &p.id == target) {
            let source = self
                .tabs
                .iter()
                .find(|e| e.remote_file_path() == Some(path))
                .map(|e| e.buffer.text());
            return Some(match source {
                Some(text) => text[..text.floor_char_boundary(8192.min(text.len()))].into(),
                None => "Preview unavailable".into(),
            });
        }
        if !self.network.explorer_metadata.contains_key(path) {
            let text = Arc::<str>::from("Preview unavailable");
            self.network.preview = Some((path.into(), text.clone()));
            return Some(text);
        }
        self.network.preview_generation += 1;
        self.network.queue.retain(|c| c.tool != Op::Preview);
        self.network.queue.push_back(Call {
            target: target.clone(),
            revision: Some(self.network.preview_generation),
            ..Call::background_for(
                peer,
                Op::Preview,
                Args::Preview { path: path.into(), preview: true },
            )
        });
        let text = Arc::<str>::from("Loading…");
        self.network.preview = Some((path.into(), text.clone()));
        network.waker().wake();
        Some(text)
    }

    pub(super) fn finish_preview(&mut self, call: &Call, source: Option<&str>) -> bool {
        if self.workspace_id() != &call.target
            || call.revision != Some(self.network.preview_generation)
        {
            return false;
        }
        let Some((name, text)) = &mut self.network.preview else { return false };
        if call.args.path() != *name {
            return false;
        }
        *text = match source {
            None => "Preview unavailable".into(),
            Some("") => "Empty file".into(),
            Some(source) => source[..source.floor_char_boundary(8192.min(source.len()))].into(),
        };
        true
    }

    pub fn explorer_active_path(&self) -> Option<&str> {
        self.tabs.get(self.panes.active())?.remote_file_path()
    }

    // Only for the clipboard. Never resolve an owner's path on the client.
    pub fn owner_path_label(&self, relative: &str) -> Option<String> {
        let project = self.network.projects.iter().find(|p| &p.id == self.workspace_id())?;
        let root = project.root.as_deref()?;
        let slash = if root.starts_with('/') { "/" } else { "\\" };
        if relative.is_empty() {
            return Some(root.to_owned());
        }
        Some(format!("{}{slash}{}", root.trim_end_matches(slash), relative.replace('/', slash)))
    }

    pub fn prompt_remote_move(&mut self, command: Builtin, path: &str) -> Result<()> {
        if !matches!(self.workspace_id(), Remote { .. }) || !valid_path(path) {
            return Err(Error::other("Expected a remote Markdown file"));
        }
        let target = self.workspace_id().clone();
        if !self.select_cached_file(&target, path)? {
            let rename = command == Builtin::RenameFile;
            return self.request(target, Op::Read, Args::read(path, Open::Move { rename }));
        }
        self.prompt_file_command(command, path);
        Ok(())
    }

    pub fn open_explorer_file(&mut self, path: &str) -> Result<()> {
        self.open_project_link(path, None)
    }

    pub(in crate::editor) fn open_project_link(
        &mut self,
        path: &str,
        lines: Option<(usize, usize)>,
    ) -> Result<()> {
        let target = self.workspace_id();
        if !matches!(target, Remote { .. }) || !valid_path(path) {
            return Err(Error::other("Expected a remote Markdown file"));
        }
        let target = target.clone();
        let Some((first, last)) = lines else { return self.remote_read(target, path, 0) };
        if self.select_cached_file(&target, path)? {
            return self.active().select_linked_lines(first, last);
        }
        self.request(target, Op::Read, Args::read(path, Open::Lines(first, last)))
    }

    pub(in crate::editor) fn remote_link(&mut self, raw: &str) -> Result<()> {
        let (path, fragment) = raw.split_once('#').map_or((raw, None), |(p, f)| (p, Some(f)));
        let decode = |s: &str| {
            percent_decode_str(s)
                .decode_utf8()
                .map(Cow::into_owned)
                .map_err(Error::other)
        };
        let fragment = fragment.map(decode).transpose()?;
        if path.is_empty() {
            return self
                .active()
                .jump_to_fragment(fragment.as_deref().unwrap_or_default());
        }
        let binding = self.active().context.remote.as_ref().unwrap().clone();
        let path = relative(&binding.path, &decode(path)?)?;
        if !valid_path(&path) {
            return Err(Error::other("Expected a remote Markdown file"));
        }
        if let Some(index) = self.tabs.iter().position(|e| {
            e.context
                .remote
                .as_ref()
                .is_some_and(|r| r.workspace == binding.workspace && r.path == path)
        }) {
            self.panes.select(index);
            if let Some(fragment) = fragment {
                self.active().jump_to_fragment(&fragment)?;
            }
            return Ok(());
        }
        self.request(binding.workspace, Op::Read, Args::read(&path, Open::Fragment(fragment)))
    }

    pub(super) fn remote_file_command(&mut self, command: Builtin, path: &str) -> Result<()> {
        let workspace = self.workspace_id().clone();
        if !valid_path(path) {
            return Err(Error::other("Expected a project-relative Markdown path"));
        }
        if self.all_tabs().any(|e| {
            e.context
                .remote
                .as_ref()
                .is_some_and(|r| r.workspace == workspace && r.path == path)
        }) {
            return Err(Error::other("Destination already open"));
        }
        if command == Builtin::NewFile {
            return self.request(workspace, Op::Create, Args::Create { path: path.into() });
        }
        let Some(binding) = self.active().context.remote.clone() else {
            return Err(Error::other("No document open"));
        };
        if binding.workspace != workspace || !valid_path(&binding.path) {
            return Err(Error::other("Expected a saved project file"));
        }
        self.request(
            binding.workspace,
            Op::Move,
            Args::Move {
                path: binding.path,
                base: binding.base,
                destination: path.into(),
            },
        )
    }

    pub(super) fn confirm_move(&mut self, call: &Call, base: &str) -> Result<bool> {
        let recovery = call.args.recovery();
        let WriteKind::Move { base: previous, destination: path } = &recovery.write else {
            unreachable!()
        };
        let mut changed = false;
        for e in self
            .tabs
            .iter_mut()
            .chain(self.parked.iter_mut().flat_map(|w| &mut w.tabs))
            .chain(&mut self.closed_tabs)
        {
            if e.persistent_document_id() == call.source.as_deref()
                && let Some(binding) = &mut e.context.remote
                && binding.workspace == call.target
                && binding.path == recovery.path
                && binding.base == *previous
            {
                binding.path.clone_from(path);
                base.clone_into(&mut binding.base);
                e.msg = format!("Moved to {path}");
                changed = true;
            }
        }
        Ok(changed)
    }
}
