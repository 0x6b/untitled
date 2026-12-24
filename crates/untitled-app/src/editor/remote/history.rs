use std::path::PathBuf;

use untitled_network::ProjectReader;
use untitled_vcs::{FileVersion, file_history, project_history, read_parent, read_version};
use untitled_workspace::Request;

use super::*;

pub(super) mod pages;

const PAGE: usize = 64;

use owner::{valid_path, walk_project};
pub(super) use untitled_workspace::Text;
use untitled_workspace::{VersionPage as Versions, VersionRow as Row};

#[derive(serde::Serialize)]
#[serde(untagged)]
pub(super) enum VersionResult {
    Revision(Text),
    Page(Versions),
}

impl Session {
    pub(super) fn prepare_versions(
        &mut self,
        request: Request,
    ) -> Result<impl FnOnce() -> Result<VersionResult> + Send + 'static + use<>> {
        let (root, revision, mut skip) = match request {
            Request::Versions(args) => (self.owner_root(&args.project)?, None, args.skip),
            Request::Revision(args) => {
                (self.owner_root(&args.file.project.project)?, Some(args), HashMap::new())
            }
            _ => return Err(ErrorKind::InvalidInput.into()),
        };
        // Reuse the owner's checked listing (ignore rules, symlinks, hard links,
        // file size). No caller-provided path is ever joined to a local root.
        Ok(move || {
            let mut paths = HashMap::new();
            walk_project(
                &root,
                false,
                || Ok(()),
                |name, path| {
                    if revision.as_ref().is_none_or(|args| args.file.path == name) {
                        paths.insert(path.to_owned(), name);
                    }
                },
            )?;
            let unavailable = || Error::other("Manuscript revision unavailable");
            if let Some(args) = revision {
                let path = paths.into_keys().next().ok_or_else(unavailable)?;
                // An object ID alone is not authority to read an arbitrary branch,
                // a deleted incarnation, or a commit that changed a different file.
                let mut found = None;
                file_history(&path, |v| {
                    if args.id == v.id {
                        found = Some(v);
                        return false;
                    }
                    true
                })
                .map_err(|_| unavailable())?;
                let version = found.ok_or_else(unavailable)?;
                let read = if args.parent { read_parent } else { read_version };
                let text = read(&path, &version).map_err(|_| unavailable())?;
                if text.len() > 2 * 1024 * 1024 {
                    return Err(unavailable());
                }
                return Ok(VersionResult::Revision(Text { text }));
            }
            // Nested checkouts need not be visited in the same order on every page.
            let mut rows = Vec::new();
            let mut more = false;
            project_history(paths.keys().cloned(), |batch| {
                for (file, v) in batch {
                    let Some(path) = paths.get(&file) else {
                        continue;
                    };
                    if let Some(n) = skip.get_mut(path)
                        && *n > 0
                    {
                        *n -= 1;
                        continue;
                    }
                    if rows.len() == PAGE {
                        more = true;
                        return false;
                    }
                    rows.push(Row {
                        path: path.clone(),
                        id: v.id,
                        label: v.label,
                        summary: v.summary.chars().take(512).collect(),
                        time: v.time,
                        blob: v.blob,
                    });
                }
                true
            })
            .map_err(|_| unavailable())?;
            Ok(VersionResult::Page(Versions { rows, more }))
        })
    }
}

pub async fn scan(
    reader: &ProjectReader,
    mut emit: impl FnMut(Vec<(PathBuf, FileVersion)>) -> bool,
) -> Result<()> {
    let mut skip = HashMap::new();
    loop {
        let Versions { rows, more } = reader.versions(&skip).await?;
        if rows.len() > PAGE || (rows.is_empty() && more) {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut batch = Vec::new();
        for row in rows {
            if !valid_path(&row.path) {
                return Err(ErrorKind::InvalidData.into());
            }
            *skip.entry(row.path.clone()).or_default() += 1;
            batch.push((
                row.path.into(),
                FileVersion {
                    id: row.id,
                    label: row.label,
                    summary: row.summary,
                    time: row.time,
                    blob: row.blob,
                },
            ));
        }
        if !emit(batch) || !more {
            return Ok(());
        }
    }
}

pub async fn read(
    reader: &ProjectReader,
    path: &Path,
    version: &FileVersion,
    parent: bool,
) -> Result<String> {
    let name = path
        .to_str()
        .filter(|p| valid_path(p))
        .ok_or(ErrorKind::InvalidInput)?;
    let Text { text } = reader.revision(name, &version.id, parent).await?;
    Ok(text)
}
