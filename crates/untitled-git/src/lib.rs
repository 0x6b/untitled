//! Read-only Git inspection for a single saved manuscript.
//! The caller supplies the tab's path, never a path selected by the model.

use std::{
    fs, io,
    path::{Path, PathBuf},
    str,
};

use gix::{ObjectId, Repository, bstr::ByteSlice, index::entry::Flags};
use imara_diff::{Algorithm, BasicLineDiffPrinter, Diff, InternedInput};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("save the manuscript first")]
    Unsaved,
    #[error("expected a regular file in a worktree")]
    NotFile,
    #[error("no current branch with a commit")]
    NoBranch,
    #[error("another Git operation is in progress")]
    Busy,
    #[error("unmerged index entries")]
    Conflict,
    #[error("manuscript not tracked in HEAD")]
    Untracked,
    #[error("manuscript has staged changes")]
    Staged,
    #[error("cannot verify the worktree's staging area through an alternate index")]
    AlternateIndex,
    #[error("special index flags on manuscript")]
    SpecialIndexEntry,
    #[error("expected UTF-8 text without NUL bytes")]
    NotText,
    #[error("unchanged since HEAD")]
    Unchanged,
    #[error(transparent)]
    Git(#[from] gix::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: Option<String>,
    pub email: Option<String>,
}

/// Local confirmation data. Only `diff` is intended for a future model request.
/// Equality includes the exact saved bytes, even when the printed diff is ambiguous.
#[derive(Debug, PartialEq, Eq)]
pub struct Proposal {
    pub worktree: PathBuf,
    pub git_dir: PathBuf,
    pub path: PathBuf,
    pub branch: String,
    pub head: ObjectId,
    pub author: Identity,
    pub committer: Identity,
    pub diff: String,
    /// Known requirements that prevent treating the raw diff as commit-ready.
    /// An empty list is not authorization to write.
    pub preview_only: Vec<Requirement>,
    saved: Vec<u8>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Requirement {
    Identity,
    Signing,
    Hooks,
    AttributesOrConversion,
}

struct Manuscript {
    repo: Repository,
    root: PathBuf,
    path: PathBuf,
}

impl Manuscript {
    fn open(file: &Path) -> Result<Self, Error> {
        if !file.symlink_metadata()?.is_file() {
            return Err(Error::NotFile);
        }
        let file = file.canonicalize()?;
        let repo = gix::discover_opts(
            file.parent().ok_or(Error::NotFile)?,
            Default::default(),
            gix::open::Options::default()
                .strict_config(true)
                .bail_if_untrusted(true),
        )?;
        let root = repo.workdir().ok_or(Error::NotFile)?.canonicalize()?;
        let path = file
            .strip_prefix(&root)
            .map_err(|_| Error::NotFile)?
            .to_owned();
        Ok(Self { repo, root, path })
    }
}

/// Reopen on each request. Compare a fresh result to the original before any
/// future confirmation; this is a snapshot, not a lock against concurrent Git.
pub fn inspect(file: &Path, unsaved: bool) -> Result<Proposal, Error> {
    if unsaved {
        return Err(Error::Unsaved);
    }
    let Manuscript { repo, root, path } = Manuscript::open(file)?;
    if repo.state().is_some() || repo.git_dir().join("index.lock").try_exists()? {
        return Err(Error::Busy);
    }
    let head = repo.head()?;
    let branch = head
        .referent_name()
        .and_then(|name| name.as_bstr().strip_prefix(b"refs/heads/"))
        .ok_or(Error::NoBranch)?;
    let branch = text(branch)?.to_owned();
    let head = head.id().ok_or(Error::NoBranch)?.detach();
    let tree = repo.find_commit(head)?.tree()?;
    let entry = tree.lookup_entry_by_path(&path)?.ok_or(Error::Untracked)?;
    if !entry.mode().is_blob() {
        return Err(Error::NotFile);
    }
    if repo.index_path() != repo.git_dir().join("index") {
        return Err(Error::AlternateIndex);
    }
    let index = repo.open_index()?;
    if index.entries().iter().any(|e| e.stage_raw() != 0) {
        return Err(Error::Conflict);
    }
    let key = gix::path::to_unix_separators_on_windows(gix::path::into_bstr(path.as_path())?);
    let staged = index.entry_by_path(&key).ok_or(Error::Staged)?;
    if staged.id != entry.object_id() || staged.mode.to_tree_entry_mode() != Some(entry.mode()) {
        return Err(Error::Staged);
    }
    if staged
        .flags
        .intersects(Flags::INTENT_TO_ADD | Flags::SKIP_WORKTREE | Flags::ASSUME_VALID)
    {
        return Err(Error::SpecialIndexEntry);
    }

    let blob = repo.find_blob(entry.object_id())?;
    let before = text(&blob.data)?;
    let saved = fs::read(root.join(&path))?;
    let after = text(&saved)?;
    if before == after {
        return Err(Error::Unchanged);
    }
    let input = InternedInput::new(before, after);
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    let diff = diff
        .unified_diff(
            &BasicLineDiffPrinter(&input.interner),
            Default::default(),
            &input,
        )
        .to_string();

    let author = identity(&repo, "author", repo.author().transpose()?)?;
    let committer = identity(&repo, "committer", repo.committer().transpose()?)?;
    let preview_only = requirements(&repo, &root, &path, [&author, &committer])?;
    Ok(Proposal {
        worktree: root,
        git_dir: repo.git_dir().canonicalize()?,
        path,
        branch,
        head,
        author,
        committer,
        diff,
        preview_only,
        saved,
    })
}

fn requirements(
    repo: &Repository,
    root: &Path,
    path: &Path,
    identities: [&Identity; 2],
) -> Result<Vec<Requirement>, Error> {
    let mut preview_only = Vec::new();
    if identities
        .iter()
        .any(|id| id.name.is_none() || id.email.is_none())
    {
        preview_only.push(Requirement::Identity);
    }
    let config = repo.config_snapshot();
    if config.try_boolean("commit.gpgSign")? == Some(true) {
        preview_only.push(Requirement::Signing);
    }
    let hooks = repo.common_dir().join("hooks");
    if config.string("core.hooksPath").is_some()
        || config.plumbing().sections_by_name("hook").is_some()
        || (hooks.try_exists()?
            && fs::read_dir(hooks)?
                .any(|e| !e.is_ok_and(|e| e.file_name().to_string_lossy().ends_with(".sample"))))
    {
        preview_only.push(Requirement::Hooks);
    }
    // Do not run filters. Without Git's attribute stack, err on the side of preview.
    if config.string("core.attributesFile").is_some()
        || config.plumbing().sections_by_name("filter").is_some()
        || config.string("core.autocrlf").is_some()
            && config.boolean("core.autocrlf") != Some(false)
        || repo.common_dir().join("info/attributes").try_exists()?
        || path.ancestors().skip(1).any(|dir| {
            root.join(dir)
                .join(".gitattributes")
                .try_exists()
                .unwrap_or(true)
        })
    {
        preview_only.push(Requirement::AttributesOrConversion);
    }
    Ok(preview_only)
}

fn text(bytes: &[u8]) -> Result<&str, Error> {
    str::from_utf8(bytes)
        .ok()
        .filter(|s| !s.contains('\0'))
        .ok_or(Error::NotText)
}

fn identity(
    repo: &Repository,
    role: &str,
    signature: Option<gix::actor::SignatureRef<'_>>,
) -> Result<Identity, Error> {
    // gix returns no signature at all when only one field is configured.
    let config = repo.config_snapshot();
    let field = |key: &str, value: Option<&[u8]>| {
        let configured = config
            .string(format!("{role}.{key}").as_str())
            .or_else(|| config.string(format!("user.{key}").as_str()));
        value
            .or_else(|| configured.as_ref().map(|s| s.as_bytes()))
            .map(text)
            .transpose()
            .map(|s| {
                s.map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
            })
    };
    Ok(Identity {
        name: field("name", signature.as_ref().map(|s| s.name.as_bytes()))?,
        email: field("email", signature.as_ref().map(|s| s.email.as_bytes()))?,
    })
}

#[derive(Debug, PartialEq, Eq)]
pub struct Revision {
    pub id: ObjectId,
    pub subject: String,
}

/// Newest first, comparing each commit with its first parent at the same path.
/// Stop at creation rather than following renames or an earlier, deleted file.
pub fn history(file: &Path, limit: usize) -> Result<Vec<Revision>, Error> {
    let Manuscript { repo, path, .. } = Manuscript::open(file)?;
    let mut commit = repo.head_commit()?;
    let lookup = |commit: &gix::Commit<'_>| -> gix::Result<_> {
        Ok(commit
            .tree()?
            .lookup_entry_by_path(&path)?
            .filter(|e| e.mode().is_blob())
            .map(|e| (e.object_id(), e.mode())))
    };
    let mut current = lookup(&commit)?.ok_or(Error::Untracked)?;
    let mut revisions = Vec::new();
    while revisions.len() < limit {
        let parent = commit
            .parent_ids()
            .next()
            .map(|id| repo.find_commit(id))
            .transpose()?;
        let previous = parent.as_ref().map(lookup).transpose()?.flatten();
        if previous != Some(current) {
            revisions.push(Revision {
                id: commit.id,
                subject: commit
                    .message_raw()?
                    .lines()
                    .next()
                    .unwrap_or_default()
                    .to_str_lossy()
                    .into_owned(),
            });
        }
        let (Some(parent), Some(previous)) = (parent, previous) else {
            break;
        };
        commit = parent;
        current = previous;
    }
    Ok(revisions)
}
