use std::{cell::OnceCell, path::Path};

use tempfile::{TempDir, env::temp_dir, tempdir_in};

thread_local! {
    static ROOT: OnceCell<TempDir> = const { OnceCell::new() };
}

/// Only repositories created here on the current test thread use local Git settings alone.
pub fn git_tempdir() -> TempDir {
    ROOT.with(|root| {
        let root = root.get_or_init(|| tempdir_in(temp_dir().canonicalize().unwrap()).unwrap());
        tempdir_in(root.path()).unwrap()
    })
}

pub(crate) fn isolated(directory: &Path) -> bool {
    ROOT.with(|root| root.get().is_some_and(|root| directory.starts_with(root.path())))
}
