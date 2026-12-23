use rune::Icon;

macro_rules! icon {
    ($name:ident, $file:literal) => {
        pub static $name: Icon = Icon::svg(
            concat!("zed-", $file),
            include_str!(concat!("../../../assets/icons/", $file, ".svg")),
        );
    };
}

icon!(FOLDER, "folder");
icon!(OUTLINE, "list_tree");
icon!(CLOCK, "clock");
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
icon!(FILE, "file");
icon!(CHECK, "check");
icon!(CIRCLE_X, "x_circle");
