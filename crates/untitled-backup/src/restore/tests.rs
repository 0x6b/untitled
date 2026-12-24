use std::fs;
#[cfg(all(test, unix))]
use std::os::unix::fs::symlink;

use tempfile::tempdir;

use super::*;

fn setup() -> Result<(TempDir, Roots)> {
    let temp = tempdir()?;
    let base = temp.path().canonicalize()?;
    let roots = Roots {
        state: base.join("state/untitled"),
        data: base.join("data/untitled"),
        config: base.join("config/untitled"),
    };
    for root in [&roots.state, &roots.config] {
        fs::create_dir_all(root)?;
        fs::write(root.join("excluded"), b"original")?;
    }
    Ok((temp, roots))
}

fn contents() -> Contents {
    Contents {
        files: BTreeMap::from([
            ("state/rune-font.json".into(), b"{}".to_vec()),
            ("data/ime-dictionary.tsv".into(), b"words".to_vec()),
            ("config/ed/".into(), vec![]),
        ]),
        app: String::new(),
        filekey: String::new(),
        created: String::new(),
    }
}

#[test]
fn planning_is_read_only_and_commit_replaces_whole_directories() -> Result<()> {
    let (_temp, roots) = setup()?;
    let plan = Plan::new(&roots)?;
    assert!(!roots.data.parent().unwrap().exists());
    assert!(!plan.journal().exists());
    let paths = plan.paths();
    assert_eq!(paths.len(), 3);
    assert_eq!(paths[0].1.as_ref().unwrap().file_name(), paths[2].1.as_ref().unwrap().file_name());
    assert!(paths[1].1.is_none());
    plan.apply(&contents())?;
    recover(&roots)?;
    for (root, retired) in paths {
        assert!(!root.join("excluded").exists());
        if let Some(old) = retired {
            assert_eq!(fs::read(old.join("excluded"))?, b"original");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(root.metadata()?.permissions().mode() & 0o077, 0);
        }
    }
    assert_eq!(fs::read(roots.state.join("rune-font.json"))?, b"{}");
    assert_eq!(fs::read(roots.data.join("ime-dictionary.tsv"))?, b"words");
    assert!(roots.config.join("ed").is_dir());
    Ok(())
}

#[test]
fn coincident_roots_share_one_new_tree_and_one_retirement() -> Result<()> {
    let (_temp, mut roots) = setup()?;
    let unrelated = roots.config.clone();
    roots.data = roots.state.clone();
    roots.config = roots.state.clone();
    let plan = Plan::new(&roots)?;
    assert_eq!(plan.paths().len(), 1);
    plan.apply(&contents())?;
    assert_eq!(fs::read_dir(roots.state)?.count(), 3);
    assert_eq!(fs::read(unrelated.join("excluded"))?, b"original");
    Ok(())
}

#[test]
fn no_clobber_even_if_destination_appears_after_planning() -> Result<()> {
    let (_temp, roots) = setup()?;
    let plan = Plan::new(&roots)?;
    let old = plan.paths().remove(0).1.unwrap();
    fs::create_dir(&old)?;
    assert!(plan.apply(&contents()).is_err());
    assert!(rename(&roots.state, &old).is_err());
    assert!(roots.state.join("excluded").exists());
    Ok(())
}

#[test]
fn failure_during_last_install_reverses_all_switches() -> Result<()> {
    let (_temp, roots) = setup()?;
    let plan = Plan::new(&roots)?;
    let mut stages = plan.stage(&contents().files)?;
    stages.pop().unwrap().close()?;
    assert_eq!(plan.commit().unwrap_err().kind(), ErrorKind::NotFound);
    assert!(!plan.journal().exists());
    assert!(!roots.data.exists());
    for root in [roots.state, roots.config] {
        assert_eq!(fs::read(root.join("excluded"))?, b"original");
    }
    Ok(())
}

#[test]
fn startup_recovers_between_renames_and_after_install() -> Result<()> {
    for stop in 0..=5 {
        let (_temp, roots) = setup()?;
        let plan = Plan::new(&roots)?;
        for stage in plan.stage(&contents().files)? {
            let _ = stage.keep();
        }
        assert!(plan.journal().exists());
        let mut operations = Vec::new();
        for (root, retired) in plan.paths() {
            if let Some(old) = retired {
                operations.push((root.clone(), old));
            }
            operations.push((root.with_file_name(plan.token()), root));
        }
        for (from, to) in operations.into_iter().take(stop) {
            rename(&from, &to)?;
        }
        recover(&roots)?;
        recover(&roots)?;
        assert!(!plan.journal().exists());
        for (root, _) in plan.paths() {
            assert!(!root.with_file_name(plan.token()).exists());
        }
        assert!(!roots.data.exists());
        for root in [roots.state, roots.config] {
            assert_eq!(fs::read(root.join("excluded"))?, b"original");
        }
    }
    Ok(())
}

#[test]
fn recovery_preserves_unmarked_directories_and_removes_partial_plaintext() -> Result<()> {
    let (_temp, roots) = setup()?;
    let plan = Plan::new(&roots)?;
    let mut data = contents();
    data.files
        .insert("config/ed/skills/book/assets/image.png".into(), vec![1, 2, 3]);
    for stage in plan.stage(&data.files)? {
        let _ = stage.keep();
    }
    let stage = roots.state.with_file_name(plan.token());
    fs::write(stage.join("session.sqlite"), "partial")?;
    let unrelated = roots.data.with_file_name(plan.token());
    remove_file(unrelated.join(plan.token()))?;
    fs::write(unrelated.join("keep"), "private")?;
    recover(&roots)?;
    assert!(!stage.exists());
    assert!(!roots.config.with_file_name(plan.token()).exists());
    assert_eq!(fs::read(unrelated.join("keep"))?, b"private");
    Ok(())
}

#[test]
fn interrupted_cleanup_does_not_delete_unrecognized_files() -> Result<()> {
    let (_temp, roots) = setup()?;
    let plan = Plan::new(&roots)?;
    for stage in plan.stage(&contents().files)? {
        let _ = stage.keep();
    }
    let stage = roots.state.with_file_name(plan.token());
    let extra = stage.join("unrelated.md");
    fs::write(&extra, "keep")?;
    assert!(recover(&roots).is_err());
    assert_eq!(fs::read(&extra)?, b"keep");
    assert!(plan.journal().exists());
    fs::rename(extra, roots.state.join("saved.md"))?;
    recover(&roots)?;
    assert!(!stage.exists());
    assert_eq!(fs::read(roots.state.join("saved.md"))?, b"keep");
    Ok(())
}

#[test]
fn forged_journal_cannot_redirect_recovery() -> Result<()> {
    let (temp, roots) = setup()?;
    let mut plan = Plan::new(&roots)?;
    plan.roots[1] = temp.path().join("unrelated/untitled");
    fs::create_dir_all(&plan.roots[1])?;
    let marker = plan.roots[1].join(plan.token());
    fs::write(&marker, b"untouched")?;
    plan.publish()?;
    assert!(recover(&roots).is_err());
    assert_eq!(fs::read(marker)?, b"untouched");
    Ok(())
}

#[test]
fn refuses_nested_and_linked_roots() -> Result<()> {
    let (_temp, mut roots) = setup()?;
    roots.data = roots.state.join("nested/untitled");
    assert!(Plan::new(&roots).is_err());
    #[cfg(unix)]
    {
        roots.data = roots.state.with_file_name("alias/untitled");
        symlink(&roots.config, roots.data.parent().unwrap())?;
        assert!(Plan::new(&roots).is_err());
    }
    Ok(())
}
