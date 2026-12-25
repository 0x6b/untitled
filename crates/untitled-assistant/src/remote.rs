//! Owner-side operations for an authenticated peer and a checked, saved manuscript.
use std::{
    cell::OnceCell,
    collections::VecDeque,
    io::{Error, Result},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

mod turns;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

use rmcp::model::ElicitationAction;
use untitled_app::editor::{archive::project_files, is_markdown};
use untitled_vcs::{JjProposal, Review, inspect};
use untitled_workspace::{AssistantReply, RepositoryReply, Request};
use uuid::Uuid;

struct Pending {
    root: PathBuf,
    path: PathBuf,
    peer: String,
    token: String,
    created: Instant,
    message: String,
    proposal: Review,
}

// Each snapshot owns the saved bytes. Bound abandoned reviews across workers.
static PENDING: Mutex<VecDeque<Pending>> = Mutex::new(VecDeque::new());

/// Run on the owner's worker, never on the UI thread. Only `commit` can record a change.
pub fn handle(
    db: &Path,
    root: &Path,
    path: &Path,
    peer: &str,
    request: Request,
) -> Result<AssistantReply> {
    match request {
        Request::Ed(args) => {
            return turns::request(db, root, path, peer, args).map(AssistantReply::Ed);
        }
        Request::Review(args) => repository(
            root,
            path,
            peer,
            &args.commit.message,
            Operation::Review { preview_only: args.preview_only },
        ),
        Request::Commit(args) => repository(
            root,
            path,
            peer,
            &args.commit.message,
            Operation::Commit { token: &args.token, decision: Some(args.decision) },
        ),
        _ => Err(Error::other("Unknown tool.")),
    }
    .map(AssistantReply::Repository)
}

// Match editor::owner's saved_file policy. Walk once per locked snapshot,
// including on acceptance: visibility can change without changing the jj tree.
fn project_visibility(root: &Path) -> impl Fn(&Path) -> Option<PathBuf> + '_ {
    let files = OnceCell::new();
    move |path| {
        let relative = path.strip_prefix(root).ok()?;
        if !is_markdown(relative)
            || !relative.iter().all(|part| {
                part.to_str().is_some_and(|s| {
                    !s.contains([':', '\\'])
                        && !s.contains(char::is_control)
                        && !s.starts_with('.')
                        && !s.ends_with(['.', ' '])
                })
            })
            || !files.get_or_init(|| project_files(root)).contains(path)
        {
            return None;
        }
        let meta = path.symlink_metadata().ok()?;
        #[cfg(unix)]
        if MetadataExt::nlink(&meta) != 1 {
            return None;
        }
        (meta.is_file() && meta.len() <= 2 * 1024 * 1024 && path.canonicalize().ok()? == path)
            .then(|| relative.to_owned())
    }
}

enum Operation<'a> {
    Review { preview_only: bool },
    Commit { token: &'a str, decision: Option<ElicitationAction> },
}

fn reply(display: impl Into<String>, token: Option<String>) -> Result<RepositoryReply> {
    Ok(RepositoryReply { display: display.into(), token })
}

fn required<'a>(field: &str, value: &'a str) -> Result<&'a str> {
    let value = value.trim();
    if value.is_empty() || value.contains('\0') {
        return Err(Error::other(format!("Invalid {field}.")));
    }
    Ok(value)
}

fn repository(
    root: &Path,
    path: &Path,
    peer: &str,
    message: &str,
    operation: Operation<'_>,
) -> Result<RepositoryReply> {
    let same = |p: &Pending| p.peer == peer && p.root == root && p.path == path;
    match operation {
        Operation::Review { preview_only } => {
            let message = required("message", message)?;
            let proposal = match inspect(path, false) {
                Err(untitled_vcs::Error::JjWorkspace) => {
                    JjProposal::inspect_project(path, &project_visibility(root)).map(Review::Jj)
                }
                result => result.map(Review::Git),
            }
            .map_err(|e| vcs_error(&e))?;
            let file = path
                .strip_prefix(root)
                .map_err(|_| Error::other("Invalid manuscript."))?;
            let (provider, preview) = match &proposal {
                Review::Git(_) => ("Git", None),
                Review::Jj(p) => ("jj", p.preview_only),
            };
            let display =
                format!("{provider} · {file:?}\nMessage: {message}\n\n{}", proposal.diff());
            let mut pending = PENDING.lock().unwrap();
            pending.retain(|p| !same(p));
            if preview_only {
                return reply(format!("Preview only · Form approval unavailable\n{display}"), None);
            }
            if !proposal.ready() || preview.is_some() {
                let reason =
                    preview.unwrap_or("Check Git identity, signing, hooks and conversions.");
                return reply(format!("Preview only · {reason}\n{display}"), None);
            }
            if pending.len() >= 32 {
                pending.pop_front();
            }
            let token = Uuid::new_v4().to_string();
            pending.push_back(Pending {
                root: root.into(),
                path: path.into(),
                peer: peer.into(),
                token: token.clone(),
                created: Instant::now(),
                message: message.into(),
                proposal,
            });
            reply(display, Some(token))
        }
        Operation::Commit { token, decision } => {
            let token = required("token", token)?;
            let message = required("message", message)?;
            // Consume before recording, even if validation fails or publication is partial.
            let approved = {
                let mut pending = PENDING.lock().unwrap();
                let index = pending.iter().position(|p| same(p) && p.token == token);
                index
                    .and_then(|i| pending.remove(i))
                    .filter(|p| {
                        p.created.elapsed() < Duration::from_secs(600) && p.message == message
                    })
                    .ok_or_else(|| Error::other("Invalid or expired approval. Review again."))?
            };
            match decision {
                Some(ElicitationAction::Accept) => (),
                Some(ElicitationAction::Decline) => return reply("Commit declined.", None),
                Some(ElicitationAction::Cancel) => return reply("Commit cancelled.", None),
                _ => return Err(Error::other("Invalid commit decision.")),
            }
            // Both providers compare the original snapshot under their write locks.
            match approved.proposal {
                Review::Git(p) => {
                    p.record(path, false, &approved.message).map_err(|e| vcs_error(&e))?;
                }
                Review::Jj(p) => p
                    .record_project(path, &approved.message, &project_visibility(root))
                    .map_err(|e| vcs_error(&e))?,
            }
            reply("Committed the manuscript locally.", None)
        }
    }
}

fn vcs_error(error: &untitled_vcs::Error) -> Error {
    use untitled_vcs::Error::*;
    // Backend diagnostics can include owner paths or configuration values.
    match error {
        Git(_) | Jj(_) | Io(_) => Error::other("Check the repository on the owner device."),
        JjPublish(_) => {
            Error::other("Check jj and Git status on the owner device before retrying.")
        }
        _ => Error::other(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    #[cfg(test)]
    use std::fs::create_dir_all;
    #[cfg(all(test, unix))]
    use std::fs::hard_link;
    #[cfg(test)]
    use std::fs::write;
    use std::process::Command;

    use rmcp::model::ElicitationAction::{Accept, Cancel, Decline};
    #[cfg(test)]
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn jj_visibility_is_project_relative_and_rechecked() {
        let dir = tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap().join("book");
        create_dir_all(root.join("chapter")).unwrap();
        let file = root.join("chapter/page.MARKDOWN");
        write(&file, "draft").unwrap();
        let visible = project_visibility(&root);
        assert_eq!(visible(&file), Some(PathBuf::from("chapter/page.MARKDOWN")));
        write(root.join(".ignore"), "chapter/\n").unwrap();
        for name in [".hidden.md", "notes.txt", "../private.md"] {
            write(root.join(name), "private").unwrap();
        }
        let check = project_visibility(&root);
        assert_eq!(check(&file), None);
        for name in [".hidden.md", "notes.txt", "../private.md"] {
            assert_eq!(check(&root.join(name)), None);
        }
        #[cfg(unix)]
        {
            let linked = root.join("linked.md");
            hard_link(root.join("../private.md"), &linked).unwrap();
            assert_eq!(project_visibility(&root)(&linked), None);
        }
    }

    #[test]
    fn approval_binds_peer_file_snapshot_and_message() {
        let dir = untitled_vcs::test_support::git_tempdir();
        let root = dir.path();
        let file = root.join("draft.md");
        let git = |args: &[&str]| {
            let output = Command::new("git")
                .current_dir(root)
                .env("GIT_CONFIG_GLOBAL", root.join("absent"))
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .args(args)
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            String::from_utf8(output.stdout).unwrap()
        };
        git(&["init", "--template=", "-b", "main"]);
        git(&["config", "user.name", "Writer"]);
        git(&["config", "user.email", "writer@example.org"]);
        write(&file, "first\n").unwrap();
        git(&["add", "draft.md"]);
        git(&["commit", "-m", "Initial"]);
        write(&file, "second\n").unwrap();
        let prepare = || {
            let reply =
                repository(root, &file, "a", "Revision", Operation::Review { preview_only: false })
                    .unwrap();
            assert!(reply.display.contains("+second"));
            reply.token.unwrap()
        };
        let accept = |path: &Path, peer: &str, message: &str, token: &str| {
            repository(
                root,
                path,
                peer,
                message,
                Operation::Commit { token, decision: Some(Accept) },
            )
        };
        let commit = |token: &str| accept(&file, "a", "Revision", token);
        for decision in [None, Some(Cancel), Some(Decline)] {
            let token = prepare();
            let valid = decision.is_some();
            let result = repository(
                root,
                &file,
                "a",
                "Revision",
                Operation::Commit { token: &token, decision },
            );
            assert_eq!(result.is_ok(), valid);
            assert!(commit(&token).is_err());
        }
        let altered = prepare();
        assert!(accept(&file, "a", "Override", &altered).is_err());
        assert!(commit(&altered).is_err());
        let stale = prepare();
        write(&file, "third\n").unwrap();
        assert!(commit(&stale).is_err());
        write(&file, "second\n").unwrap();
        assert!(commit(&stale).is_err());
        let old = prepare();
        let current = prepare();
        assert!(commit(&old).is_err());
        assert!(accept(&file, "b", "Revision", &current).is_err());
        assert!(accept(&root.join("other"), "a", "Revision", &current).is_err());
        assert_eq!(git(&["log", "-1", "--format=%s"]).trim(), "Initial");
        commit(&current).unwrap();
        assert!(commit(&current).is_err());
        assert_eq!(git(&["log", "-1", "--format=%s"]).trim(), "Revision");
    }
}
