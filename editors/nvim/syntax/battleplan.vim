" Vim syntax file
" Language: H1 battle plan (.bp)

if exists("b:current_syntax")
  finish
endif

syn case match

" Keys: a name before = or { . Defined before the block words so a block
" word at the start of a line wins over this.
syn match battleplanKey "\<[A-Za-z_][A-Za-z0-9_.-]*\ze\s*\%(=\|{\)"

" Strings, double-quoted or backquoted. Inside them, ${...} and the
" cmd:/file:/tcp:/http:/log: prefixes are special. A # or // inside a
" string stays string, because the string starts first.
syn match battleplanInterp "\${[^}]*}" contained
syn match battleplanPrefix "\%(\\\)\@<!\"\zs\%(cmd\|file\|tcp\|http\|log\):" contained
syn match battleplanRawPrefix "`\zs\%(cmd\|file\|tcp\|http\|log\):" contained
syn region battleplanString start=+"+ skip=+\\\\\|\\"+ end=+"+ contains=battleplanInterp,battleplanPrefix
syn region battleplanString start=+`+ end=+`+ contains=battleplanInterp,battleplanRawPrefix

" Comments. A comment starting "# next:" is a setting H1 cannot read yet.
syn match battleplanComment "#.*$"
syn match battleplanComment "//.*$"
syn match battleplanTodo "# next:.*$"

" The header, and block words at the start of a line with their name.
syn match battleplanHeader "^\s*\zsbattleplan\ze\s\+\d\+"
syn match battleplanBlockName "\"[^\"]*\"" contained
syn match battleplanBlockName "`[^`]*`" contained
syn match battleplanBlock "^\s*\zs\%(env\|variable\|defaults\|embedder\|house\|mcp\|production\|observer\)\>\ze\s*\%(\"\|`\|{\|$\)" nextgroup=battleplanBlockName skipwhite

syn match battleplanNumber "\%(\w\)\@<!-\?\d[0-9_]*\>"

hi def link battleplanComment   Comment
hi def link battleplanTodo      Todo
hi def link battleplanHeader    Keyword
hi def link battleplanBlock     Keyword
hi def link battleplanBlockName Function
hi def link battleplanKey       Identifier
hi def link battleplanString    String
hi def link battleplanInterp    Special
hi def link battleplanPrefix    Special
hi def link battleplanRawPrefix Special
hi def link battleplanNumber    Number

let b:current_syntax = "battleplan"
