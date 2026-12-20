# dq architecture

This document describes how `dq` is put together, where to add a format, and which limits are deliberate. It matches the code under `src/` at the `feat/m1-json-core` branch.

## The one idea

Every parser produces the same arena-based `Doc` / `Node` tree from `src/core/doc.rs`. A document is a `Vec<Node>` indexed by `NodeId`, with a synthetic `Node::Root` at index 0 and the normalised source text in `Doc::src`. Formats, queries, conversion and output all walk that tree, so nothing downstream of a parser needs to know whether the source was JSON, YAML, TOML, XML, HTML, CSV or INI.

Two pieces of leaf data are kept separate:

- `Span` records a byte range into `Doc::src`. Spans are used for highlighting, error positions, and preserving an already-plain decimal source spelling in `scalar_text`; they are not the semantic value.
- `Lit` is the parser-resolved canonical value (`Str`, `Int`, `Float`, `Bool`, `Null`, `Raw`). Comparisons, projection and canonical text read `Lit`, so YAML `0x1f`, TOML `0x1f` and JSON `31` behave as the same integer, and escaped or entity-encoded strings are already decoded.

There is no shared token stream. Each parser is its own lexer over `Doc::src`; the only shared lexical helpers in `src/formats/lexer.rs` are `MAX_DEPTH` and `split_lines` for the line-oriented formats.

## Module layout

`src/main.rs` calls `dq::cli::run` and exits with its return code. `src/lib.rs` exports `cli`, `core`, `formats`, `query` and `render`.

The intended dependency direction is:

```text
core <- render, query, formats <- cli <- main
```

`core` has no dependency on the other top-level modules. One direct reference crosses the layers and should be kept in mind when moving code: `src/render/mod.rs` defines `RenderOpts` containing `formats::Options`, and `src/render/json.rs` reads `core::traverse::raw_text` and `formats::lexer::MAX_DEPTH`, so `render` names `formats` while `formats` uses `render::{RenderOpts, Style, Writer}`. `query` depends only on `core` and `render`; `cli` is the only module that owns the format registry.

### Core

| Path | Responsibility |
|---|---|
| `src/core/mod.rs` | Exports `doc`, `error`, `sink` and `traverse`. |
| `src/core/doc.rs` | `Doc` arena, `Node`, `Span`, `ScalarKind`, `Lit`, `TokKind`, `scalar_text`, `format_float`; caches structural `Roles` on first use. |
| `src/core/error.rs` | `ParseError` with span and one-based `line:col`, `RenderError`, `line_col`. |
| `src/core/sink.rs` | `Sink` trait (`text`, `tok`, `newline`, `spaces`) and `PlainSink`; the default `tok` writes text unchanged. |
| `src/core/traverse.rs` | Format-neutral walks: `children`, `each`, `content`, `pairs`, `raw_text`, `tag_name`, `attr`, `text`, `leaves`, and the `Roles` map from node ids to structural `TokKind`s. |

### Render

| Path | Responsibility |
|---|---|
| `src/render/mod.rs` | `Style`, `RenderOpts`, `MAX_INDENT`, re-exports of the JSON string escape/quote/unescape helpers, and `Writer` (indentation-aware pretty/minified output on a `Sink`). |
| `src/render/json.rs` | The format-neutral canonical node-to-JSON projection (`render_node`) and the one implementation of JSON string escaping/quoting/unescaping; shared by the JSON format renderer and query result printing. |
| `src/render/ansi.rs` | `Color` SGR (Select Graphic Rendition) codes and `AnsiSink`; the only code that builds ANSI escape sequences. |
| `src/render/theme.rs` | The single `Theme` table and `DEFAULT` mapping every `TokKind` to a `Style`. |

### Query

| Path | Responsibility |
|---|---|
| `src/query/mod.rs` | Query lexer, recursive-descent parser, AST (`Program`, `Step`, `Condition`, `Op`, `Lit`) and `QueryError`; the grammar is documented at the top of this file. |
| `src/query/eval.rs` | Frontier fold evaluating a `Program` against a `Doc`; field, index, child, attribute, recursion and predicate steps; comparison over canonical `Lit`. |
| `src/query/print.rs` | Prints one query result as compact JSON via `render::json::render_node`, or as raw scalar text with `-r`; documents the query result contract. |

### Formats

| Path | Responsibility |
|---|---|
| `src/formats/mod.rs` | `Format` trait, `Sniff`, `Options`, `ParseOpts`, `OptionSupport`, registry `FORMATS`, `formats`, `by_name`, `detect`, `detect_all`; conversion projection contract table. |
| `src/formats/lexer.rs` | `MAX_DEPTH = 256` and `split_lines` (LF, CRLF, lone CR). |
| `src/formats/project.rs` | Shared builders for foreign-tree projection: `Builder`, `MarkupBuilder`, `MarkupRules`, `elem_projection`, `element_name`, metadata helpers and `raw_text`. |
| `src/formats/convert.rs` | `convert(target, source, opts, sink)` calls `target.render`; there is no target-name dispatch. |
| `src/formats/json.rs` | Strict RFC 8259 JSON parser, sniffer and foreign projection; rendering delegates to `render::json::render_node`. |
| `src/formats/yaml.rs` | YAML 1.2 v1-subset parser, renderer, sniffer and projection. |
| `src/formats/toml.rs` | TOML 1.0 v1-subset parser, renderer, sniffer and projection. |
| `src/formats/xml.rs` | Strict XML 1.0 subset parser, renderer, sniffer and markup projection. |
| `src/formats/html.rs` | Tolerant HTML v1 parser, renderer, sniffer and markup projection. |
| `src/formats/csv.rs` | RFC 4180 CSV/TSV parser, renderer and projection validation; never sniffs. |
| `src/formats/ini.rs` | INI parser with duplicate-key diagnostics, renderer, sniffer and projection. |

### CLI

| Path | Responsibility |
|---|---|
| `src/cli/mod.rs` | Exports `run` and the exit-code constants. |
| `src/cli/run.rs` | Hand-written argument parsing for `fmt`, `convert`, `query`, `hl` and `formats`; format detection, option validation, file/stdin reading, colour choice, the `highlight` span walk, and exit-code mapping. |

## The `Format` trait

`src/formats/mod.rs` defines the seam. A format implements:

| Hook | Purpose |
|---|---|
| `name`, `aliases`, `extensions` | Identity for `--from`, registry lookup and detection. Extensions are lowercase without a dot; aliases may not collide with other names or aliases. |
| `sniff(&self, head: &[u8]) -> Sniff` | Guess from the first bytes. `Sniff::NONE`, `WEAK` and `LIKELY` map to confidence 0, 1 and 2. JSON claims `[` only when the bytes after it start a JSON array value (`[]`, `[{`, `["`, `[1`, `[-`, `[true`, `[false`, `[null`), so TOML/INI headers like `[table]` and `[t]` are not JSON. `detect_all` returns an extension match as the sole first candidate; otherwise it returns every format with a positive sniff, strongest confidence first, ties in registration order. The CLI tries candidates best-first and accepts the first that parses; if all fail it reports the first candidate's error. |
| `options(&self) -> OptionSupport` | Opt in to command-line option groups: `delim` and `no_header` (CSV/TSV) and `root` (XML/HTML). The CLI validates `--delim`, `--no-header` and `--root` against this capability, not against format names. Most formats return the default, all false. |
| `parse(&self, src: &str, opts: &ParseOpts) -> Result<Doc, ParseError>` | Parse into the shared tree. `ParseOpts` is an alias of `Options`, so CSV/TSV can read `delim` and `no_header`. |
| `render(&self, doc: &Doc, opts: &RenderOpts, sink: &mut dyn Sink) -> Result<(), RenderError>` | Render a tree. A tree whose `doc.fmt` equals the format's name is native and renders directly; a foreign tree is projected into the target's native shape first. `RenderOpts` carries the style, the shared `Options`, and `root`. |
| `tok(&self, doc: &Doc, id: NodeId) -> TokKind` | Token class for a node when no structural role applies. The default is `TokKind::from_node`; a format with special classification can override it. No format currently overrides it. |

Projection for a foreign tree lives in the target format's module (`project_json`, `project_yaml`, `project_toml`, `project_xml`, `project_html`, `project_ini`; CSV validates and renders its row shape directly). The shared mechanics in `src/formats/project.rs` build a copy that keeps source spans valid, enforce `MAX_DEPTH`, synthesise nodes, and recognise the `{"tag":…,"attrs":{…},"children":[…]}` element projection. Target-specific rules such as HTML void-element handling are supplied through `MarkupRules`. The full node-by-node contract is the table in `src/formats/mod.rs` and is repeated for users in `README.md`.

`convert` does not dispatch on target names. `src/formats/convert.rs` is a one-line call to `target.render`; all conversion logic is behind the trait, which is what lets `--to` accept any registered format and lets a new format work as a target without editing a match statement.

## Highlighting

Highlighting is a property of the tree and the `Sink`, not of any parser.

1. A parser stores a `Span` on every scalar, comment and raw leaf in `Doc::src`. Container nodes have spans implicitly through their children.
2. `Doc::roles()` walks the tree once and records structural roles: a pair key is `TokKind::Key`, an element name is `TokKind::Tag`, attributes and their keys are `TokKind::Attr`, and comments are `TokKind::Comment`. Nodes without a role are values and keep the format's own classification.
3. `highlight` in `src/cli/run.rs` walks `traverse::leaves` in document order. Bytes between leaf spans are written verbatim through `Sink::text`; each leaf span is written through `Sink::tok(kind, slice)`, where `kind` is the structural role or `format.tok(doc, id)`. A cursor skips any span that would overlap already-emitted bytes. If the original input had a UTF-8 BOM that the parser stripped, the BOM is written back.
4. `PlainSink` keeps `Sink::tok` byte-identical to text. `AnsiSink` overrides only `Sink::tok`, looks up `theme::DEFAULT.style(kind)` and wraps the token in SGR escape sequences. `--color=never` and piped `auto` output therefore use `PlainSink` and reproduce the original bytes for `hl`.

No parser produces an escape sequence and no format module knows a colour. All colour choices live in the single `DEFAULT` table in `src/render/theme.rs`; `src/render/ansi.rs` is the only code that constructs ANSI escapes.

## Query pipeline

The query implementation has three stages:

1. **Grammar** (`src/query/mod.rs`): `lex` produces tokens, the recursive-descent `Parser` produces `Program { stages: Vec<Vec<Step>> }`. A stage is a path of `Step`s; a predicate step carries a `Condition { path, op, lit, col }`. Parse errors carry an optional 1-based column.
2. **Frontier fold** (`src/query/eval.rs`): `eval` starts with one frontier node and applies stages in order. A lone `.` stage at the document root expands to `traverse::content`, which drops prolog, doctype and comments and yields one value per document in a multi-document stream. Every other stage folds its steps left to right, applying each step to every node in the frontier. `apply` maps steps to operations on the format-neutral tree: `.name` reads map pairs or element attributes/child tags, `[]` and `.*` walk the logical child list, `[i]` indexes with negative-from-end support, `@name` (or `@"name"`) yields the key or attribute-name node, `..` walks descendants pre-order, and a predicate keeps a node when evaluating its relative path yields any scalar that satisfies the comparison. Missing children and scalar steps yield nothing; nodes are never invented. Comparisons read `Lit`, not source spelling; ordered comparisons against boolean or null are `QueryError`s.
3. **Projector** (`src/query/print.rs`): each surviving node is printed as one compact JSON value via `render::json::render_node`, or, with `-r`, a scalar is printed through `scalar_text` with no quotes. The result contract is documented in the module header of `src/query/print.rs`: scalars become JSON literals, maps become objects with duplicate keys preserved, sequences become arrays, elements become the `tag`/`attrs`/`children` object, raw tokens become JSON strings, and comments emit nothing. The element projection is the bridge between markup documents and JSON query output. The CLI returns exit 3 when no result was printed and exit 1 on an evaluation error.

The JSON conversion contract is documented in `src/formats/mod.rs`; the query result contract is documented in `src/query/print.rs`.

## How to add a format

The registry comment in `src/formats/mod.rs` states the design: adding a format touches one module, one `mod` line and one `FORMATS` entry.

1. Create `src/formats/<name>.rs` with a zero-sized format type and a `Format` implementation:
   - identity: `name`, `aliases` (may be empty), `extensions` (lowercase, no dot);
   - `sniff` returning `Sniff::NONE`, `WEAK` or `LIKELY`;
   - `options` returning `OptionSupport` if the format accepts `--delim`, `--no-header` or `--root`, otherwise the default;
   - `parse` reading `&str`, recording `Span`s and decoded `Lit`s, and returning `ParseError` with a span on failure;
   - `render` with a native path when `doc.fmt == self.name()` and a foreign projection into the target's shape otherwise, using `formats::project` helpers and module-local rules;
   - `tok` only if the default `TokKind::from_node` classification is insufficient.
2. Add `pub mod <name>;` to `src/formats/mod.rs`.
3. Add a static instance and append it to `FORMATS` in `src/formats/mod.rs`. Order is significant: `detect_all` resolves equal sniff confidence by registration order, and the CLI tries those candidates in order until one parses.
4. Add `tests/golden/<name>/input/sample.<name>`. The `every_format_parses_its_own_golden` test in `src/formats/mod.rs` reads exactly that path, where `<name>` is the canonical format name. Add `tests/golden/<name>/pretty/`, `minify/` and `pretty.color` fixtures and end-to-end tests under `tests/` like the other formats.

Rules that the shared tree and the existing modules depend on:

- Reject malformed or unsupported constructs with `ParseError::new(src, span, message)` so the CLI prints `line:col` and the construct's name. Do not guess or silently ignore an unsupported construct.
- Guard every recursive parser, renderer and projector with `MAX_DEPTH` (256) and return a `ParseError` or `RenderError` naming the limit. Pathological nesting must fail with exit 2, not overflow the stack.
- Store decoded scalar text in `Lit` (escapes and entities already undone). Keep `Span` for highlighting, diagnostics and plain decimal source spelling. Queries and comparisons must not read the raw spelling for semantics.
- Write each parser as its own lexer over the source string. Use `formats/lexer.rs` only for `MAX_DEPTH`, and `split_lines` when the format is line-oriented.
- Do not add format-specific branches to shared code (`core`, `render`, `query`, `cli`, or another format's module). Target-specific projection rules stay in the target format's module; format-neutral helpers may go in `src/formats/project.rs`. Option groups are the exception at the seam: a new group needs an `OptionSupport` field and CLI parsing in addition to the format honoring it.
- Render through `Sink::text` and `Sink::tok` (or `render::Writer`), never by constructing ANSI escapes in a format module.

## Testing strategy

The test suite has unit tests inside modules (including each format) and end-to-end tests in `tests/` that spawn the binary through `CARGO_BIN_EXE_dq`.

- **Unit round-trip signature**: each format module has its own `signature(doc)` helper that serialises node kinds, keys and canonical values. The round-trip unit tests parse, render pretty and minified, reparse, and assert the signatures match. Comments are excluded where a minified form cannot carry them (TOML, YAML). Parser unit tests cover quoting, entities, escapes, spans, depth and rejections.
- **Span sanity**: regression tests pass multibyte JSON/YAML/TOML/XML/HTML/CSV/INI through `hl --color=never` and assert byte identity, then through `hl --color=always` and assert valid UTF-8 and that stripping SGR sequences returns the input. Unit tests also assert leaf spans are in bounds and in order.
- **Rejection tests**: malformed JSON has golden `.err` fixtures under `tests/golden/json/invalid/`; YAML tests check `line:col` and the construct name for anchors, aliases, tags, merge keys, directives, complex keys, tabs, duplicates, inconsistent indentation, unclosed flow and multi-line quoted scalars; XML, HTML, TOML, CSV and INI tests cover their documented rejections. Regression tests cover 10,000-deep input in every format and NUL handling.
- **Byte-exact colour goldens**: each format's `golden_pretty_minified_and_colour` test compares `fmt --color=always` with `tests/golden/<format>/pretty.color`; `tests/color.rs` covers JSON colour, forced colour, `--color=never`, and key/value role separation.
- **Pipe has no escape bytes**: `tests/color.rs::auto_piped_output_has_no_escape_bytes` and `tests/regressions.rs::piped_output_is_plain_and_forced_colour_is_not` check that piped `fmt`, `convert`, `query`, `hl` and `formats` contain no `0x1b`, while `--color=always` does; `NO_COLOR` (including empty) and `TERM=dumb` suppress auto colour.
- **Defect history**: `tests/findings.md` records the probe findings and their fixes, ranked and annotated with the commits that closed them. `tests/regressions.rs` pins every fixed finding; the findings file is kept as history rather than deleted. Do not remove a regression test when the original report is old.
- **Golden stability and idempotence**: each format's golden tests compare exact `pretty` and `minify` bytes; regression tests assert `fmt` is a fixed point and minified output reparses for every golden fixture; `tests/convert.rs` compares byte-exact conversion goldens and checks round trips settle after one hop.
- **End-to-end CLI contracts**: `tests/cli.rs` and `tests/query.rs` cover flag parsing, multiple files, stdin, detection, exit codes, query forms and columns.

Run the four verification commands before committing:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

## Known limits and deliberate non-goals

- **v1 format subsets** are intentional and documented in `README.md`: YAML rejects anchors, aliases, tags, merge keys, directives, complex keys, tab indentation, duplicate keys, inconsistent indentation, unclosed flow collections and multi-line quoted scalars; XML has no DTD, entity declarations or named entities beyond the five predefined ones and numeric references; HTML is a tolerant subset without full HTML5 tree repair; TOML has no `null` and normalises dotted keys and empty inline tables; CSV requires rectangular rows and is never sniffed; INI has one section level and no continuation or interpolation.
- **Lossy conversion** is accepted and documented rather than hidden: JSON drops comments, CSV and INI stringify cells, XML and HTML keep text content without scalar types, TOML rejects `null` and elements, and `Raw` tokens are verbatim only in same-format conversions.
- **Query scope** is deliberately small: no variables, `def`, arithmetic, `select`/`map`, `//`, `?` or streaming. The grammar is closed; unsupported forms are usage errors with a column.
- **One document at a time**: multi-document YAML yields one value per document in the query pipeline, but there is no streaming parser, no incremental output and no cross-document state.
- **Safety caps**: nesting depth is capped at 256 by `MAX_DEPTH`; `--indent` is capped at 64, with values above 64 rejected by the CLI; malformed input exits 2 with `line:col`; unsupported constructs are rejected, not guessed.
- **No dependencies and a fixed theme**: the crate has no external crates, one binary, a hand-written CLI and one colour theme. A hosted or alternative colour theme is not a goal for this milestone.
