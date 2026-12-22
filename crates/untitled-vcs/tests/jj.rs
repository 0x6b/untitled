use std::{fs, path::Path, slice};

use futures::executor::block_on;
use jj_lib::{
    backend::{CopyId, TreeValue},
    config::StackedConfig,
    merged_tree_builder::MergedTreeBuilder,
    ref_name::WorkspaceName,
    repo::Repo,
    repo_path::RepoPathBuf,
    settings::UserSettings,
    workspace::Workspace,
};
use tempfile::tempdir;
use untitled_vcs::{Error, inspect, markers};

#[test]
fn jj_reads_parent_without_snapshotting_saved_edits() {
    for colocated in [false, true] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let file = root.join("原稿 A.md");
        let workspace = block_on(setup(root, colocated));
        let heads = workspace.repo_loader().op_heads_store();
        let before = block_on(heads.get_op_heads()).unwrap();
        let paths = slice::from_ref(&file);
        let status = markers(&[], paths);
        assert_eq!(status[&file].baseline.as_ref().unwrap().head, "base\n");
        assert!(status[&file].changed && !status[&file].staged);
        fs::write(&file, "base\r\n").unwrap();
        let status = markers(paths, &[]);
        assert!(!status[&file].changed);
        assert!(status[&file].baseline.is_none());
        fs::write(&file, "edited\n").unwrap();
        let unknown = root.join("unknown");
        fs::write(&unknown, "untracked").unwrap();
        assert!(markers(&[unknown], &[]).is_empty());
        assert_eq!(markers(paths, paths)[&file].baseline.as_ref().unwrap().head, "base\n");
        assert!(matches!(inspect(&file, false), Err(Error::JjWorkspace)));
        assert_eq!(block_on(heads.get_op_heads()).unwrap(), before);
        assert_eq!(fs::read_to_string(&file).unwrap(), "edited\n");
    }
}

async fn setup(root: &Path, colocated: bool) -> Workspace {
    let settings =
        UserSettings::from_config_and_home_dir(StackedConfig::with_defaults(), None).unwrap();
    let name = WorkspaceName::DEFAULT;
    let (mut workspace, repo) = if colocated {
        Workspace::init_colocated_git(&settings, root, name, gix::hash::Kind::Sha1).await
    } else {
        Workspace::init_internal_git(&settings, root, name, gix::hash::Kind::Sha1).await
    }
    .unwrap();
    let path = RepoPathBuf::from_relative_path("原稿 A.md").unwrap();
    let mut tx = repo.start_transaction();
    let mut parent = repo.store().get_commit_async(repo.store().root_commit_id()).await.unwrap();
    for (i, mut bytes) in [&b"base\n"[..], &b"snapshot\n"[..]].into_iter().enumerate() {
        let id = repo.store().write_file(&path, &mut bytes).await.unwrap();
        let mut tree = MergedTreeBuilder::new(parent.tree());
        tree.set_or_remove(
            path.clone(),
            Some(TreeValue::File { id, executable: false, copy_id: CopyId::placeholder() }),
        );
        let mut parents = vec![parent.id().clone()];
        if colocated && i == 1 {
            // Merge with the initial empty change first. Only the second parent has the file.
            parents.insert(0, repo.view().get_wc_commit_id(name).unwrap().clone());
        }
        parent = tx
            .repo_mut()
            .new_commit(parents, tree.write_tree().await.unwrap())
            .write()
            .await
            .unwrap();
    }
    tx.repo_mut().set_wc_commit(name.to_owned(), parent.id().clone()).unwrap();
    let repo = tx.commit("fixture").await.unwrap();
    workspace.check_out(repo.op_id().clone(), None, &parent).await.unwrap();
    workspace
}
