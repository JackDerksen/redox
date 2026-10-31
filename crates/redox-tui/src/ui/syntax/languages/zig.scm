; Adapted from tree-sitter-zig 1.1.2 queries/highlights.scm:
; https://github.com/tree-sitter-grammars/tree-sitter-zig
;
; The MIT License (MIT)
;
; Copyright (c) 2024 Amaan Qureshi <amaanq12@gmail.com>
;
; Permission is hereby granted, free of charge, to any person obtaining a copy
; of this software and associated documentation files (the "Software"), to deal
; in the Software without restriction, including without limitation the rights
; to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
; copies of the Software, and to permit persons to whom the Software is
; furnished to do so, subject to the following conditions:
;
; The above copyright notice and this permission notice shall be included in all
; copies or substantial portions of the Software.
;
; THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
; IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
; FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
; AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
; LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
; OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
; SOFTWARE.

(identifier) @variable
(parameter name: (identifier) @variable.parameter)
(parameter type: (identifier) @type)
((identifier) @type
  (#match? @type "^[A-Z_][a-zA-Z0-9_]*"))
(variable_declaration
  (identifier) @type
  "="
  [(struct_declaration) (enum_declaration) (union_declaration) (opaque_declaration)])
[(builtin_type) "anyframe"] @type.builtin
((identifier) @constant
  (#match? @constant "^[A-Z][A-Z_0-9]+$"))
["null" "unreachable" "undefined"] @constant.builtin
(field_expression . member: (identifier) @constant)
(block_label (identifier) @label)
(break_label (identifier) @label)
(field_initializer . (identifier) @variable.member)
(field_expression (_) member: (identifier) @variable.member)
(container_field name: (identifier) @variable.member)
(builtin_identifier) @function.builtin
(call_expression function: (identifier) @function)
(call_expression function: (field_expression member: (identifier) @function.method))
(function_declaration name: (identifier) @function)
(builtin_function
  (builtin_identifier) @keyword.import
  (#any-of? @keyword.import "@import" "@cImport"))
["c" "..."] @variable.builtin
((identifier) @variable.builtin (#eq? @variable.builtin "_"))
(calling_convention (identifier) @variable.builtin)
[
  "asm" "defer" "errdefer" "test" "error" "const" "var"
  "struct" "union" "enum" "opaque" "fn" "return"
  "async" "await" "suspend" "nosuspend" "resume"
  "if" "else" "switch" "for" "while" "break" "continue" "try" "catch"
  "volatile" "allowzero" "noalias" "addrspace" "align" "callconv"
  "linksection" "pub" "inline" "noinline" "extern" "comptime" "packed" "threadlocal"
] @keyword
["usingnamespace" "export"] @keyword.import
["and" "or" "orelse"] @keyword.operator
[
  "=" "*=" "*%=" "*|=" "/=" "%=" "+=" "+%=" "+|=" "-=" "-%=" "-|="
  "<<=" "<<|=" ">>=" "&=" "^=" "|=" "!" "~" "-" "-%" "&" "==" "!="
  ">" ">=" "<=" "<" "^" "|" "<<" ">>" "<<|" "+" "++" "+%" "+|" "-|"
  "*" "/" "%" "**" "*%" "*|" "||" ".*" ".?" "?" ".."
] @operator
(character) @character
[(string) (multiline_string)] @string
(integer) @number
(float) @number.float
(boolean) @boolean
(escape_sequence) @string.escape
["[" "]" "(" ")" "{" "}"] @punctuation.bracket
[";" "." "," ":" "=>" "->"] @punctuation.delimiter
(payload "|" @punctuation.bracket)
(comment) @comment
