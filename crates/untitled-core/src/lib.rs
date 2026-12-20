pub mod editor;
pub use untitled_syntax as theme;
pub mod uri;
pub mod watch;
#[cfg(any(windows, test))]
pub mod wsl;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support {
    use std::{fs::create_dir, io};

    use tempfile::{TempDir, env::temp_dir, tempdir_in};

    /// Match session paths even when the temp root is a symlink or needs a Windows verbatim prefix.
    pub fn tempdir() -> io::Result<TempDir> {
        tempdir_in(temp_dir().canonicalize()?)
    }

    /// Stop project discovery here even when TMPDIR is inside another checkout.
    pub fn temp_project() -> io::Result<TempDir> {
        let dir = tempdir()?;
        create_dir(dir.path().join(".git"))?;
        Ok(dir)
    }
}
