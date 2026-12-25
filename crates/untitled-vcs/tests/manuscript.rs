use std::{env, fs, path::Path, process::Command};

#[cfg(test)]
use gix::ObjectId;
use tempfile::{TempDir, tempdir};
#[cfg(test)]
use untitled_vcs::project_history;
use untitled_vcs::{Error, Requirement, file_history, history, inspect, markers, read_version};

const FILE: &str = "原稿/第三章.md";

fn git(root: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join("absent"))
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .args(["-c", "user.name=Test", "-c", "user.email=test@example.org"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{args:?}: {}", String::from_utf8_lossy(&output.stderr));
}

fn book() -> TempDir {
    let dir = untitled_vcs::test_support::git_tempdir();
    let root = dir.path();
    git(root, &["init", "-b", "main", "--template="]);
    fs::create_dir(root.join("原稿")).unwrap();
    fs::write(root.join(FILE), "旅\n").unwrap();
    fs::write(root.join("other"), "other\n").unwrap();
    git(root, &["add", "."]);
    git(root, &["commit", "-m", "初稿"]);
    fs::write(root.join(FILE), "駅\n").unwrap();
    dir
}

#[test]
fn project_history_keeps_changed_files_together_and_skips_unchanged_paths() {
    let dir = book();
    let root = dir.path();
    git(root, &["commit", "-am", "second"]);
    let file = root.join(FILE);
    let other = root.join("other");
    let mut batches = Vec::new();
    project_history([file.clone(), other.clone()], |batch| {
        batches.push(batch);
        true
    })
    .unwrap();
    assert_eq!(batches.len(), 2);
    assert_eq!(batches[0].len(), 1);
    assert_eq!(batches[0][0].0, file.canonicalize().unwrap());
    assert_eq!(batches[1].len(), 2);
    assert_eq!(batches[1][0].1.id, batches[1][1].1.id);
    for (path, v) in &batches[1] {
        assert_eq!(
            read_version(path, v).unwrap(),
            if path.ends_with(FILE) { "旅\n" } else { "other\n" }
        );
    }
}

#[test]
fn jj_takes_precedence_even_when_unreadable_or_added_after_preview() {
    let dir = book();
    let file = dir.path().join(FILE);
    git(dir.path(), &["config", "user.name", "Writer"]);
    git(dir.path(), &["config", "user.email", "writer@example.org"]);
    let proposal = inspect(&file, false).unwrap();
    assert!(proposal.preview_only.is_empty(), "{:?}", proposal.preview_only);
    fs::create_dir(dir.path().join(".jj")).unwrap();
    assert!(file_history(&file, |_| panic!("fell back to Git")).is_err());
    assert!(markers(&[], std::slice::from_ref(&file)).is_empty());
    assert!(matches!(inspect(&file, false), Err(Error::JjWorkspace)));
    assert!(matches!(proposal.record(&file, false, "test"), Err(Error::JjWorkspace)));
    assert_eq!(output(dir.path(), &["log", "-1", "--format=%s"]), "初稿\n");
}

#[test]
fn streams_only_recorded_content_and_loads_text_lazily() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    git(root, &["commit", "-am", "改稿\n\nnotes"]);
    let id = output(root, &["rev-parse", "HEAD"]);
    let blob = output(root, &["rev-parse", &format!("HEAD:{FILE}")]);
    fs::write(root.join("other"), "unrelated").unwrap();
    git(root, &["commit", "-am", "other"]);
    fs::write(&file, "staged").unwrap();
    git(root, &["add", FILE]);
    let mut versions = Vec::new();
    file_history(&file, |v| {
        versions.push(v);
        true
    })
    .unwrap();
    assert_eq!(versions.len(), 2);
    let latest = &versions[0];
    assert_eq!(latest.id, format!("git:{}", id.trim()));
    assert_eq!(latest.label, &id[..8]);
    assert_eq!(latest.summary, "改稿");
    let seconds = output(root, &["show", "-s", "--format=%ct", id.trim()]);
    assert_eq!(latest.time, seconds.trim().parse::<i64>().unwrap() * 1000);
    let expected = ObjectId::from_hex(blob.trim().as_bytes()).unwrap();
    assert_eq!(latest.blob.as_deref(), Some(expected.as_bytes()));
    fs::write(&file, b"\0binary").unwrap();
    git(root, &["commit", "-am", "binary"]);
    assert_eq!(read_version(&file, latest).unwrap(), "駅\n");
    assert_eq!(untitled_vcs::read_parent(&file, latest).unwrap(), "旅\n");
    assert_eq!(untitled_vcs::read_parent(&file, &versions[1]).unwrap(), "");
    assert_eq!(read_version(&file, &versions[1]).unwrap(), "旅\n");
    let mut count = 0;
    file_history(&file, |v| {
        count += 1;
        assert_eq!(read_version(&file, &v).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
        false
    })
    .unwrap();
    assert_eq!(count, 1);
}

#[test]
fn no_versions_outside_a_repo_or_for_an_untracked_file() {
    let dir = tempdir().unwrap();
    let file = dir.path().join("new");
    fs::write(&file, "draft").unwrap();
    file_history(&file, |_| panic!("outside repo")).unwrap();
    git(dir.path(), &["init", "--template="]);
    file_history(&file, |_| panic!("unborn branch")).unwrap();
    git(dir.path(), &["commit", "--allow-empty", "-m", "initial"]);
    file_history(&file, |_| panic!("untracked")).unwrap();
}

#[test]
fn markers_keep_both_sides_of_partial_staging_without_writing_the_index() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    let other = root.join("other");
    let draft = root.join("原稿/新しい 章.md");
    fs::write(&draft, "draft\n").unwrap();
    let files = [file.clone(), other.clone(), draft.clone()];
    let before = markers(&files, std::slice::from_ref(&file));
    assert!(before[&file].changed && !before[&file].staged);
    assert!(!before[&other].changed && !before[&other].staged);
    assert!(!before.contains_key(&draft));
    git(root, &["add", "."]);
    fs::write(&file, "旅\n").unwrap();
    let index = root.join(".git/index");
    let original = fs::read(&index).unwrap();
    let after = markers(&files, &[file.clone(), draft.clone()]);
    assert!(after[&file].changed && after[&file].staged);
    let base = after[&file].baseline.as_ref().unwrap();
    assert_eq!(base.head, "旅\n");
    assert_eq!(before[&file].baseline, after[&file].baseline);
    assert!(!after[&draft].changed && after[&draft].staged);
    assert!(after[&draft].baseline.as_ref().unwrap().head.is_empty());
    assert!(after[&other].baseline.is_none());
    assert_eq!(fs::read(index).unwrap(), original);
}

#[test]
fn only_manuscript_changes_and_no_index_writes() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    git(root, &["commit", "-m", "改稿", "--", FILE]);
    fs::write(root.join("other"), "unrelated").unwrap();
    git(root, &["commit", "-am", "other"]);
    assert!(matches!(inspect(&file, false), Err(Error::Unchanged)));
    fs::write(root.join("other"), "staged").unwrap();
    git(root, &["add", "other"]);
    fs::write(root.join("other"), "private").unwrap();
    fs::write(&file, "会話\n").unwrap();
    let index = root.join(".git/index");
    let original = fs::read(&index).unwrap();
    let proposal = inspect(&file, false).unwrap();
    assert_eq!(proposal.path, Path::new(FILE));
    assert_eq!(proposal.branch, "main");
    assert_eq!(proposal.diff, "@@ -1,1 +1,1 @@\n-駅\n+会話\n");
    let changes = history(&file, 10).unwrap();
    assert_eq!(changes.iter().map(|r| r.subject.as_str()).collect::<Vec<_>>(), ["改稿", "初稿"]);
    assert_eq!(history(&file, 1).unwrap(), changes[..1]);
    assert_eq!(fs::read(&index).unwrap(), original);
    assert_eq!(fs::read(root.join("other")).unwrap(), b"private");

    git(root, &["add", FILE]);
    fs::write(&file, "会話\n続き\n").unwrap();
    assert!(matches!(inspect(&file, false), Err(Error::Staged)));
    fs::write(&file, "駅\n").unwrap();
    let staged = fs::read(&index).unwrap();
    assert!(matches!(inspect(&file, false), Err(Error::Staged)));
    assert_eq!(fs::read(&index).unwrap(), staged);
    git(root, &["rm", "--cached", "-f", FILE]);
    assert!(matches!(inspect(&file, false), Err(Error::Staged)));
}

#[test]
fn diff_marks_the_side_without_a_final_newline() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    fs::write(&file, "旅").unwrap();
    assert_eq!(
        inspect(&file, false).unwrap().diff,
        "@@ -1,1 +1,1 @@\n-旅\n+旅\n\\ No newline at end of file\n"
    );
    git(root, &["commit", "-m", "remove newline", "--", FILE]);
    fs::write(&file, "旅\n").unwrap();
    assert_eq!(
        inspect(&file, false).unwrap().diff,
        "@@ -1,1 +1,1 @@\n-旅\n\\ No newline at end of file\n+旅\n"
    );
}

#[test]
fn requires_a_local_repository_with_a_committed_branch() {
    let dir = tempdir().unwrap();
    let root = dir.path();
    let file = root.join("chapter");
    fs::write(&file, "untracked").unwrap();
    assert!(inspect(&file, false).is_err());
    git(root, &["init", "-b", "main", "--template="]);
    assert!(matches!(inspect(&file, false), Err(Error::NoBranch)));
}

#[test]
fn cannot_hide_staged_changes_with_an_alternate_index() {
    let dir = book();
    let root = dir.path();
    fs::copy(root.join(".git/index"), root.join(".git/other-index")).unwrap();
    git(root, &["add", FILE]);
    git(root, &["config", "gitoxide.core.indexFile", "other-index"]);
    assert!(matches!(inspect(&root.join(FILE), false), Err(Error::AlternateIndex)));
}

#[test]
fn reopens_after_external_changes() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    let first = inspect(&file, false).unwrap();
    git(root, &["switch", "-c", "draft/third"]);
    let switched = inspect(&file, false).unwrap();
    assert_eq!(first.head, switched.head);
    assert_ne!(first, switched);
    git(root, &["commit", "--allow-empty", "-m", "advance"]);
    let advanced = inspect(&file, false).unwrap();
    assert_ne!(advanced.head, switched.head);
    fs::write(&file, "駅").unwrap();
    assert_ne!(advanced, inspect(&file, false).unwrap());
    assert!(matches!(inspect(&file, true), Err(Error::Unsaved)));
    git(root, &["switch", "--detach"]);
    assert!(matches!(inspect(&file, false), Err(Error::NoBranch)));
}

#[test]
fn blocks_other_operations_and_conflicts_even_outside_the_manuscript() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    for marker in ["MERGE_HEAD", "index.lock"] {
        let path = root.join(".git").join(marker);
        fs::write(&path, "").unwrap();
        assert!(matches!(inspect(&file, false), Err(Error::Busy)));
        fs::remove_file(path).unwrap();
    }
    let rebase = root.join(".git/rebase-merge");
    fs::create_dir(&rebase).unwrap();
    assert!(matches!(inspect(&file, false), Err(Error::Busy)));
    fs::remove_dir(rebase).unwrap();
    git(root, &["switch", "-c", "side"]);
    fs::write(root.join("other"), "side").unwrap();
    git(root, &["commit", "-m", "side", "--", "other"]);
    git(root, &["switch", "main"]);
    fs::write(root.join("other"), "main").unwrap();
    git(root, &["commit", "-m", "main", "--", "other"]);
    git(root, &["read-tree", "-m", "HEAD~", "HEAD", "side"]);
    assert!(matches!(inspect(&file, false), Err(Error::Conflict)));
}

#[test]
fn rejects_untracked_binary_and_special_entries() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    let new = root.join("new");
    fs::write(&new, "new").unwrap();
    assert!(matches!(inspect(&new, false), Err(Error::Untracked)));
    fs::write(&file, b"a\0b").unwrap();
    assert!(matches!(inspect(&file, false), Err(Error::NotText)));
    git(root, &["update-index", "--chmod=+x", FILE]);
    assert!(matches!(inspect(&file, false), Err(Error::Staged)));
    git(root, &["reset", "--", FILE]);
    git(root, &["update-index", "--skip-worktree", FILE]);
    assert!(matches!(inspect(&file, false), Err(Error::SpecialIndexEntry)));
}

#[test]
fn detects_requirements_without_running_commands() {
    let dir = book();
    let root = dir.path();
    git(root, &["config", "commit.gpgsign", "true"]);
    git(root, &["config", "filter.test.clean", "touch ran"]);
    fs::write(root.join("原稿/.gitattributes"), "*.md filter=test\n").unwrap();
    fs::create_dir(root.join(".git/hooks")).unwrap();
    fs::write(root.join(".git/hooks/pre-commit"), "touch ran").unwrap();
    let result = inspect(&root.join(FILE), false).unwrap();
    for reason in [Requirement::Signing, Requirement::Hooks, Requirement::AttributesOrConversion] {
        assert!(result.preview_only.contains(&reason));
    }
    assert!(matches!(result.record(&root.join(FILE), false, "test"), Err(Error::PreviewOnly)));
    assert!(!root.join("ran").exists());
    fs::write(root.join(".git/config"), "[broken").unwrap();
    assert!(matches!(inspect(&root.join(FILE), false), Err(Error::Git(_))));
}

#[test]
fn conversion_is_preview_only_even_with_attributes_only_in_index() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    fs::write(&file, "駅\r\n").unwrap();
    git(root, &["config", "core.autocrlf", "input"]);
    assert!(
        inspect(&file, false)
            .unwrap()
            .preview_only
            .contains(&Requirement::AttributesOrConversion)
    );
    git(root, &["config", "core.autocrlf", "false"]);
    fs::write(root.join(".gitattributes"), "*.md text\n").unwrap();
    git(root, &["add", ".gitattributes"]);
    fs::remove_file(root.join(".gitattributes")).unwrap();
    assert!(
        inspect(&file, false)
            .unwrap()
            .preview_only
            .contains(&Requirement::AttributesOrConversion)
    );
}

#[test]
fn identities_follow_git_dir_without_git_on_path() {
    // Isolate global config and environment overrides from the test runner.
    if let Some(home) = env::var_os("UNTITLED_TEST_HOME") {
        let root = Path::new(&home);
        let file = root.join(FILE);
        let linked = root.join("linked").join(FILE);
        let main = inspect(&file, false).unwrap();
        assert_eq!(main.author.name.as_deref(), Some("本名"));
        assert_eq!(main.author.email, None);
        assert!(main.preview_only.contains(&Requirement::Identity));
        fs::rename(root.join(".gitconfig"), root.join("disabled")).unwrap();
        let missing = inspect(&file, false).unwrap();
        assert_eq!(missing.author.name, None);
        assert_eq!(missing.author.email, None);
        assert!(matches!(missing.record(&file, false, "改稿"), Err(Error::PreviewOnly)));
        fs::rename(root.join("disabled"), root.join(".gitconfig")).unwrap();
        let draft = inspect(&linked, false).unwrap();
        assert_eq!(draft.head, main.head);
        assert_ne!(draft.git_dir, main.git_dir);
        assert_eq!(draft.branch, "draft");
        assert_eq!(draft.author.name.as_deref(), Some("筆名"), "{root:?} {:?}", draft.git_dir);
        assert_eq!(draft.author.email.as_deref(), Some("book@example.org"));
        assert_eq!(draft.committer.name.as_deref(), Some("編集"));
        assert_eq!(draft.committer.email, draft.author.email);
        assert!(draft.preview_only.is_empty(), "{:?}", draft.preview_only);
        let local = draft.git_dir.join("config.worktree");
        fs::write(&local, "[user]\nemail = local@example.org\n").unwrap();
        let overridden = inspect(&linked, false).unwrap();
        assert_eq!(overridden.author.name, draft.author.name);
        assert_eq!(overridden.author.email.as_deref(), Some("local@example.org"));
        fs::remove_file(local).unwrap();
        fs::write(root.join("pen"), "[user]\nname = 別名\nemail = new@example.org\n").unwrap();
        assert_ne!(inspect(&linked, false).unwrap(), draft);
        assert_eq!(inspect(&file, false).unwrap(), main);
        assert!(matches!(draft.record(&linked, false, "別稿"), Err(Error::Changed)));
        assert!(matches!(main.record(&file, false, "改稿"), Err(Error::PreviewOnly)));
        assert_eq!(inspect(&file, false).unwrap(), main);
        fs::write(root.join(".gitconfig"), "[user]\nname = 本名\nemail = writer@example.org\n")
            .unwrap();
        let configured = inspect(&file, false).unwrap();
        configured.record(&file, false, "改稿").unwrap();
        return;
    }
    let dir = book();
    let root = dir.path();
    git(root, &["worktree", "add", "-b", "draft", "linked"]);
    git(root, &["config", "extensions.worktreeConfig", "true"]);
    fs::write(root.join("linked").join(FILE), "別稿\n").unwrap();
    fs::write(
        root.join(".gitconfig"),
        "[user]\nname = 本名\n[includeIf \"gitdir:~/.git/worktrees/\"]\npath = ~/pen\n",
    )
    .unwrap();
    fs::write(
        root.join("pen"),
        "[user]\nname = 筆名\nemail = book@example.org\n[committer]\nname = 編集\n",
    )
    .unwrap();
    assert!(
        Command::new(env::current_exe().unwrap())
            .args(["--exact", "identities_follow_git_dir_without_git_on_path"])
            .env_clear()
            .env("HOME", dunce::canonicalize(root).unwrap())
            .env("UNTITLED_TEST_HOME", root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("PATH", "")
            .status()
            .unwrap()
            .success()
    );
}

fn output(root: &Path, args: &[&str]) -> String {
    let result = Command::new("git").current_dir(root).args(args).output().unwrap();
    assert!(result.status.success(), "{args:?}");
    String::from_utf8(result.stdout).unwrap()
}

#[test]
fn record_ignores_a_replacement_installed_after_preview() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    git(root, &["config", "user.name", "Writer"]);
    git(root, &["config", "user.email", "writer@example.org"]);
    git(root, &["switch", "-c", "alternate"]);
    fs::write(root.join("other"), "alternate").unwrap();
    git(root, &["commit", "-m", "alternate", "--", "other"]);
    git(root, &["switch", "main"]);
    let proposal = inspect(&file, false).unwrap();
    git(root, &["replace", "HEAD", "alternate"]);
    proposal.record(&file, false, "改稿").unwrap();
    assert_eq!(
        output(root, &["--no-replace-objects", "diff", "--name-only", "-z", "HEAD^", "HEAD"]),
        format!("{FILE}\0")
    );
}

#[test]
fn record_updates_head_and_branch_reflogs_after_switch() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    git(root, &["config", "user.name", "Writer"]);
    git(root, &["config", "user.email", "writer@example.org"]);
    git(root, &["switch", "-c", "side"]);
    git(root, &["commit", "--allow-empty", "-m", "side"]);
    git(root, &["switch", "main"]);
    let proposal = inspect(&file, false).unwrap();
    let id = proposal.record(&file, false, "改稿").unwrap();
    assert_eq!(output(root, &["rev-parse", "HEAD@{1}"]), format!("{}\n", proposal.head));
    for name in ["HEAD", "main"] {
        assert_eq!(
            output(root, &["reflog", "-1", "--format=%H %gs", name]),
            format!("{id} commit: 改稿\n")
        );
    }
}

#[test]
fn record_one_file_keeps_both_versions_of_other_files() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    git(root, &["config", "user.name", "Writer"]);
    git(root, &["config", "user.email", "writer@example.org"]);
    git(root, &["config", "committer.name", "Editor"]);
    let proposal = inspect(&file, false).unwrap();
    fs::write(root.join("other"), "staged").unwrap();
    git(root, &["add", "other"]);
    fs::write(root.join("other"), "private").unwrap();
    let id = proposal.record(&file, false, "駅の会話").unwrap();
    assert_eq!(
        output(root, &["log", "-1", "--format=%H %an %cn %s"]),
        format!("{id} Writer Editor 駅の会話\n")
    );
    assert_eq!(output(root, &["show", "HEAD:other"]), "other\n");
    assert_eq!(output(root, &["show", ":other"]), "staged");
    assert_eq!(fs::read(root.join("other")).unwrap(), b"private");
    assert_eq!(output(root, &["status", "--porcelain"]), "MM other\n");
    assert_eq!(output(root, &["show", &format!("HEAD:{FILE}")]), "駅\n");
    git(root, &["fsck", "--strict"]);
}

#[test]
fn approval_rejects_stale_snapshots_and_lock_failures_without_publishing() {
    let dir = book();
    let root = dir.path();
    let file = root.join(FILE);
    git(root, &["config", "user.name", "Writer"]);
    git(root, &["config", "user.email", "writer@example.org"]);
    let proposal = inspect(&file, false).unwrap();
    assert!(proposal.preview_only.is_empty(), "{:?}", proposal.preview_only);
    let reject = |dirty| {
        let index = fs::read(root.join(".git/index")).unwrap();
        let reflog = fs::read(root.join(".git/logs/HEAD")).unwrap();
        let head = output(root, &["rev-parse", "HEAD"]);
        assert!(proposal.record(&file, dirty, "改稿").is_err());
        assert_eq!(fs::read(root.join(".git/index")).unwrap(), index);
        assert_eq!(fs::read(root.join(".git/logs/HEAD")).unwrap(), reflog);
        assert_eq!(output(root, &["rev-parse", "HEAD"]), head);
    };
    reject(true);
    for lock in ["index.lock", "HEAD.lock", "refs/heads/main.lock"] {
        let path = root.join(".git").join(lock);
        fs::write(&path, "busy").unwrap();
        reject(false);
        fs::remove_file(path).unwrap();
    }
    fs::write(&file, "駅").unwrap();
    reject(false);
    fs::write(&file, "駅\n").unwrap();
    git(root, &["switch", "-c", "same-head"]);
    reject(false);
    git(root, &["switch", "main"]);
    git(root, &["add", FILE]);
    reject(false);
    git(root, &["reset", "--", FILE]);
    git(root, &["commit", "--allow-empty", "-m", "advance"]);
    reject(false);
}
