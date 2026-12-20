# dq

`dq` formats, queries, highlights and converts JSON (JavaScript Object Notation), YAML (YAML Ain't Markup Language), TOML (Tom's Obvious, Minimal Language), XML (Extensible Markup Language), HTML (HyperText Markup Language), CSV (Comma-Separated Values), TSV (Tab-Separated Values) and INI documents. Every format parses into one format-neutral document tree, so the same query works over all of them.

`dq` has no dependencies: `Cargo.toml` declares none, and `cargo build --release` produces one binary at `target/release/dq`. The command-line interface (CLI) is hand-written and has five commands.

## Build

```sh
cargo build --release
./target/release/dq --version
```

```text
dq 0.1.0
```

## Quick start

Create `doc.json`:

```json
{"name":"dq","tags":["json","query"]}
```

### Pretty-print and minify

```sh
dq fmt doc.json
```

```text
{
  "name": "dq",
  "tags": [
    "json",
    "query"
  ]
}
```

```sh
dq fmt --minify doc.json
```

```text
{"name":"dq","tags":["json","query"]}
```

`fmt` writes two-space indentation by default. `--indent N` selects another width (0 to 64); `--minify` removes all optional whitespace.

### Query a document

Create `users.json`:

```json
{
  "name": "dq",
  "odd key": { "ok": true },
  "users": [
    { "name": "ana", "age": 31, "roles": ["admin", "dev"], "active": true },
    { "name": "bo", "age": 24, "roles": ["dev"], "active": false },
    { "name": "cy", "age": 42, "roles": [], "active": true },
    { "name": "dee", "age": 30, "roles": ["ops"], "active": true }
  ],
  "meta": { "version": 1.5, "tag": null }
}
```

```sh
dq query '.users[] | .name' users.json
```

```text
"ana"
"bo"
"cy"
"dee"
```

```sh
dq query '.users[1].*' users.json
```

```text
"bo"
24
["dev"]
false
```

```sh
dq query '..name' users.json
```

```text
"dq"
"ana"
"bo"
"cy"
"dee"
```

```sh
dq query '.users[] [.age >= 30] | .name' users.json
```

```text
"ana"
"cy"
"dee"
```

`-r` (or `--raw`) prints scalar results as decoded text instead of JSON literals:

```sh
dq query -r '.users[] | .name' users.json
```

```text
ana
bo
cy
dee
```

One result is printed per line. An empty result set exits 3 with no output.

### Query markup and attributes

Create `sample.xml`:

```xml
<catalog id="c1">
  <item id="a" name="alpha">one</item>
  <item id="b" name="beta">two</item>
</catalog>
```

On an element, `.name` reads an attribute of that name, then child elements with that tag name:

```sh
dq query '.item | .name' sample.xml
```

```text
"alpha"
"beta"
```

A predicate filters the current nodes:

```sh
dq query '.item [.name == "beta"] | .name' sample.xml
```

```text
"beta"
```

`@name` yields the key or attribute-name node, not its value; quote the name
as `@"name"` when it contains spaces or punctuation:

```sh
dq query '@id' sample.xml
```

```text
"id"
```

### Highlight

`hl` reproduces the input text and colours classified tokens in place:

```sh
dq hl --color=always sample.xml | cat -v
```

```text
<^[[1m^[[34mcatalog^[[0m ^[[33mid^[[0m="^[[32mc1^[[0m">
  <^[[1m^[[34mitem^[[0m ^[[33mid^[[0m="^[[32ma^[[0m" ^[[33mname^[[0m="^[[32malpha^[[0m">^[[32mone^[[0m</item>
  <^[[1m^[[34mitem^[[0m ^[[33mid^[[0m="^[[32mb^[[0m" ^[[33mname^[[0m="^[[32mbeta^[[0m">^[[32mtwo^[[0m</item>
</catalog>
```

`cat -v` shows the escape byte as `^[`. With `--color=never`, `hl` writes the input bytes unchanged.

### Convert

```sh
dq convert --to yaml doc.json
```

```text
name: dq
tags:
  - json
  - query
```

Create `doc.yaml`:

```yaml
name: dq
tags: [json, query]
```

```sh
dq convert --to json doc.yaml
```

```text
{
  "name": "dq",
  "tags": [
    "json",
    "query"
  ]
}
```

`convert` requires `--to`; it never guesses the target format.

### List formats

```sh
dq formats
```

```text
csv - .csv,.tsv
html - .html,.htm
ini - .ini,.cfg
json - .json
toml - .toml
xml - .xml,.svg,.xhtml
yaml yml .yaml,.yml
```

The columns are canonical name, aliases (`-` when none) and extensions.

## CLI reference

This is the exact text printed by `dq --help`:

```text
dq - jq for many formats

usage:
  dq fmt     [--from F] [--color WHEN] [--delim C] [--no-header]
             [--minify | --indent N] [FILE... | -]
  dq convert --to F [--from F] [--color WHEN] [--root NAME]
             [--delim C] [--no-header] [--minify | --indent N] [FILE... | -]
  dq query   [--from F] [--color WHEN] [--delim C] [--no-header]
             [-r | --raw] EXPR [FILE... | -]
  dq hl      [--from F] [--color WHEN] [FILE... | -]
  dq formats
  dq --help | --version

WHEN is auto (default), always or never. FILE '-' or no FILE reads standard
input. The format comes from --from, else the file extension, else from the
input itself. convert requires --to; it never guesses the target format.

--delim C and --no-header are csv/tsv only: C is the single-byte field
separator (use $'\t' for a tab), --no-header treats the first row as data when
reading and suppresses the header row when writing CSV.

--root NAME names the markup wrapper for --to xml/html (default root).

EXPR is a jq-like path: .name, ."key", ["key"], [], [i], .*, .., ..name,
@attr, @"attr" and [path op lit], with stages joined by '|'. Comparisons are
== != < <= > >=; booleans and null only compare with == and !=.

exit codes: 0 ok, 1 usage, 2 parse or render error, 3 empty query result,
4 I/O error
```

### Commands

| Command | Action |
|---|---|
| `fmt` | Parse each input and render it in the same format, pretty by default or minified with `--minify`. |
| `convert --to F` | Parse each input and render it as format `F`. `--to` is required. |
| `query EXPR` | Evaluate `EXPR` against each input and print one result per line. |
| `hl` | Write the original input with classified tokens passed to the colour sink, without reformatting. |
| `formats` | List registered formats, aliases and extensions, sorted by name. |
| `--help`, `-h` | Print the usage text and exit 0. |
| `--version`, `-V` | Print `dq 0.1.0` and exit 0. |

### Options

| Option | Applies to | Meaning |
|---|---|---|
| `--from F` | all input commands | Force the source format by canonical name or alias. |
| `--to F` | `convert` | Target format by canonical name or alias. Required. |
| `--color WHEN` | all except `formats` | `auto` (default), `always` or `never`. |
| `--minify` | `fmt`, `convert` | Remove all optional whitespace. Conflicts with `--indent`. |
| `--indent N` | `fmt`, `convert` | Pretty-print indent width in spaces, 0 to 64 (default 2). Conflicts with `--minify`. |
| `--delim C` | `fmt`, `convert`, `query` with CSV/TSV on either end | Single-byte field separator: one printable ASCII character, a literal tab, or `\t`. A double quote is rejected. |
| `--no-header` | `fmt`, `convert`, `query` with CSV/TSV on either end | Treat the first row as data when reading; suppress the header row when writing CSV. |
| `--root NAME` | `convert` with `--to xml` or `--to html` | Wrapper element name (default `root`). Must match `[A-Za-z_][A-Za-z0-9._-]*`. |
| `-r`, `--raw` | `query` | Print scalar results as decoded text with no quotes or escaping; non-scalars still print as compact JSON. |
| `--` | all input commands | End option parsing; remaining arguments are files. |
| `-` or no `FILE` | all input commands | Read standard input. |
| `FILE...` | all input commands | Read each file in argument order and concatenate the outputs. A newline terminates each rendered document. |

Option errors exit 1. `--delim` and `--no-header` are rejected unless the source or target is `csv` or `tsv`. `--root` is rejected unless the target is `xml` or `html`. Options supplied for a format that does not accept them are usage errors, not format errors.

A `.tsv` input defaults to a tab separator when `--delim` is not given. Use `--delim` to select a tab for other inputs or when converting to CSV.

### Format detection

The source format is chosen in this order:

1. `--from F`.
2. The file extension (case-insensitive): `.json`, `.yaml`/`.yml`, `.toml`, `.xml`/`.svg`/`.xhtml`, `.html`/`.htm`, `.csv`/`.tsv`, `.ini`/`.cfg`.
3. Content sniffing over the first 4096 bytes produces an ordered candidate list: formats with a positive sniff are sorted strongest confidence first, with ties in registration order `json`, `xml`, `html`, `toml`, `yaml`, `csv`, `ini`. JSON claims `[` only when the bytes after it look like a JSON array value (`[]`, `[{`, `["`, `[1`, `[-`, `[true`, `[false`, `[null`), so a TOML or INI `[table]` header is not JSON. CSV never sniffs; use `--from csv` for standard input. The CLI tries candidates in order and accepts the first that parses; if all fail it reports the first candidate's error. An extension match is authoritative and is tried alone.

If nothing matches, parsing proceeds with the first registered format, `json`.

### Colour

`--color` accepts `auto`, `always` or `never`.

| Value | Behaviour |
|---|---|
| `auto` (default) | Emit ANSI (American National Standards Institute) escape sequences only when standard output is a terminal, `NO_COLOR` is unset (an empty value still counts as set), and `TERM` is not `dumb`. A pipe therefore receives plain bytes. |
| `always` | Emit colour even to a pipe and regardless of `NO_COLOR` or `TERM`. |
| `never` | Never emit colour. |

For a TTY check on the command line, `dq hl --color=always` forces colour into a pipe.

### Exit codes

| Code | Meaning |
|---|---|
| 0 | Success, including a non-empty query result and `--help`/`--version`. |
| 1 | Usage error: unknown command or option, invalid option value, missing expression, malformed query expression, or query evaluation error such as an ordered comparison against a boolean or null. |
| 2 | Parse or render error, including invalid UTF-8 input. Parse errors name the input and report `line:col`. Render errors name the input and the unrepresentable node. |
| 3 | Empty query result. Nothing is written to standard output or standard error. |
| 4 | Input/output (I/O) error: unreadable file, directory passed as a file, or write failure. |

When several files are given, output follows argument order. A failure on a later file leaves earlier documents complete and newline-terminated.

## Query language reference

The grammar implemented by `src/query/mod.rs` is:

```text
expr := path ('|' path)*
path := '.' seg*
seg  := '.' ident | '.' '*' | '.' '"' any '"' | '[' ']' | '[' int ']'
      | '[' '"' any '"' ']' | '..' ident | '..' | '@' ident
      | '@' '"' any '"' | '[' path op lit ']'
op   := == | != | < | <= | > | >=
lit  := '-'? digits ('.' digits)? | '"' any '"' | true | false | null
```

Whitespace between tokens is insignificant. A path may omit its leading dot when it starts with a bracket or `@` (`[]`, `[0]`, `["key"]`, `@name`, `@"name"`). Stages are joined by `|` and applied left to right; within a stage, steps are applied left to right to every node in the current frontier. A missing child or a step applied to a scalar yields no node, never an error.

### Forms

| Form | Example | Result |
|---|---|---|
| `.` | `.` | The document value. At the root this is the document content, with prolog, doctype and comments dropped; a multi-document YAML stream yields one value per document. |
| `.name` | `.name` | On a map, values whose key text is `name` (duplicate keys kept in document order). On an element, the attribute value named `name`, or if there is no such attribute, child elements with tag `name`. |
| `."key"` | `."odd key"` | Map key or element attribute/child with a quoted name. |
| `["key"]` | `.["odd key"]` | Same as the quoted field form. |
| `[]` | `.users[]` | Every logical child: sequence elements, map values, root children, element children. On a scalar, nothing. |
| `[i]` | `.users[-1]` | Child at zero-based index `i`; negative indexes count from the end. At the root it indexes the document content list. |
| `.*` | `.users[1].*` | Every logical child, the same set as `[]`. |
| `..` | `..` | The node and all descendants, depth-first pre-order, each visited once. |
| `..name` | `..name` | Recursive descent filtered by field `name`, applied to each visited node. |
| `@name` | `@id`, `@"data-id"` | The key node of a matching map pair, or the attribute-name node of a matching element attribute. Never the value. Use the quoted form when the name contains spaces or punctuation. |
| `[path op lit]` | `.users[] [.age >= 30]` | Keep the current node when evaluating `path` against it yields any scalar that satisfies the comparison. |
| `stage \| stage` | `.users[] \| .name` | Feed every result of the left stage to the right stage. |

### Operators and literals

Operators are `==`, `!=`, `<`, `<=`, `>`, `>=`. Literals are decimal integers, decimal floats without an exponent, double-quoted strings with JSON-style escapes, `true`, `false` and `null`.

Comparisons read the parser-resolved canonical value, not the source spelling: YAML `0x1f`, TOML `0x1f` and JSON `31` compare as the integer 31, and YAML `True` compares as the boolean `true`. Booleans and null compare only with `==` and `!=`; using `<`, `<=`, `>` or `>=` against a boolean or null is an error. Mixed integer/float comparisons are exact. A `NaN` satisfies no comparison, including `!=`.

### Out of scope

The query language deliberately has no:

- variables or `$name` bindings;
- `def`, user functions or function calls;
- arithmetic operators or expressions (unary minus is only part of a numeric literal);
- `select`, `map`, `if`, `reduce`, `try` or other jq built-ins;
- `//` alternative operator;
- `?` optional or error-suppression suffix;
- streaming, generators beyond one result per node, or cross-document state;
- string interpolation, assignment, or object/array construction.

Anything outside the grammar is a usage error (exit 1), reported with a column when one is known.

## Supported formats

| Format | Names and extensions | v1 scope and limits |
|---|---|---|
| JSON | `json`; `.json` | Strict RFC (Request for Comments) 8259 parsing and rendering. Rejects comments, trailing commas, `NaN`, lone surrogates, leading zeros, trailing garbage and integers outside the signed 64-bit (`i64`) range with `line:col`. Duplicate object keys and document order are preserved. A leading UTF-8 (Unicode Transformation Format, 8-bit) BOM (byte order mark) is accepted on input. |
| YAML | `yaml`, alias `yml`; `.yaml`, `.yml` | YAML 1.2 v1 subset: block and flow mappings and sequences, compact `- key: value`, plain/single/double-quoted scalars, double-quote escapes, literal `\|` and folded `>` block scalars with chomping and an explicit indentation digit, comments, `---` document starts and multi-document streams. Plain scalars use the YAML 1.2 core schema; quoted and block scalars are strings. Rejected with `line:col`: anchors (`&`), aliases (`*`), tags (`!`), merge keys (`<<`), `%` directives, complex `? ` keys, tabs used as indentation, duplicate keys in one mapping, inconsistent indentation, unclosed flow collections, multi-line quoted scalars (folding is not implemented in v1), literal NUL and integers outside the signed 64-bit (`i64`) range. |
| TOML | `toml`; `.toml` | TOML 1.0 v1 subset: tables, arrays of tables, implicit and dotted keys, inline tables, arrays with trailing commas, single- and multi-line basic and literal strings, decimal/hex/octal/binary integers with underscores, floats including `inf`/`nan`, and comments. Date-times (`YYYY-MM-DD`, local and offset date-time, local time) are stored as `Raw` source text and re-emitted verbatim. Rejected with `line:col`: duplicate keys, redefined tables, `null`, invalid escapes, integers outside the signed 64-bit (`i64`) range, mixing dotted keys with a table definition of the same key, and unterminated strings, arrays, inline tables or table headers. Dotted keys expand into nested tables on output; an empty inline table `{}` renders as a table header because the tree cannot distinguish it from an empty table; `--minify` drops comments. |
| XML | `xml`; `.xml`, `.svg`, `.xhtml` | Strict XML 1.0 subset: prolog and processing instructions as `Raw`, elements, attributes with single or double quotes, text, comments, and CDATA (Character Data) sections as `Raw`. Namespace prefixes remain part of the literal qualified name. The five predefined entities (`&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;`) and numeric `&#N;`/`&#xH;` references are decoded into the tree and re-encoded once on output. Rejected with `line:col`: NUL, DOCTYPE/DTD (Document Type Definition), unknown named entities, mismatched or unclosed tags, duplicate attributes, `<` in an attribute value, and non-whitespace text outside the root element. CR and CRLF normalise to LF (line feed) in text and attribute values. There is no DTD or entity declaration support beyond the five predefined entities and numeric references. |
| HTML | `html`; `.html`, `.htm` | Tolerant HTML v1 subset, not an HTML5 tree-construction implementation. Supports quoted and unquoted attributes, boolean attributes with an empty value span, void elements (`br`, `img`, `input`, `meta`, `link`, `hr`, and the rest of the void list), a bare doctype and other `<!…>`/`<?…?>` forms as `Raw`, comments, and raw text for `script`, `style`, `textarea`, `title` and `template`, re-emitted byte for byte. The five predefined entities and numeric references are decoded and re-encoded; an unknown named entity is left alone. Unknown tags pass through. Open elements, including `p` and `li`, are auto-closed when an ancestor closes; stray close tags are ignored. Whitespace-only text is dropped outside `pre`. A leading UTF-8 BOM is stripped and NUL is replaced with U+FFFD as HTML5 input preprocessing requires. An unterminated start tag or quoted value, and nesting past the depth limit, are fatal. |
| CSV / TSV | `csv`; `.csv`, `.tsv`; `--delim`, `--no-header` | RFC 4180 quoting (`"`…`""`…`"`, with delimiters, quotes, CR and LF inside quotes), LF, CRLF or lone CR record endings, a leading BOM stripped, and trailing blank lines ignored. A `.tsv` input defaults to a tab separator when `--delim` is not given; `--delim` selects another separator. CSV is never sniffed. Every field is a string, even when it looks numeric; with a header row the root is a sequence of maps, and with `--no-header` it is a sequence of sequences. A ragged row is a parse error naming the row number and expected/actual field counts; duplicate header names are rejected. `fmt` and `fmt --minify` produce the same bytes: one LF-terminated line per row. A field is quoted when it is empty or contains the output delimiter, a quote, CR or LF. |
| INI | `ini`; `.ini`, `.cfg` | Top-level pairs and one level of `[section]`; `key = value` and `key: value` both accepted; full-line `#`/`;` comments and trailing comments; optional surrounding quotes on values with no escape processing. Keys and values are always strings. There is no interpolation and no backslash continuation: a value ending in `\` is rejected with `line:col`. A duplicate key in the same section keeps the last value and prints a warning naming the key and line to standard error; a duplicate section header merges into the existing section. Rendering rejects nested maps, sequences, elements, comments in value position, and a top-level key placed after a section. |

## Conversion contract

`dq convert --to F` parses with the source format and calls the target format's renderer. A foreign tree is projected into the target's own shape by rules in the target format's module. The shared rules are:

| Node | JSON | YAML | TOML | XML | HTML | CSV | INI |
|---|---|---|---|---|---|---|---|
| `Root`, exactly one child | that child | that child | that child if a `Map` | children inside `--root`; an `Elem` projection directly | doctype + `html/head/body`; an `html` `Elem` replaces the document element | that child if a `Seq` | that child if a `Map` |
| `Root`, children are pairs | object | mapping | table | elements under `--root` | elements under `--root` | error | mapping |
| `Root`, other | array | sequence | error (not a table) | children under `--root` | as XML | error (not a sequence) | error (not a map) |
| `Map` | object, order and duplicate keys kept | mapping | table | one element per key | one element per key | error (unless a row) | section only one level deep |
| `Seq` | array | sequence | array; `Seq` of `Map` is an array of tables | repeated elements named after the parent key, `<item>` at the root | as XML | a row when the root is a `Seq` of `Seq` | error |
| `Pair` | member | entry | entry | key becomes the element name | as XML | field when inside a row `Map` | key/value entry |
| `Scalar` | literal by `Lit` | literal by `Lit` | literal by `Lit` | text content | text content | cell text | value |
| `Elem` | `{"tag":…,"attrs":{…},"children":[…]}` | same shape as JSON | error | renders as itself | renders as itself (void-aware) | error | error |
| `Raw` | decoded text as a JSON string | decoded text as a YAML string | date/time source only; other raw tokens error | decoded text as escaped text; verbatim only XML to XML | decoded text as escaped text; verbatim only HTML to HTML | decoded text as cell text | decoded text as value |
| `Comment` | dropped | kept between block items | error in value position; dropped by `--minify` | kept | kept | error | kept |

A target that cannot express a node returns a render error (exit 2) naming the node kind and its `a.b[2]` key path.

`--root`:

- XML wraps projected content in `<NAME>` (default `root`) unless the input is a single element or a recognised element projection, which renders directly.
- HTML emits `<!doctype html><html><head></head><body>…</body></html>` with a `--root` element wrapping the body content. A single element is placed in `body` directly, and an element whose tag is `html` replaces the whole document element.
- A `Map` with exactly the keys `tag`, `attrs` and `children` is recognised as the inverse of the `Elem` projection and rebuilt as an element. This makes JSON and XML/HTML conversion stable across hops.

XML and HTML key rules:

- A key is used as an element name only when it matches `[A-Za-z_][A-Za-z0-9._-]*`; otherwise it becomes `<entry name="key">`.
- Sequence items are named after the parent key, or `<item>` at the root.
- An HTML void element name (`br`, `img`, `meta`, and so on) with content becomes `<entry name="key">` instead, because a void element cannot hold content.
- An empty sequence emits one empty element so the key is not lost.
- `Raw` text is emitted verbatim only when source and target formats are the same. Across formats, the tool's decoded text (CDATA markers removed; HTML raw text and TOML date-times already hold text) is emitted as escaped text, or rejected when the target cannot represent it. Projected NUL characters are rejected for XML and HTML.

Lossy directions:

| Direction | What is lost or rejected |
|---|---|
| any format to JSON | Comments are dropped. Non-finite floats from YAML/TOML are render errors. `Raw` loses its source spelling and becomes text. |
| any format to YAML | `Raw` becomes text; comments are kept between block items but dropped by `--minify`; element nodes project to the `tag`/`attrs`/`children` map shape. |
| any format to TOML | `null` and `Elem` nodes are render errors. Root must be a map. Dotted keys expand; empty inline tables become table headers; `--minify` drops comments; non-finite floats cannot then be converted to JSON. |
| any format to XML or HTML | Values become text content without scalar type tagging; invalid names become `<entry name>`; NUL and some control characters are rejected; raw tokens are verbatim only in same-format conversions. |
| any format to CSV | Root must be a sequence of maps or sequences; rows must be rectangular; every cell is text, so numbers, booleans and null lose their type; nested maps/sequences, elements and comments in cells are render errors. |
| any format to INI | Root must be a map or mapping; sections are one level deep; sequences, elements, nested maps and comments in value position are render errors; all values become strings. |

## Limits and safety

- Nesting depth is limited to 256 by `MAX_DEPTH` in every parser, renderer and projection. Deeper input is a parse or render error (exit 2), not a stack overflow.
- `--indent` accepts 0 to 64; the CLI rejects values above 64 with exit 1, and the writer clamps indentation to the same cap.
- Malformed input exits 2 and reports `line:col` (one-based, column in characters) for the failing construct. Invalid UTF-8 is a parse error (exit 2).
- Unsupported constructs are rejected with a positioned error naming the construct; they are not guessed or silently ignored.
- The tool keeps duplicate object keys and document order where the source format has them, and never invents nodes during query evaluation.
- Parsing is format-specific and strict except where a format's v1 scope says otherwise (HTML tolerance, INI duplicate-key warning). There is no DTD expansion, no YAML anchor/alias resolution, no INI interpolation and no CSV type inference.
