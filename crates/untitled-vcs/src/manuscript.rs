use std::{
    fmt,
    fs::{OpenOptions, create_dir_all, read, read_dir},
    io::{self, Write},
    path::{Path, PathBuf},
    str,
};

use dunce::simplified;
use gix::{
    Commit, ObjectId, Repository,
    actor::SignatureRef,
    bstr::ByteSlice,
    discover_opts, index,
    index::entry::Flags,
    lock, objs,
    open::Options,
    path::{into_bstr, to_unix_separators_on_windows},
    refs::{log::Line, store::WriteReflog},
};
use imara_diff::{Algorithm, Diff, InternedInput, Interner, Token, UnifiedDiffPrinter};

use crate::{
    JjProposal,
    provider::{Provider, checkout},
};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Git operations are disabled in a jj workspace")]
    JjWorkspace,
    #[error("Cannot review this jj workspace: {0}")]
    Jj(String),
    #[error("Check jj status and git status before retrying: {0}")]
    JjPublish(String),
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
    #[error("no changes to the manuscript")]
    Unchanged,
    #[error("repository or manuscript changed; review again")]
    Changed,
    #[error("preview only: check Git identity, signing, hooks and conversion settings")]
    PreviewOnly,
    #[error("check the name, email and commit message")]
    InvalidInput,
    #[error("recorded {0}, but index update failed; check git status before continuing")]
    IndexFailed(ObjectId),
    #[error("recorded {0}, but HEAD reflog update failed")]
    ReflogFailed(ObjectId),
    #[error("{}", git_notice(.0))]
    Git(#[from] gix::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

fn git_notice(error: &gix::Error) -> String {
    let message = error.to_string();
    if cfg!(windows) && error.is_permission_denied() {
        return wsl_notice(&message).unwrap_or(message);
    }
    message
}

// gix reports the canonical checkout (not necessarily the file's parent) only in
// the diagnostic. Use it for display only, never to authorize or run a command.
fn wsl_notice(message: &str) -> Option<String> {
    let path = message
        .strip_prefix("The git directory at \"")?
        .strip_suffix("\" is considered unsafe as it's not owned by the current user.")?;
    let unc = path.strip_prefix(r"\\?\UNC\").or_else(|| path.strip_prefix(r"\\"))?;
    let (host, _) = unc.split_once('\\')?;
    if !host.eq_ignore_ascii_case("wsl.localhost") && !host.eq_ignore_ascii_case("wsl$") {
        return None;
    }
    Some(format!(
        "Windows cannot verify WSL ownership. Only if you trust this repository, add this path to Windows Git’s global safe.directory: //{}",
        unc.replace('\\', "/")
    ))
}

#[test]
fn wsl_ownership_notice_shows_only_the_reported_checkout() {
    let notice = |path: &str| {
        wsl_notice(&format!(
            "The git directory at \"{path}\" is considered unsafe as it's not owned by the current user."
        ))
    };
    assert!(
        notice(r"\\?\UNC\wsl.localhost\Ubuntu\home\原稿 A")
            .unwrap()
            .ends_with("//wsl.localhost/Ubuntu/home/原稿 A")
    );
    assert!(notice(r"\\wsl$\Debian\book").unwrap().ends_with("//wsl$/Debian/book"));
    assert!(notice(r"\\wsl.localhost.example\Ubuntu\book").is_none());
    assert!(notice(r"C:\book").is_none());
    assert!(wsl_notice("Permission denied").is_none());
}

#[derive(Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: Option<String>,
    pub email: Option<String>,
}

/// Local confirmation data. Only `diff` may leave the application.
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
        let dir = file.parent().ok_or(Error::NotFile)?;
        if let Some((Provider::Jj, _)) = checkout(dir)? {
            return Err(Error::JjWorkspace);
        }
        let repo = discover(dir)?;
        let root = repo.workdir().ok_or(Error::NotFile)?.canonicalize()?;
        let path = file.strip_prefix(&root).map_err(|_| Error::NotFile)?.to_owned();
        Ok(Self { repo, root, path })
    }
}

pub(super) fn discover(directory: &Path) -> Result<Repository, Error> {
    let options = Options::default();
    #[cfg(feature = "test-support")]
    let options = if crate::test_support::isolated(directory) {
        Options::isolated()
    } else {
        options
    };
    Ok(discover_opts(
        // Match gitdir includes against ordinary Windows paths, without the verbatim prefix.
        simplified(directory),
        Default::default(),
        options
            .strict_config(true)
            .bail_if_untrusted(true)
            // Always build the new tree from the actual parent, even if a
            // replacement changes only paths outside the preview.
            .config_overrides(["core.useReplaceRefs=false"]),
    )?)
}

pub fn inspect(file: &Path, unsaved: bool) -> Result<Proposal, Error> {
    if unsaved {
        return Err(Error::Unsaved);
    }
    let manuscript = Manuscript::open(file)?;
    if manuscript.repo.git_dir().join("index.lock").try_exists()? {
        return Err(Error::Busy);
    }
    snapshot(manuscript)
}

pub enum Review {
    Git(Proposal),
    Jj(JjProposal),
}

pub fn review(file: &Path, unsaved: bool) -> Result<Review, Error> {
    match inspect(file, unsaved) {
        Err(Error::JjWorkspace) => JjProposal::inspect(file).map(Review::Jj),
        result => result.map(Review::Git),
    }
}

impl Review {
    pub fn diff(&self) -> &str {
        match self {
            Self::Git(p) => &p.diff,
            Self::Jj(p) => &p.diff,
        }
    }

    pub fn matches_text(&self, text: &str) -> bool {
        match self {
            Self::Git(p) => p.matches_text(text),
            Self::Jj(p) => p.matches_text(text),
        }
    }

    pub fn ready(&self) -> bool {
        match self {
            Self::Git(p) => p.preview_only.is_empty(),
            Self::Jj(p) => p.preview_only.is_none(),
        }
    }
}

struct DiffPrinter<'a>(&'a Interner<&'a str>);

impl DiffPrinter<'_> {
    fn line(&self, mut out: impl fmt::Write, prefix: char, token: Token) -> fmt::Result {
        let line = self.0[token];
        write!(out, "{prefix}{line}")?;
        if !line.ends_with('\n') {
            writeln!(out, "\n\\ No newline at end of file")?;
        }
        Ok(())
    }
}

impl UnifiedDiffPrinter for DiffPrinter<'_> {
    fn display_header(
        &self,
        mut out: impl fmt::Write,
        before: u32,
        after: u32,
        removed: u32,
        added: u32,
    ) -> fmt::Result {
        writeln!(out, "@@ -{},{removed} +{},{added} @@", before + 1, after + 1)
    }

    fn display_context_token(&self, out: impl fmt::Write, token: Token) -> fmt::Result {
        self.line(out, ' ', token)
    }

    fn display_hunk(
        &self,
        mut out: impl fmt::Write,
        before: &[Token],
        after: &[Token],
    ) -> fmt::Result {
        for (prefix, lines) in [('-', before), ('+', after)] {
            for &token in lines {
                self.line(&mut out, prefix, token)?;
            }
        }
        Ok(())
    }
}

fn snapshot(manuscript: Manuscript) -> Result<Proposal, Error> {
    let Manuscript { repo, root, path } = manuscript;
    if repo.state().is_some() {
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
    let key = to_unix_separators_on_windows(into_bstr(path.as_path())?);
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
    let saved = read(root.join(&path))?;
    let diff = unified(before, text(&saved)?)?;

    let author = identity(&repo, "author", repo.author().transpose()?)?;
    let committer = identity(&repo, "committer", repo.committer().transpose()?)?;
    let preview_only = requirements(&repo, &root, &path, &index, [&author, &committer])?;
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

pub(super) fn unified(before: &str, after: &str) -> Result<String, Error> {
    if before == after {
        return Err(Error::Unchanged);
    }
    let input = InternedInput::new(before, after);
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    Ok(diff
        .unified_diff(&DiffPrinter(&input.interner), Default::default(), &input)
        .to_string())
}

impl Proposal {
    pub fn matches_text(&self, text: &str) -> bool {
        self.saved == text.as_bytes()
    }

    pub fn record(&self, file: &Path, unsaved: bool, message: &str) -> Result<ObjectId, Error> {
        use gix::{
            actor::Signature,
            date::Time,
            lock::acquire::Fail,
            refs::transaction::{PreviousValue, RefEdit},
        };
        if unsaved {
            return Err(Error::Unsaved);
        }
        if !self.preview_only.is_empty() {
            return Err(Error::PreviewOnly);
        }
        let time = Time::now_local_or_utc();
        let signature = |id: &Identity| {
            let name = id.name.as_deref().ok_or(Error::PreviewOnly)?;
            let email = id.email.as_deref().ok_or(Error::PreviewOnly)?;
            if [name, email]
                .iter()
                .any(|s| s.is_empty() || s.contains(['<', '>']) || s.chars().any(char::is_control))
            {
                return Err(Error::InvalidInput);
            }
            Ok(Signature { name: name.into(), email: email.into(), time })
        };
        let author = signature(&self.author)?;
        let committer = signature(&self.committer)?;
        let message = message.trim();
        if message.is_empty() || message.contains('\0') {
            return Err(Error::InvalidInput);
        }

        let lock = |resource| {
            lock::File::acquire(
                self.git_dir.join(resource),
                Fail::Immediately,
                None,
                Default::default(),
                None,
            )
            .map_err(|_| Error::Busy)
        };
        let mut pending = lock("index")?;
        let _head = lock("HEAD")?;
        let manuscript = Manuscript::open(file)?;
        let repo = manuscript.repo.clone();
        if snapshot(manuscript)? != *self {
            return Err(Error::Changed);
        }

        let mut index = repo.open_index()?;
        index.verify_integrity()?;
        // Advancing the index timestamp must not hide a same-size edit to a
        // different file made during the original index's timestamp tick.
        let timestamp = index.timestamp();
        for other in index.entries_mut() {
            if other.stat.is_racy(timestamp, Default::default()) {
                other.stat.size = 0;
                other.flags.remove(Flags::UPTODATE);
            }
        }
        let key = to_unix_separators_on_windows(into_bstr(self.path.as_path())?);
        let entry = index
            .entry_mut_by_path_and_stage(&key, Default::default())
            .ok_or(Error::Staged)?;
        let blob = repo.write_blob(&self.saved)?.detach();
        entry.id = blob;
        entry.stat = Default::default();
        let mut tree = repo.find_commit(self.head)?.tree()?.edit()?;
        tree.upsert(
            key.as_bstr(),
            entry.mode.to_tree_entry_mode().ok_or(Error::NotFile)?.kind(),
            blob,
        )?;
        let commit = objs::Commit {
            tree: tree.write()?.detach(),
            parents: [self.head].into_iter().collect(),
            author,
            committer,
            message: format!("{message}\n").into(),
            encoding: None,
            extra_headers: Default::default(),
        };
        let id = repo.write_object(&commit)?.detach();
        index.write_to(&mut pending, Default::default())?;
        pending.with_mut(|f| f.sync_all())?;

        // Never follow a retargeted HEAD or create a deleted branch. Publish the
        // prepared index only after the branch compare-and-swap succeeds.
        if snapshot(Manuscript::open(file)?)? != *self {
            return Err(Error::Changed);
        }
        let branch = repo
            .head()?
            .referent_name()
            .filter(|n| n.as_bstr() == format!("refs/heads/{}", self.branch).as_bytes())
            .ok_or(Error::Changed)?
            .to_owned();
        // Editing the branch directly avoids dereferencing a retargeted HEAD,
        // but gix then logs only the branch. Keep HEAD.lock through both logs.
        let log = Line {
            previous_oid: self.head,
            new_oid: id,
            signature: commit.committer,
            message: format!("commit: {}", message.lines().next().unwrap()).into(),
        };
        let mut line = Vec::new();
        let head_log = if repo.refs.write_reflog == WriteReflog::Disable {
            None
        } else {
            log.write_to(&mut line)?;
            let logs = self.git_dir.join("logs");
            create_dir_all(&logs)?;
            Some(OpenOptions::new().create(true).append(true).open(logs.join("HEAD"))?)
        };
        let edit = RefEdit::update(
            branch,
            id,
            PreviousValue::MustExistAndMatch(self.head.into()),
            log.message,
        );
        repo.edit_references_as([edit], Some(log.signature.to_ref(&mut Default::default())))?;
        let logged = head_log.map(|mut file| file.write_all(&line)).transpose();
        pending.commit().map_err(|_| Error::IndexFailed(id))?;
        logged.map_err(|_| Error::ReflogFailed(id))?;
        Ok(id)
    }
}

fn requirements(
    repo: &Repository,
    root: &Path,
    path: &Path,
    index: &index::File,
    identities: [&Identity; 2],
) -> Result<Vec<Requirement>, Error> {
    let mut preview_only = Vec::new();
    if identities.iter().any(|id| id.name.is_none() || id.email.is_none()) {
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
            && read_dir(hooks)?
                .any(|e| !e.is_ok_and(|e| e.file_name().to_string_lossy().ends_with(".sample"))))
    {
        preview_only.push(Requirement::Hooks);
    }
    // A missing worktree attributes file can still be read from the index.
    // Check locations only: never instantiate a filter pipeline.
    if config.string("core.attributesFile").is_some()
        || repo
            .attribute_global_paths()?
            .iter()
            .any(|p| p.try_exists().unwrap_or(true))
        || config.plumbing().sections_by_name("filter").is_some()
        || config.string("core.autocrlf").is_some()
            && config.boolean("core.autocrlf") != Some(false)
        || repo.common_dir().join("info/attributes").try_exists()?
        || path.ancestors().skip(1).any(|dir| {
            let attributes = dir.join(".gitattributes");
            root.join(&attributes).try_exists().unwrap_or(true)
                || into_bstr(attributes.as_path()).map_or(true, |key| {
                    index.entry_by_path(&to_unix_separators_on_windows(key)).is_some()
                })
        })
    {
        preview_only.push(Requirement::AttributesOrConversion);
    }
    Ok(preview_only)
}

pub(super) fn text(bytes: &[u8]) -> Result<&str, Error> {
    str::from_utf8(bytes)
        .ok()
        .filter(|s| !s.contains('\0'))
        .ok_or(Error::NotText)
}

fn identity(
    repo: &Repository,
    role: &str,
    signature: Option<SignatureRef<'_>>,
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
            .map(|s| s.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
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
    let lookup = |commit: &Commit<'_>| -> gix::Result<_> {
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
