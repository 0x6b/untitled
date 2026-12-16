#!/usr/bin/env fish
if test (count $argv) -ne 1; or test -z "$argv[1]"
    echo 'Usage: uopen PATH' >&2
    exit 2
end
set -l file $argv[1]
if set -q UNTITLED_WSL
    set file (wslpath -aw (path resolve -- "$file") | string collect)
    test -n "$file"; or exit 1
end
exec "$UNTITLED_GUI" --open-tab "$file"
