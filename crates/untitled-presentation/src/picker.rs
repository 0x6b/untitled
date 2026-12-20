use untitled_core::editor::{Editor, PickerStatus, SearchFilter, SearchSource};

pub fn picker_message(status: PickerStatus) -> &'static str {
    match status {
        PickerStatus::NoFiles => "No matching files",
        PickerStatus::NoBuffers => "No matching buffers",
        PickerStatus::NoWorkspaces => "No matching workspaces",
        PickerStatus::NoHeadings => "No matching headings",
        PickerStatus::EmptyQuery => "Type text to search",
        PickerStatus::Searching => "Searching…",
        PickerStatus::Incomplete => "Search incomplete",
        PickerStatus::NoLines => "No matching lines",
    }
}

pub fn search_filter(ed: &Editor) -> &'static str {
    match ed.search_filter() {
        SearchFilter::All => "All",
        SearchFilter::Files => "Files",
        SearchFilter::Scratch => "Scratch",
        SearchFilter::AllScratch => "All scratch",
        SearchFilter::History => "History",
        SearchFilter::Chat => "Chat",
    }
}

fn source_name(source: SearchSource) -> &'static str {
    match source {
        SearchSource::Tabs => "Tabs",
        SearchSource::Files => "Files",
        SearchSource::Scratch => "Scratch",
        SearchSource::History => "History",
        SearchSource::Chat => "Chat",
    }
}

pub fn search_status(ed: &Editor) -> String {
    let Some(progress) = ed.search_progress() else { return String::new() };
    let mut text = match progress.matches {
        0 => String::new(),
        1 => "1 match".to_owned(),
        n => format!("{n} matches"),
    };
    for (source, paused) in progress.pending() {
        if !text.is_empty() {
            text.push_str(" · ");
        }
        text.push_str(source_name(source));
        text.push(if paused { '+' } else { '…' });
    }
    for (index, &source) in progress.failed.iter().enumerate() {
        if index == 0 {
            text.push_str(if text.is_empty() { "Failed: " } else { " · Failed: " });
        } else {
            text.push_str(", ");
        }
        text.push_str(source_name(source));
    }
    if text.is_empty() { picker_message(progress.status).into() } else { text }
}
