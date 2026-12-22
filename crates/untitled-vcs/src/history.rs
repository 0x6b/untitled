use std::{
    collections::{HashMap, VecDeque},
    hash::Hash,
    io::{self, Error, ErrorKind},
    path::{Path, PathBuf},
    sync::Arc,
};

use futures::{AsyncReadExt, executor::block_on};
use gix::{ObjectId, bstr::ByteSlice};
use jj_lib::{
    backend::{CommitId, FileId, TreeValue},
    commit::Commit,
    git_backend::GitBackend,
    object_id::ObjectId as _,
    repo::{ReadonlyRepo, Repo},
    repo_path::RepoPathBuf,
};

use crate::{
    jj::Jj,
    manuscript::{discover, text},
    provider::{Provider, checkout},
};

#[derive(Clone, Debug)]
pub struct FileVersion {
    /// Provider and full commit ID, not the mutable jj change ID.
    pub id: String,
    pub label: String,
    pub summary: String,
    /// Committer time in milliseconds since the Unix epoch.
    pub time: i64,
    /// Raw Git SHA-1 blob ID, if available. Never used to select content.
    pub blob: Option<Vec<u8>>,
}

enum Source {
    Git(Box<gix::Repository>, PathBuf),
    Jj(Arc<ReadonlyRepo>, Commit, RepoPathBuf),
}

fn open(path: &Path) -> io::Result<Option<Source>> {
    match path.symlink_metadata() {
        Ok(meta) if meta.is_file() => (),
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let file = path.canonicalize()?;
    let Some(dir) = file.parent() else { return Ok(None) };
    let Some((provider, root)) = checkout(dir)? else {
        return Ok(None);
    };
    let relative = file.strip_prefix(root).map_err(Error::other)?;
    Ok(Some(match provider {
        Provider::Git => {
            let repo = discover(root).map_err(Error::other)?;
            if repo.workdir().map(Path::canonicalize).transpose()?.as_deref() != Some(root) {
                return Err(Error::other("unexpected Git worktree"));
            }
            Source::Git(Box::new(repo), relative.to_owned())
        }
        Provider::Jj => {
            let (repo, commit) = Jj::working_copy_commit(root)
                .ok_or_else(|| Error::other("cannot load jj workspace"))?;
            Source::Jj(
                repo,
                commit,
                RepoPathBuf::from_relative_path(relative).map_err(Error::other)?,
            )
        }
    }))
}

fn git_file(commit: &gix::Commit<'_>, path: &Path) -> io::Result<Option<ObjectId>> {
    Ok(commit
        .tree()
        .and_then(|tree| tree.lookup_entry_by_path(path))
        .map_err(Error::other)?
        .filter(|entry| entry.mode().is_blob())
        .map(|entry| entry.object_id()))
}

fn jj_file(commit: &Commit, path: &RepoPathBuf) -> io::Result<Option<FileId>> {
    let value = block_on(commit.tree().path_value(path)).map_err(Error::other)?;
    Ok(match value.as_resolved() {
        Some(Some(TreeValue::File { id, .. })) => Some(id.clone()),
        _ => None,
    })
}

/// Walk all parents breadth first, stopping each lineage at creation. A merge
/// that takes its content from a parent doesn't introduce another version.
fn walk<I: Eq + Hash, C, F: Eq>(
    head: I,
    count: usize,
    load: impl Fn(&I) -> io::Result<C>,
    lookup: impl Fn(&C, usize) -> io::Result<Option<F>>,
    parents: impl Fn(&C) -> Vec<I>,
    version: impl Fn(&C, &F) -> io::Result<FileVersion>,
    mut emit: impl FnMut(Vec<(usize, FileVersion)>) -> bool,
) -> io::Result<()> {
    let first = load(&head)?;
    let mut files = Vec::new();
    for i in 0..count {
        if let Some(file) = lookup(&first, i)? {
            files.push((i, file));
        }
    }
    // A merge can reach the same commit with different sets of surviving paths.
    let mut seen = HashMap::new();
    let mut queue = VecDeque::from([(first, files)]);
    while let Some((commit, files)) = queue.pop_front() {
        if files.is_empty() {
            continue;
        }
        let mut changed = vec![true; files.len()];
        for id in parents(&commit) {
            let parent = load(&id)?;
            let visited = seen.entry(id).or_insert_with(|| vec![false; count]);
            let mut previous = Vec::new();
            for (changed, (i, file)) in changed.iter_mut().zip(&files) {
                if let Some(old) = lookup(&parent, *i)? {
                    *changed &= &old != file;
                    if !visited[*i] {
                        visited[*i] = true;
                        previous.push((*i, old));
                    }
                }
            }
            if !previous.is_empty() {
                queue.push_back((parent, previous));
            }
        }
        let mut batch = Vec::new();
        for (changed, (i, file)) in changed.into_iter().zip(files) {
            if changed {
                batch.push((i, version(&commit, &file)?));
            }
        }
        if !emit(batch) {
            break;
        }
    }
    Ok(())
}

/// Stream content changes at this exact path from HEAD or the recorded jj @.
/// Return false from `emit` to stop. Untracked files have no versions.
pub fn file_history(path: &Path, mut emit: impl FnMut(FileVersion) -> bool) -> io::Result<()> {
    project_history([path.to_owned()], |batch| batch.into_iter().all(|(_, v)| emit(v)))
}

/// Traverse each checkout once, reporting the paths changed together in a commit.
pub fn project_history(
    paths: impl IntoIterator<Item = PathBuf>,
    mut emit: impl FnMut(Vec<(PathBuf, FileVersion)>) -> bool,
) -> io::Result<()> {
    let mut groups = HashMap::<PathBuf, Vec<PathBuf>>::new();
    for path in paths {
        match path.symlink_metadata() {
            Ok(meta) if meta.is_file() => (),
            Ok(_) => continue,
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
        let file = path.canonicalize()?;
        if let Some((_, root)) = file.parent().map(checkout).transpose()?.flatten() {
            groups.entry(root.to_owned()).or_default().push(file);
        }
    }
    for (root, mut paths) in groups {
        paths.sort();
        paths.dedup();
        let mut running = true;
        let mut report = |batch: Vec<(usize, FileVersion)>| {
            running = emit(batch.into_iter().map(|(i, v)| (paths[i].clone(), v)).collect());
            running
        };
        let relative: Vec<_> = paths.iter().map(|p| p.strip_prefix(&root).unwrap()).collect();
        match open(&paths[0])? {
            None => Ok(()),
            Some(Source::Git(repo, _)) => {
                let Some(head) = repo.head().map_err(Error::other)?.id() else { continue };
                let shallow = repo.shallow_commits().map_err(Error::other)?;
                walk(
                    head.detach(),
                    paths.len(),
                    |id| repo.find_commit(*id).map_err(Error::other),
                    |commit, i| git_file(commit, relative[i]),
                    |commit| {
                        if shallow.as_ref().is_some_and(|ids| ids.contains(&commit.id)) {
                            Vec::new()
                        } else {
                            commit.parent_ids().map(|id| id.detach()).collect()
                        }
                    },
                    |commit, file| {
                        Ok(FileVersion {
                            id: format!("git:{}", commit.id),
                            label: commit.id.to_string()[..8].to_owned(),
                            summary: commit
                                .message_raw()
                                .map_err(Error::other)?
                                .lines()
                                .next()
                                .unwrap_or_default()
                                .to_str_lossy()
                                .into_owned(),
                            time: commit.time().map_err(Error::other)?.seconds.saturating_mul(1000),
                            blob: (file.kind() == gix::hash::Kind::Sha1)
                                .then(|| file.as_bytes().to_vec()),
                        })
                    },
                    &mut report,
                )
            }
            Some(Source::Jj(_, head, _)) => {
                let relative = relative
                    .into_iter()
                    .map(RepoPathBuf::from_relative_path)
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(Error::other)?;
                let git = head.store().backend_impl::<GitBackend>().is_some();
                walk(
                    head.id().clone(),
                    paths.len(),
                    |id| block_on(head.store().get_commit_async(id)).map_err(Error::other),
                    |commit, i| jj_file(commit, &relative[i]),
                    |commit| commit.parent_ids().to_vec(),
                    |commit, file| {
                        let marker = if commit.id() == head.id() { "@ " } else { "" };
                        Ok(FileVersion {
                            id: format!("jj:{}", commit.id()),
                            label: format!("{marker}{:.8}", commit.change_id().reverse_hex()),
                            summary: commit
                                .description()
                                .lines()
                                .next()
                                .unwrap_or_default()
                                .to_owned(),
                            time: commit.committer().timestamp.timestamp.0,
                            blob: (git && file.as_bytes().len() == 20).then(|| file.to_bytes()),
                        })
                    },
                    &mut report,
                )
            }
        }?;
        if !running {
            break;
        }
    }
    Ok(())
}

/// Read the recorded bytes as UTF-8 text, without checkout or worktree filters.
pub fn read_version(path: &Path, version: &FileVersion) -> io::Result<String> {
    read(path, version, false)
}

/// Use Git's first parent or jj's merged parent tree, never the adjacent timeline row.
pub fn read_parent(path: &Path, version: &FileVersion) -> io::Result<String> {
    read(path, version, true)
}

fn read(path: &Path, version: &FileVersion, parent: bool) -> io::Result<String> {
    let missing = || Error::new(ErrorKind::NotFound, "file version unavailable");
    let data = match open(path)?.ok_or_else(missing)? {
        Source::Git(repo, path) => {
            let id = version.id.strip_prefix("git:").ok_or_else(missing)?;
            let id = ObjectId::from_hex(id.as_bytes()).map_err(Error::other)?;
            let commit = repo.find_commit(id).map_err(Error::other)?;
            let file = if parent {
                let Some(id) = commit.parent_ids().next() else { return Ok(String::new()) };
                let base = repo.find_commit(id.detach()).map_err(Error::other)?;
                let Some(file) = git_file(&base, &path)? else { return Ok(String::new()) };
                file
            } else {
                git_file(&commit, &path)?.ok_or_else(missing)?
            };
            repo.find_blob(file).map_err(Error::other)?.take_data()
        }
        Source::Jj(repo, head, path) => {
            let store = head.store();
            let id = version
                .id
                .strip_prefix("jj:")
                .and_then(CommitId::try_from_hex)
                .filter(|id| id.as_bytes().len() == store.commit_id_length())
                .ok_or_else(missing)?;
            let commit = block_on(store.get_commit_async(&id)).map_err(Error::other)?;
            let file = if parent {
                let tree = block_on(commit.parent_tree(repo.index())).map_err(Error::other)?;
                match block_on(tree.path_value(&path)).map_err(Error::other)?.as_resolved() {
                    Some(Some(TreeValue::File { id, .. })) => id.clone(),
                    Some(None) => return Ok(String::new()),
                    _ => return Err(Error::other("jj parent is not a resolved file")),
                }
            } else {
                jj_file(&commit, &path)?.ok_or_else(missing)?
            };
            let mut reader = block_on(store.read_file(&path, &file)).map_err(Error::other)?;
            let mut data = Vec::new();
            block_on(reader.read_to_end(&mut data))?;
            data
        }
    };
    Ok(text(&data).map_err(|e| Error::new(ErrorKind::InvalidData, e))?.to_owned())
}
