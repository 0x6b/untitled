#[cfg(test)]
use std::slice::from_ref;
use std::{fs, path::Path};

use futures::executor::block_on;
use gix::hash::Kind;
use jj_lib::{
    backend::{CopyId, TreeValue::File},
    config::StackedConfig,
    merged_tree_builder::MergedTreeBuilder,
    ref_name::WorkspaceName,
    repo::Repo,
    repo_path::RepoPathBuf,
    settings::UserSettings,
    workspace::Workspace,
};
use tempfile::tempdir;
use untitled_vcs::{
    Error, JjProposal, Review, file_history, inspect, markers, read_version, review,
};

#[test]
fn approval_covers_the_exact_jj_change() {
    use std::{env, process::Command};

    // Isolate identity settings without changing the test runner's environment.
    if env::var_os("UNTITLED_JJ_TEST").is_none() {
        let dir = tempdir().unwrap();
        let config = dir.path().join("config.toml");
        fs::write(&config, "[user]\nname='Writer'\nemail='writer@example.org'\n").unwrap();
        assert!(
            Command::new(env::current_exe().unwrap())
                .args(["--exact", "approval_covers_the_exact_jj_change", "--nocapture"])
                .env("UNTITLED_JJ_TEST", "1")
                .env("JJ_CONFIG", config)
                .env_remove("JJ_USER")
                .env_remove("JJ_EMAIL")
                .status()
                .unwrap()
                .success()
        );
        return;
    }
    for colocated in [false, true] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let settings =
            UserSettings::from_config_and_home_dir(StackedConfig::with_defaults(), None).unwrap();
        let name = WorkspaceName::DEFAULT;
        let (ws, repo) = block_on(async {
            if colocated {
                Workspace::init_colocated_git(&settings, root, name, Kind::Sha1).await
            } else {
                Workspace::init_internal_git(&settings, root, name, Kind::Sha1).await
            }
        })
        .unwrap();
        let old = block_on(
            repo.store()
                .get_commit_async(repo.view().get_wc_commit_id(name).unwrap()),
        )
        .unwrap();
        let manuscript = root.join("原稿.md");
        let other = root.join("notes.md");
        fs::write(&manuscript, "draft\n").unwrap();
        fs::write(&other, "private\n").unwrap();
        fs::write(root.join(".gitignore"), "secret\n").unwrap();
        fs::write(root.join("secret"), "ignored").unwrap();
        let Review::Jj(p) = review(&manuscript, false).unwrap() else { panic!() };
        assert_eq!(p.preview_only, None);
        assert_eq!(p.diff, "@@ -1,0 +1,1 @@\n+draft\n");
        assert_eq!(p.files.len(), 3);
        assert!(p.files.iter().any(|s| s.contains("notes.md")));
        fs::write(&other, "changed\n").unwrap();
        assert!(matches!(p.record(&manuscript, "first"), Err(Error::Changed)));
        assert_eq!(block_on(ws.load_at_head()).unwrap().op_id(), repo.op_id());
        let Review::Jj(p) = review(&manuscript, false).unwrap() else { panic!() };
        p.record(&manuscript, "first").unwrap();
        let updated = block_on(ws.load_at_head()).unwrap();
        let wc = block_on(
            updated
                .store()
                .get_commit_async(updated.view().get_wc_commit_id(name).unwrap()),
        )
        .unwrap();
        let parent = block_on(updated.store().get_commit_async(&wc.parent_ids()[0])).unwrap();
        assert_eq!(parent.change_id(), old.change_id());
        assert_eq!(parent.description(), "first\n");
        assert_eq!(parent.author().name, "Writer");
        assert_ne!(wc.change_id(), old.change_id());
        assert_eq!(wc.description(), "");
        assert_eq!(wc.tree_ids(), parent.tree_ids());
        assert!(matches!(review(&manuscript, false), Err(Error::Unchanged)));
        fs::write(&manuscript, "revised\n").unwrap();
        let Review::Jj(p) = review(&manuscript, false).unwrap() else { panic!() };
        assert_eq!(p.diff, "@@ -1,1 +1,1 @@\n-draft\n+revised\n");
        if colocated {
            let git = |args: &[&str]| {
                let output = Command::new("git").current_dir(root).args(args).output().unwrap();
                assert!(output.status.success());
                output.stdout
            };
            assert_eq!(git(&["show", "HEAD:notes.md"]), b"changed\n");
            fs::write(&other, "staged\n").unwrap();
            git(&["add", "notes.md"]);
            fs::write(&other, "changed\n").unwrap();
            assert!(p.record(&manuscript, "second").is_err());
            assert_eq!(git(&["show", ":notes.md"]), b"staged\n");
            git(&["reset", "HEAD", "--", "notes.md"]);
        }
        let visible = |path: &Path| path.file_name().map(Into::into);
        // The visibility callback receives paths under the canonical checkout root.
        let hidden = other.canonicalize().unwrap();
        let restricted = |path: &Path| (path != hidden).then(|| visible(path)).flatten();
        fs::remove_file(&other).unwrap();
        let deleted = JjProposal::inspect_project(&manuscript, &visible).unwrap();
        assert!(deleted.preview_only.is_some());
        assert_eq!(deleted.diff, p.diff);
        fs::write(&other, "new notes\n").unwrap();
        let private = JjProposal::inspect_project(&manuscript, &restricted).unwrap();
        assert!(private.preview_only.is_some());
        assert_eq!(private.diff, p.diff);
        let full = JjProposal::inspect_project(&manuscript, &visible).unwrap();
        assert_eq!(full.preview_only, None);
        assert!(full.diff.contains("notes.md") && full.diff.contains("-changed\n+new notes"));
        assert!(full.diff.contains("原稿.md") && full.diff.contains("+revised"));
        assert!(full.record_project(&manuscript, "second", &restricted).is_err());
        fs::write(&other, "unreviewed\n").unwrap();
        assert!(full.record_project(&manuscript, "second", &visible).is_err());
        assert_eq!(block_on(ws.load_at_head()).unwrap().op_id(), updated.op_id());
        fs::write(&other, "new notes\n").unwrap();
        let extra = root.join("extra.md");
        fs::write(&extra, "new file\n").unwrap();
        assert!(full.record_project(&manuscript, "second", &visible).is_err());
        let full = JjProposal::inspect_project(&manuscript, &visible).unwrap();
        assert!(full.diff.contains("A  \"extra.md\"") && full.diff.contains("+new file"));
        full.record_project(&manuscript, "second", &visible).unwrap();
        for file in [&manuscript, &other, &extra] {
            assert!(matches!(review(file, false), Err(Error::Unchanged)));
        }
    }
}

#[test]
fn jj_reads_parent_without_snapshotting_saved_edits() {
    for colocated in [false, true] {
        let dir = tempdir().unwrap();
        let root = dir.path();
        let file = root.join("原稿 A.md");
        let workspace = block_on(setup(root, colocated));
        let heads = workspace.repo_loader().op_heads_store();
        let before = block_on(heads.get_op_heads()).unwrap();
        let paths = from_ref(&file);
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
        file_history(&unknown, |_| panic!("untracked")).unwrap();
        assert!(markers(&[unknown], &[]).is_empty());
        assert_eq!(markers(paths, paths)[&file].baseline.as_ref().unwrap().head, "base\n");
        assert!(matches!(inspect(&file, false), Err(Error::JjWorkspace)));
        let mut versions = Vec::new();
        file_history(&file, |version| {
            versions.push(version);
            true
        })
        .unwrap();
        assert_eq!(versions.len(), 2);
        assert!(versions[0].label.starts_with("@ "));
        assert!(!versions[1].label.starts_with('@'));
        assert_ne!(versions[0].id, versions[1].id);
        assert_eq!(untitled_vcs::read_parent(&file, &versions[0]).unwrap(), "base\n");
        assert_eq!(untitled_vcs::read_parent(&file, &versions[1]).unwrap(), "");
        for (version, expected) in versions.iter().zip(["snapshot\n", "base\n"]) {
            assert!(version.id.starts_with("jj:"));
            assert_eq!(version.blob.as_ref().unwrap().len(), 20);
            assert_eq!(read_version(&file, version).unwrap(), expected);
        }
        assert_eq!(block_on(heads.get_op_heads()).unwrap(), before);
        assert_eq!(fs::read_to_string(&file).unwrap(), "edited\n");
    }
}

async fn setup(root: &Path, colocated: bool) -> Workspace {
    let settings =
        UserSettings::from_config_and_home_dir(StackedConfig::with_defaults(), None).unwrap();
    let name = WorkspaceName::DEFAULT;
    let (mut workspace, repo) = if colocated {
        Workspace::init_colocated_git(&settings, root, name, Kind::Sha1).await
    } else {
        Workspace::init_internal_git(&settings, root, name, Kind::Sha1).await
    }
    .unwrap();
    let path = RepoPathBuf::from_relative_path("原稿 A.md").unwrap();
    let mut tx = repo.start_transaction();
    let mut parent = repo
        .store()
        .get_commit_async(repo.store().root_commit_id())
        .await
        .unwrap();
    for (i, mut bytes) in [&b"base\n"[..], &b"snapshot\n"[..]].into_iter().enumerate() {
        let id = repo.store().write_file(&path, &mut bytes).await.unwrap();
        let mut tree = MergedTreeBuilder::new(parent.tree());
        tree.set_or_remove(
            path.clone(),
            Some(File {
                id,
                executable: false,
                copy_id: CopyId::placeholder(),
            }),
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
    tx.repo_mut()
        .set_wc_commit(name.to_owned(), parent.id().clone())
        .unwrap();
    let repo = tx.commit("fixture").await.unwrap();
    workspace
        .check_out(repo.op_id().clone(), None, &parent)
        .await
        .unwrap();
    workspace
}
