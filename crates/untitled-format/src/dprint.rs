use alloc::{format, string::String};

use dprint_core::configuration::NewLineKind;
use dprint_plugin_json::{FormatMemory, configuration, format_text};
use dprint_plugin_markdown_ja::configuration::{ConfigurationBuilder, TextWrap};
use serde_json::{Value, from_str};

#[derive(Clone, Copy)]
pub enum Format {
    Markdown,
    MarkdownWithTables,
    Json,
    Jsonc,
    PackageJson,
}

impl Format {
    /// Return the replacement text, or `None` if the input is already formatted.
    pub fn apply(self, text: &str) -> Result<Option<String>, String> {
        let json = configuration::ConfigurationBuilder::new().build();
        let memory = FormatMemory::new();
        // dprint selects JSON conventions by file name without opening a file.
        let format_json = |name: &str, code: &str| format_text(name.as_ref(), code, &json, &memory);
        let name = match self {
            Self::Json => "file.json",
            Self::Jsonc => "file.jsonc",
            Self::PackageJson => "package.json",
            Self::Markdown | Self::MarkdownWithTables => {
                let config = ConfigurationBuilder::new()
                    .new_line_kind(NewLineKind::Auto)
                    .text_wrap(TextWrap::Never)
                    .skip_table_formatting(matches!(self, Self::Markdown))
                    .build();
                return dprint_plugin_markdown_ja::format_text(text, &config, |tag, code, _| {
                    if tag.eq_ignore_ascii_case("json") && from_str::<Value>(code).is_ok() {
                        Ok(format_json("block.json", code)?)
                    } else {
                        Ok(None)
                    }
                })
                .map_err(|e| format!("Format failed: {e}"));
            }
        };
        format_json(name, text).map_err(|e| format!("Format failed: {e}"))
    }
}
