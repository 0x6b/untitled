use std::{
    env::{split_paths, var, var_os},
    fs::read,
    path::{Path, PathBuf},
};

#[cfg(windows)]
use dirs::config_dir;
use dirs::home_dir;
use futures::{AsyncReadExt, StreamExt, executor::block_on};
use gix::{Id, Repository};
use jj_lib::{
    backend::{CopyId, Signature, TreeId, TreeValue},
    commit::Commit,
    config::{ConfigGetResultExt, ConfigLayer, ConfigSource, StackedConfig},
    file_util::expand_home_path,
    git::{get_git_repo, reset_head},
    gitignore::GitIgnoreFile,
    lock::FileLock,
    matchers::{EverythingMatcher, NothingMatcher},
    merged_tree::MergedTree,
    object_id::ObjectId,
    op_store::OperationId,
    ref_name::WorkspaceNameBuf,
    repo::{ReadonlyRepo, Repo},
    repo_path::{RepoPath, RepoPathBuf},
    settings::{HumanByteSize, SignBehavior, UserSettings},
    working_copy::SnapshotOptions,
};

use crate::{
    Error,
    jj::Jj,
    manuscript::{discover, text, unified},
    provider::{Provider, checkout},
};

fn problem(message: &str) -> Error {
    Error::Jj(message.to_owned())
}

fn jj_error<E: ToString>(variant: fn(String) -> Error) -> impl FnOnce(E) -> Error {
    move |e| variant(e.to_string())
}

type Visible<'a> = &'a dyn Fn(&Path) -> Option<PathBuf>;

/// The approval covers the entire snapshot. Only `diff`, never the workspace
/// paths in `files`, may be shared by a project review.
#[derive(Debug, PartialEq, Eq)]
pub struct JjProposal {
    pub path: PathBuf,
    pub diff: String,
    pub description: String,
    pub author: String,
    pub committer: String,
    pub files: Vec<String>,
    pub preview_only: Option<&'static str>,
    root: PathBuf,
    name: WorkspaceNameBuf,
    operation: OperationId,
    tree: TreeId,
    saved: Vec<u8>,
    colocated: bool,
}

impl JjProposal {
    pub(super) fn inspect(file: &Path) -> Result<Self, Error> {
        block_on(prepare(file, None, None))
    }

    /// `visible` maps a saved, shareable file to its project-relative name.
    pub fn inspect_project(file: &Path, visible: Visible<'_>) -> Result<Self, Error> {
        block_on(prepare(file, Some(visible), None))
    }

    pub fn matches_text(&self, text: &str) -> bool {
        self.saved == text.as_bytes()
    }

    pub fn record(&self, file: &Path, message: &str) -> Result<(), Error> {
        self.record_checked(file, message, None)
    }

    pub fn record_project(
        &self,
        file: &Path,
        message: &str,
        visible: Visible<'_>,
    ) -> Result<(), Error> {
        self.record_checked(file, message, Some(visible))
    }

    fn record_checked(
        &self,
        file: &Path,
        message: &str,
        visible: Option<Visible<'_>>,
    ) -> Result<(), Error> {
        let message = message.trim();
        if message.is_empty() || message.contains('\0') {
            return Err(Error::InvalidInput);
        }
        block_on(prepare(file, visible, Some((self, message))))?;
        Ok(())
    }
}

async fn prepare(
    file: &Path,
    visible: Option<Visible<'_>>,
    approval: Option<(&JjProposal, &str)>,
) -> Result<JjProposal, Error> {
    if !file.symlink_metadata()?.is_file() {
        return Err(Error::NotFile);
    }
    let file = file.canonicalize()?;
    let Some((Provider::Jj, root)) = checkout(file.parent().ok_or(Error::NotFile)?)? else {
        return Err(Error::Changed);
    };
    let settings = settings()?;
    let mut workspace = Jj::workspace(root, &settings)
        .ok_or_else(|| problem("check workspace ownership and settings"))?;
    let name = workspace.workspace_name().to_owned();
    let colocated = root.join(".git").try_exists()?;
    let _git_lock = if colocated {
        Some(
            FileLock::try_lock(workspace.repo_path().join("git_import_export.lock"))
                .map_err(jj_error(Error::Jj))?
                .ok_or(Error::Busy)?,
        )
    } else {
        None
    };
    // jj's secure config loader may migrate files or create config IDs. Don't
    // do that in an editor preview, or silently bypass local tracking rules.
    for path in [
        workspace.repo_path().join("config-id"),
        workspace.repo_path().join("config.toml"),
        root.join(".jj/workspace-config-id"),
        root.join(".jj/workspace-config.toml"),
    ] {
        if path.try_exists()? {
            return Err(problem("use jj for repository or workspace settings"));
        }
    }
    let repo = Jj::load(&workspace)
        .await
        .ok_or_else(|| problem("check operations with jj status"))?;
    let view = repo.view();
    let id = view.get_wc_commit_id(&name).ok_or(Error::Changed)?;
    let commit = repo.store().get_commit_async(id).await.map_err(jj_error(Error::Jj))?;
    if commit.has_conflict() {
        return Err(problem("resolve conflicts in jj first"));
    }
    let parent = commit.parent_tree(repo.index()).await.map_err(jj_error(Error::Jj))?;
    let git_repo = get_git_repo(repo.store()).map_err(jj_error(Error::Jj))?;
    if colocated
        && discover(root)?.common_dir().canonicalize()? != git_repo.common_dir().canonicalize()?
    {
        return Err(problem("unrelated Git repository"));
    }
    let options = snapshot_options(root, &git_repo, &settings)?;
    let mut locked = workspace
        .start_working_copy_mutation()
        .await
        .map_err(jj_error(Error::Jj))?;
    if locked.locked_wc().old_tree().tree_ids() != commit.tree_ids()
        || locked.locked_wc().old_operation_id() != repo.op_id()
    {
        return Err(problem("run jj status to refresh the working copy"));
    }
    // Dropping the preview lock without finish leaves @ and the operation log untouched.
    let (tree, stats) = locked
        .locked_wc()
        .snapshot(&options)
        .await
        .map_err(jj_error(Error::Jj))?;
    let tree_id = tree
        .tree_ids()
        .as_resolved()
        .ok_or_else(|| problem("resolve conflicts in jj first"))?;
    let path = file.strip_prefix(root).map_err(|_| Error::NotFile)?;
    let key = RepoPathBuf::from_relative_path(path).map_err(jj_error(Error::Jj))?;
    let saved = read(&file)?;
    if blob(&tree, &key).await?.as_ref() != Some(&saved) {
        return Err(problem("check tracking and file conversions with jj status"));
    }
    let before = blob(&parent, &key).await?.unwrap_or_default();
    let mut diff = unified(text(&before)?, text(&saved)?)?;
    let files = changed_paths(&parent, &tree).await?;
    let mut incomplete = false;
    if let Some(visible) = visible {
        visible(&file).ok_or(Error::Changed)?;
        match project_diff(root, &parent, &tree, visible).await {
            Ok(full) => diff = full,
            Err(_) => incomplete = true,
        }
    }
    let mut tx = repo.start_transaction();
    tx.set_workspace_name(&name);
    let builder = tx.repo_mut().rewrite_commit(&commit).await.set_tree(tree.clone());
    let identity = |s: &Signature| format!("{} <{}>", s.name, s.email);
    let preview_only = if incomplete {
        Some("Use jj locally. The entire change could not be reviewed in this project.")
    } else if [builder.author(), builder.committer()].iter().any(|s| {
        [&s.name, &s.email].iter().any(|v| {
            v.trim().is_empty() || v.contains(['<', '>']) || v.chars().any(char::is_control)
        })
    }) {
        Some("Set user.name and user.email in jj, then retry.")
    } else if commit.is_signed()
        || matches!(settings.sign_settings().behavior, SignBehavior::Own | SignBehavior::Force)
    {
        Some("Use jj to sign this change.")
    } else if !stats.invalid_utf8_paths.is_empty() || !stats.untracked_paths.is_empty() {
        Some("Check skipped files with jj status.")
    } else if shared(&repo, &commit) {
        Some("Use jj for a shared change or one with descendants, bookmarks or tags.")
    } else {
        None
    };
    let proposal = JjProposal {
        root: root.to_owned(),
        name,
        operation: repo.op_id().clone(),
        tree: tree_id.clone(),
        path: path.to_owned(),
        saved,
        diff,
        files,
        description: commit.description().to_owned(),
        author: identity(builder.author()),
        committer: identity(builder.committer()),
        preview_only,
        colocated,
    };
    if colocated {
        check_git(&proposal, &repo, &commit)?;
    }
    let Some((expected, message)) = approval else { return Ok(proposal) };
    if &proposal != expected || proposal.preview_only.is_some() {
        return Err(Error::Changed);
    }
    let described = builder
        .set_description(format!("{message}\n"))
        .write()
        .await
        .map_err(jj_error(Error::Jj))?;
    let next = tx
        .repo_mut()
        .new_commit(vec![described.id().clone()], tree)
        .write()
        .await
        .map_err(jj_error(Error::Jj))?;
    tx.repo_mut()
        .edit(proposal.name.clone(), &next)
        .await
        .map_err(jj_error(Error::Jj))?;
    tx.repo_mut()
        .rebase_descendants()
        .await
        .map_err(jj_error(Error::Jj))?;
    if repo
        .loader()
        .op_heads_store()
        .get_op_heads()
        .await
        .map_err(jj_error(Error::Jj))?
        != [proposal.operation.clone()]
    {
        return Err(Error::Changed);
    }
    if colocated {
        check_git(&proposal, &repo, &commit)?;
        reset_head(tx.repo_mut(), &proposal.name, root, (Some(&commit), &next))
            .await
            .map_err(jj_error(Error::JjPublish))?;
    }
    let updated = tx
        .commit(format!("commit {}", commit.id().hex()))
        .await
        .map_err(jj_error(Error::JjPublish))?;
    locked
        .finish(updated.op_id().clone())
        .await
        .map_err(jj_error(Error::JjPublish))?;
    Ok(proposal)
}

fn shared(repo: &ReadonlyRepo, commit: &Commit) -> bool {
    let id = commit.id();
    let view = repo.view();
    !view.heads().contains(id)
        || view.workspaces_for_wc_commit_id(id).len() != 1
        || view
            .local_bookmarks()
            .chain(view.local_tags())
            .any(|(_, t)| t.present_adds().any(|v| v == id))
        || view
            .all_remote_bookmarks()
            .chain(view.all_remote_tags())
            .any(|(_, r)| r.target.present_adds().any(|v| v == id))
}

async fn changed_paths(parent: &MergedTree, tree: &MergedTree) -> Result<Vec<String>, Error> {
    let mut files = Vec::new();
    let mut changes = parent.diff(tree, &EverythingMatcher);
    while let Some(entry) = changes.next().await {
        let values = entry.values.map_err(jj_error(Error::Jj))?;
        let kind = if values.before.is_absent() {
            "A"
        } else if values.after.is_absent() {
            "D"
        } else {
            "M"
        };
        files.push(format!("{kind}  {:?}", entry.path.as_internal_file_string()));
    }
    Ok(files)
}

// Build the entire display or discard it. A deletion, metadata change or
// non-file cannot be verified as a saved manuscript with a text diff.
async fn project_diff(
    root: &Path,
    parent: &MergedTree,
    tree: &MergedTree,
    visible: Visible<'_>,
) -> Result<String, Error> {
    use std::fmt::Write;

    let plain = |v: &TreeValue| {
        matches!(v, TreeValue::File { executable: false, copy_id, .. }
            if *copy_id == CopyId::placeholder())
    };
    let mut display = String::new();
    let mut changes = parent.diff(tree, &EverythingMatcher);
    while let Some(entry) = changes.next().await {
        let values = entry.values.map_err(jj_error(Error::Jj))?;
        let kind = match values.before.as_resolved() {
            Some(None) => "A",
            Some(Some(v)) if plain(v) => "M",
            _ => return Err(Error::PreviewOnly),
        };
        if !matches!(values.after.as_resolved(), Some(Some(v)) if plain(v)) {
            return Err(Error::PreviewOnly);
        }
        let path = entry.path.to_fs_path(root).map_err(jj_error(Error::Jj))?;
        let name = visible(&path).ok_or(Error::PreviewOnly)?;
        let after = blob(tree, &entry.path).await?.ok_or(Error::Changed)?;
        if read(&path)? != after {
            return Err(Error::Changed);
        }
        let before = blob(parent, &entry.path).await?.unwrap_or_default();
        let diff = unified(text(&before)?, text(&after)?)?;
        writeln!(display, "{kind}  {name:?}\n{diff}").unwrap();
        if display.len() > 2 * 1024 * 1024 {
            return Err(Error::PreviewOnly);
        }
    }
    Ok(display)
}

async fn blob(tree: &MergedTree, key: &RepoPath) -> Result<Option<Vec<u8>>, Error> {
    let value = tree.path_value(key).await.map_err(jj_error(Error::Jj))?;
    match value.as_resolved() {
        Some(Some(TreeValue::File { id, .. })) => {
            let mut reader = tree.store().read_file(key, id).await.map_err(jj_error(Error::Jj))?;
            let mut data = Vec::new();
            reader.read_to_end(&mut data).await?;
            Ok(Some(data))
        }
        Some(None) => Ok(None),
        _ => Err(Error::NotFile),
    }
}

// reset_head replaces the entire index. Permit jj's intent-to-add placeholders,
// but never discard staged additions, edits, mode changes or deletions.
fn check_git(p: &JjProposal, repo: &ReadonlyRepo, commit: &Commit) -> Result<(), Error> {
    use gix::index::entry::Flags;
    let git = discover(&p.root)?;
    if git.state().is_some()
        || git.git_dir().join("index.lock").try_exists()?
        || git.git_dir().join("HEAD.lock").try_exists()?
    {
        return Err(Error::Busy);
    }
    if git.index_path() != git.git_dir().join("index") {
        return Err(Error::AlternateIndex);
    }
    let head = git.head()?.id().map(Id::detach);
    let parent = commit.parent_ids().first().ok_or(Error::Changed)?;
    let expected = (parent != repo.store().root_commit_id()).then_some(parent);
    if head.as_ref().map(|id| id.as_bytes()) != expected.map(ObjectId::as_bytes)
        || repo.view().git_head(&p.name).as_resolved() != Some(&expected.cloned())
    {
        return Err(problem("Git HEAD changed; run jj status"));
    }
    let index = git.index_or_empty()?;
    let base = head
        .map(|id| git.index_from_tree(&git.find_commit(id)?.tree_id()?))
        .transpose()?;
    let mut count = 0;
    let staged = || problem("unstage Git changes first");
    for entry in index.entries() {
        if entry.stage_raw() != 0
            || entry.flags.intersects(Flags::ASSUME_VALID | Flags::SKIP_WORKTREE)
        {
            return Err(staged());
        }
        if entry.flags.contains(Flags::INTENT_TO_ADD) {
            continue;
        }
        let old = base
            .as_ref()
            .and_then(|b| b.entry_by_path(entry.path(&index)))
            .ok_or_else(staged)?;
        if old.id != entry.id || old.mode != entry.mode {
            return Err(staged());
        }
        count += 1;
    }
    if count != base.as_ref().map_or(0, |b| b.entries().len()) {
        return Err(staged());
    }
    Ok(())
}

fn settings() -> Result<UserSettings, Error> {
    let home = home_dir();
    let mut config = StackedConfig::with_defaults();
    let mut paths = Vec::new();
    if let Some(paths_env) = var_os("JJ_CONFIG") {
        paths.extend(split_paths(&paths_env));
    } else {
        if cfg!(unix) {
            paths.extend([PathBuf::from("/etc/jj/config.toml"), PathBuf::from("/etc/jj/conf.d")]);
        }
        if let Some(home) = &home {
            paths.push(home.join(".jjconfig.toml"));
        }
        #[cfg(windows)]
        let dir = config_dir();
        #[cfg(not(windows))]
        let dir = xdg_config();
        if let Some(dir) = dir {
            paths.extend([dir.join("jj/config.toml"), dir.join("jj/conf.d")]);
        }
    }
    for path in paths {
        if path.is_dir() {
            config
                .load_dir(ConfigSource::User, path)
                .map_err(jj_error(Error::Jj))?;
        } else if path.try_exists()? {
            config
                .load_file(ConfigSource::User, path)
                .map_err(jj_error(Error::Jj))?;
        }
    }
    if config.get_value("--scope").is_ok()
        || config
            .table_keys("revset-aliases")
            .any(|k| matches!(k, "immutable_heads()" | "builtin_immutable_heads()" | "trunk()"))
    {
        return Err(problem("use jj for scoped settings or custom immutable revisions"));
    }
    let mut overrides = ConfigLayer::empty(ConfigSource::EnvOverrides);
    for (key, env_name) in [("user.name", "JJ_USER"), ("user.email", "JJ_EMAIL")] {
        if let Ok(value) = var(env_name) {
            overrides.set_value(key, value).map_err(jj_error(Error::Jj))?;
        }
    }
    config.add_layer(overrides);
    UserSettings::from_config_and_home_dir(config, home).map_err(jj_error(Error::Jj))
}

fn xdg_config() -> Option<PathBuf> {
    var_os("XDG_CONFIG_HOME")
        .filter(|p| !p.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".config")))
}

fn snapshot_options(
    root: &Path,
    git: &Repository,
    settings: &UserSettings,
) -> Result<SnapshotOptions<'static>, Error> {
    if settings
        .get_string("snapshot.auto-track")
        .optional()
        .map_err(jj_error(Error::Jj))?
        .is_some_and(|s| s != "all()")
    {
        return Err(problem("use jj for custom snapshot.auto-track rules"));
    }
    let HumanByteSize(limit) = settings
        .get_value_with("snapshot.max-new-file-size", TryInto::try_into)
        .optional()
        .map_err(jj_error(Error::Jj))?
        .unwrap_or(HumanByteSize(1024 * 1024));
    let mut ignores = GitIgnoreFile::empty();
    let global = if let Some(path) = git.config_snapshot().string("core.excludesFile") {
        Some(root.join(expand_home_path(text(&path)?, home_dir().as_deref())))
    } else {
        xdg_config().map(|dir| dir.join("git/ignore"))
    };
    for path in global.into_iter().chain([git.common_dir().join("info/exclude")]) {
        ignores = ignores
            .chain_with_file(RepoPath::root(), path)
            .map_err(jj_error(Error::Jj))?;
    }
    Ok(SnapshotOptions {
        base_ignores: ignores,
        progress: None,
        start_tracking_matcher: &EverythingMatcher,
        force_tracking_matcher: &NothingMatcher,
        max_new_file_size: if limit == 0 { u64::MAX } else { limit },
    })
}
