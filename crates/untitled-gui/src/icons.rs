use std::ptr::eq;

use rune::Icon;
use rune_kit::glyphs;

macro_rules! icon {
    ($name:ident, $file:literal) => {
        pub static $name: Icon = Icon::svg(
            concat!("zed-", $file),
            include_str!(concat!("../../../assets/icons/", $file, ".svg")),
        );
    };
}

icon!(FOLDER, "folder");
icon!(FOLDER_OPEN, "folder_open");
icon!(FILE_TEXT, "file_text_outlined");
icon!(FILE_CODE, "file_code");
icon!(FILE_IMAGE, "image");
icon!(OUTLINE, "list_tree");
icon!(CLOCK, "clock");
pub static NETWORK: Icon =
    Icon::svg("untitled-network", include_str!("../../../assets/icons/network.svg"));
pub static NETWORK_CONNECTED: Icon = Icon::svg(
    "untitled-network-connected",
    include_str!("../../../assets/icons/network_connected.svg"),
);
pub static NETWORK_OFF: Icon =
    Icon::svg("untitled-network-off", include_str!("../../../assets/icons/network_off.svg"));
pub static CLOUD_UPLOAD: Icon =
    Icon::svg("untitled-cloud-upload", include_str!("../../../assets/icons/cloud_upload.svg"));
pub static QUESTION_CIRCLE: Icon =
    Icon::svg("untitled-question-circle", include_str!("../../../assets/icons/question_circle.svg"));
pub static ALERT_CIRCLE: Icon =
    Icon::svg("untitled-alert-circle", include_str!("../../../assets/icons/alert_circle.svg"));
icon!(EYE, "eye");
icon!(TERMINAL, "tool_terminal");
icon!(SPARKLE, "sparkle");
icon!(PLUS, "plus");
icon!(CLOSE, "close");
icon!(FILTER, "filter_funnel");
icon!(COMMIT, "git_commit");
icon!(STAR_FILLED, "star_filled");
icon!(CHEVRON_RIGHT, "chevron_right");
icon!(CHEVRON_UP, "chevron_up");
icon!(CHEVRON_DOWN, "chevron_down");
icon!(COMMENT, "chat");
icon!(SEARCH, "magnifying_glass");
icon!(COPY, "copy");
pub static REVERT: Icon = Icon::svg(
    "untitled-revert",
    include_str!("../../../assets/icons/revert.svg"),
);
icon!(FILE, "file");
icon!(CHECK, "check");
icon!(CIRCLE_X, "x_circle");

pub static POINTER: Icon = Icon::svg(
    "lucide-mouse-pointer-2",
    include_str!("../../../assets/icons/mouse-pointer-2.svg"),
);
pub static WORKFLOW: Icon = Icon::svg(
    "lucide-workflow",
    include_str!("../../../assets/icons/workflow.svg"),
);
icon!(RECTANGLE, "generic_maximize");
icon!(CONNECT, "reply_arrow_right");
icon!(LINE, "slash");
icon!(UNDO, "undo");
icon!(REDO, "redo");
icon!(DELETE, "trash");

// Let Rune classify extensions and choose the folder state before swapping artwork.
pub fn explorer(icon: &'static Icon) -> &'static Icon {
    if eq(icon, &glyphs::FOLDER) {
        &FOLDER
    } else if eq(icon, &glyphs::FOLDER_OPEN) {
        &FOLDER_OPEN
    } else if eq(icon, &glyphs::FILE_TEXT) {
        &FILE_TEXT
    } else if eq(icon, &glyphs::FILE_CODE) {
        &FILE_CODE
    } else if eq(icon, &glyphs::FILE_IMAGE) {
        &FILE_IMAGE
    } else {
        &FILE
    }
}
