use std::path::PathBuf;

pub(super) const LIMIT: usize = 512 * 1024 * 1024;
pub(super) const FILEKEY: &str = "1.13.1";
pub(super) struct Roots {
    pub state: PathBuf,
    pub data: PathBuf,
    pub config: PathBuf,
}
