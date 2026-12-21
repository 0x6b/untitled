(boolean_scalar) @constant.builtin.boolean
(null_scalar) @constant.builtin
[(integer_scalar) (float_scalar)] @constant.numeric
[(double_quote_scalar) (single_quote_scalar) (block_scalar) (string_scalar)] @string
(escape_sequence) @constant.character.escape
(comment) @comment
[(anchor_name) (alias_name) (tag)] @type

(_ key: (flow_node (plain_scalar (string_scalar) @variable.other.member)))
(_ key: (flow_node [(double_quote_scalar) (single_quote_scalar)] @variable.other.member))

["," "-" ":" ">" "?" "|"] @punctuation.delimiter
["[" "]" "{" "}"] @punctuation.bracket
["*" "&" "---" "..."] @punctuation.special
