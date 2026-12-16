use std::{
    io::{Error, Result},
    path::Path,
};

use dprint_plugin_markdown_ja::configuration::{ConfigurationBuilder, TextWrap};
use serde_json::{Value, from_str};
use dprint_plugin_json::configuration;


pub fn json(path: &Path, text: &str) -> Result<Option<String>> {
    dprint_plugin_json::format_text(path, text, &configuration::ConfigurationBuilder::new().build())
        .map_err(|e| Error::other(format!("Format failed: {e}")))
}

pub fn markdown(text: &str, include_tables: bool) -> Result<Option<String>> {
    let config = ConfigurationBuilder::new()
        .text_wrap(TextWrap::Never)
        .skip_table_formatting(!include_tables)
        .build();
    let json = configuration::ConfigurationBuilder::new().build();
    dprint_plugin_markdown_ja::format_text(text, &config, |tag, code, _| {
        if tag.eq_ignore_ascii_case("json") && from_str::<Value>(code).is_ok() {
            Ok(dprint_plugin_json::format_text(
                Path::new("block.json"),
                code,
                &json,
            )?)
        } else {
            Ok(None)
        }
    })
    .map_err(|e| Error::other(format!("Format failed: {e}")))
}
