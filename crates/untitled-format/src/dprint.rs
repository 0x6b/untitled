use std::{
    io::{Error, Result},
    path::Path,
};

use dprint_core::configuration::NewLineKind;
use dprint_plugin_json::{FormatMemory, configuration, format_text};
use dprint_plugin_markdown_ja::configuration::{ConfigurationBuilder, TextWrap};
use serde_json::{Value, from_str};

pub fn json(path: &Path, text: &str) -> Result<Option<String>> {
    let config = configuration::ConfigurationBuilder::new().build();
    format_text(path, text, &config, &FormatMemory::new())
        .map_err(|e| Error::other(format!("Format failed: {e}")))
}

pub fn markdown(text: &str, include_tables: bool) -> Result<Option<String>> {
    let config = ConfigurationBuilder::new()
        .new_line_kind(NewLineKind::Auto)
        .text_wrap(TextWrap::Never)
        .skip_table_formatting(!include_tables)
        .build();
    let json = configuration::ConfigurationBuilder::new().build();
    let memory = FormatMemory::new();
    dprint_plugin_markdown_ja::format_text(text, &config, |tag, code, _| {
        if tag.eq_ignore_ascii_case("json") && from_str::<Value>(code).is_ok() {
            Ok(format_text(Path::new("block.json"), code, &json, &memory)?)
        } else {
            Ok(None)
        }
    })
    .map_err(|e| Error::other(format!("Format failed: {e}")))
}
