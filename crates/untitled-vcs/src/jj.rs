use std::{path::Path, sync::Arc};

use futures::{AsyncReadExt, executor::block_on};
use jj_lib::{
    backend::TreeValue,
    commit::Commit,
    config::StackedConfig,
    default_backend_factories::{
        default_backend_factories, default_working_copy_factories, default_workspace_loader_factory,
    },
    merged_tree::MergedTree,
    repo::{ReadonlyRepo, Repo},
    repo_path::RepoPathBuf,
    settings::UserSettings,
    workspace::Workspace,
};

use crate::{
    Baseline, Status,
    manuscript::{discover, text},
    markers::{LIMIT, MarkerSource, changed},
};

pub(crate) struct Jj {
    current: MergedTree,
    parent: MergedTree,
}

impl Jj {
    pub(super) fn workspace(root: &Path, settings: &UserSettings) -> Option<Workspace> {
        if !root.join(".jj").symlink_metadata().ok()?.is_dir() {
            return None;
        }
        if root.join(".git").try_exists().ok()? {
            // Keep the same safe.directory policy as the Git provider.
            if discover(root).ok()?.workdir()?.canonicalize().ok()? != root {
                return None;
            }
        } else if gix::sec::Trust::from_path_ownership(&root.join(".jj")).ok()?
            != gix::sec::Trust::Full
        {
            return None;
        }
        default_workspace_loader_factory()
            .create(root)
            .ok()?
            .load(settings, &default_backend_factories(), &default_working_copy_factories())
            .ok()
    }

    // load_at_head may write a reconciliation operation, even during a preview.
    pub(super) async fn load(workspace: &Workspace) -> Option<Arc<ReadonlyRepo>> {
        let loader = workspace.repo_loader();
        let heads = loader.op_heads_store().get_op_heads().await.ok()?;
        let [head] = heads.as_slice() else { return None };
        let op = loader.load_operation(head).await.ok()?;
        workspace.load_at(&op).await.ok()
    }

    pub fn open(root: &Path) -> Option<Self> {
        let (repo, commit) = Self::working_copy_commit(root)?;
        Some(Self {
            current: commit.tree(),
            parent: block_on(commit.parent_tree(repo.index())).ok()?,
        })
    }

    pub(super) fn working_copy_commit(root: &Path) -> Option<(Arc<ReadonlyRepo>, Commit)> {
        let settings =
            UserSettings::from_config_and_home_dir(StackedConfig::with_defaults(), None).ok()?;
        let workspace = Self::workspace(root, &settings)?;
        block_on(async {
            let repo = Self::load(&workspace).await?;
            let id = repo.view().get_wc_commit_id(workspace.workspace_name())?;
            let commit = repo.store().get_commit_async(id).await.ok()?;
            if workspace.working_copy().tree().ok()?.tree_ids() != commit.tree_ids() {
                return None;
            }
            Some((repo, commit))
        })
    }

    async fn baseline(&self, path: &Path) -> Option<String> {
        let path = RepoPathBuf::from_relative_path(path).ok()?;
        let current = self.current.path_value(&path).await.ok()?;
        let tracked = match current.as_resolved()? {
            Some(TreeValue::File { .. }) => true,
            None => false,
            _ => return None,
        };
        let parent = self.parent.path_value(&path).await.ok()?;
        match parent.as_resolved()? {
            Some(TreeValue::File { id, .. }) => {
                let reader = self.parent.store().read_file(&path, id).await.ok()?;
                let mut data = Vec::new();
                reader.take(LIMIT + 1).read_to_end(&mut data).await.ok()?;
                if data.len() as u64 > LIMIT {
                    return None;
                }
                Some(text(&data).ok()?.to_owned())
            }
            None if tracked => Some(String::new()),
            _ => None,
        }
    }
}

impl MarkerSource for Jj {
    fn status(&self, path: &Path, file: &Path, visible: bool) -> Option<Status> {
        let head = block_on(self.baseline(path))?;
        Some(Status {
            changed: changed(file, &head)?,
            staged: false,
            baseline: visible.then(|| Arc::new(Baseline { head })),
        })
    }
}
