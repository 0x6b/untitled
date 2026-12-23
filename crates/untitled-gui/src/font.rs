use std::{fs::File, io::Result, path::Path};

use serde::{Deserialize, Serialize};
use serde_json::{from_reader, to_writer};
use tempfile::NamedTempFile;

pub const MONO: &str = "Warpnine Mono, JetBrains Mono, Noto Color Emoji";
pub const SANS: &str = "Warpnine Sans, Warpnine Mono, JetBrains Mono, Noto Color Emoji";

#[derive(Clone, Copy, Deserialize, Serialize)]
pub struct Font {
    pub jetbrains: bool,
    pub ligatures: bool,
}

impl Default for Font {
    fn default() -> Self {
        Self { jetbrains: false, ligatures: true }
    }
}

impl Font {
    pub fn families(self) -> &'static str {
        if self.jetbrains {
            "JetBrains Mono, Warpnine Mono, Noto Color Emoji"
        } else {
            MONO
        }
    }

    pub fn load(session: &Path) -> Self {
        session
            .parent()
            .and_then(|dir| File::open(dir.join("rune-font.json")).ok())
            .and_then(|file| from_reader(file).ok())
            .unwrap_or_default()
    }

    pub fn save(self, session: &Path) -> Result<()> {
        let Some(dir) = session.parent() else { return Ok(()) };
        let mut file = NamedTempFile::new_in(dir)?;
        to_writer(&mut file, &self)?;
        file.persist(dir.join("rune-font.json"))?;
        Ok(())
    }
}
