# `dq` probe findings

Branch `feat/m1-json-core`; originally probed at HEAD `4400aff`. All findings
below are fixed at this HEAD (`8066e1b`), in the commit range
`463f019..8066e1b`; the findings are kept as history. Every probe below was run
against the release binary (`target/release/dq`); the regression tests in
`tests/regressions.rs` run the debug test binary.

`cargo test --test regressions` is green: 46 tests pass, none ignored (the
former `#[ignore]` markers were enabled in `8516100`).

## Probe results

- **1. Panics on hostile input — PASS (no panic on prefixes/deletions), FAIL on
  depth.** For each of the 7 formats: every prefix and every single-byte deletion
  of one fixture through `fmt`, `query .`, `query ..`, `hl` (15,572 runs) produced
  no panic, signal or abort; the 2,924 non-{0,2,3} exits are F1/F2/F3 below.
  Empty/whitespace/BOM-only/invalid UTF-8/NUL/10 MB line/10k array were handled.
  10k-deep JSON/XML are rejected at the 256-node guard (exit 2); 10k-deep YAML
  compact sequences and HTML abort with a stack overflow (F12).
- **2. Exit codes — MOSTLY PASS, one contract break.** Usage 1, parse 2, empty 3
  and I/O 4 all match for `--to nope`, `--from nope`, missing `--to`, missing
  expression, `--indent -1`, `--indent 100`, two-byte `--delim`, missing,
  unreadable (mode 000) and directory inputs. Render failures in `fmt`/`query`
  exit 4 although the usage text calls them exit 2 (F13).
- **3. UTF-8 and spans — PASS.** `hl --color=never` is byte-identical for
  non-ASCII keys/values, emoji and combining marks in all 7 formats;
  `--color=always` is valid UTF-8 and stripping the escapes reproduces the input
  exactly (no split codepoints).
- **4. Line endings and BOM — PARTIAL.** CRLF round-trips without doubling `\r`
  in all 7 formats. Lone CR: JSON/CSV/XML parse, TOML rejects (exit 2, spec),
  YAML mangles it (F10), INI exits 4 (F11). BOM: accepted by
  JSON/YAML/TOML/CSV/INI, rejected by XML (F8) and treated as content by HTML
  (F9).
- **5. Round-trip stability — PARTIAL.** `fmt` is idempotent and `--minify`
  reparses for every golden fixture in all 7 formats. `convert --to json` output
  reparses except YAML `.inf`/`.nan` (F6). `convert --to X --from X` is stable for
  JSON/YAML/TOML/CSV/INI, not for XML/HTML (F7).
- **6. Query semantics — PARTIAL.** `[]` on a map yields values in document
  order, duplicate keys are kept, predicates read resolved booleans/hex ints,
  `-r` prints null/bool/float/multiline strings correctly. `..` on 10k-deep YAML
  aborts in a debug build (F12). `.`/`[0]` on XML with a prolog expose the prolog
  as a value and `.` emits `<?xml…?>` before the JSON (F4, currently blessed by
  `tests/markup.rs:306`).
- **7. Pipes and colour — PASS.** No `0x1b` on a pipe for `fmt`, `convert`,
  `query`, `hl`, `formats`; `--color=always` emits escapes to a pipe; `NO_COLOR`
  (including empty) and `TERM=dumb` suppress colour on a pty; `--color=bogus`
  exits 1.
- **8. Multiple files — PASS.** Output follows argument order, `-` reads stdin in
  place, and a bad second file leaves the first document complete and
  newline-terminated (exit 2, no partial line).

## Defects, ranked

1. **F1 — `query .`/`..` exits 4 on YAML/TOML with a comment in a mapping.**
   The main TOML and YAML fixtures both fail (`# top comment`). `dq: map child is
   not a pair`. Sources: `src/formats/json.rs:112-119` (Map writer assumes every
   child is a `Pair`), `src/formats/yaml.rs:238-242`,
   `src/formats/toml.rs:222-227` (comments are pushed as map children).
2. **F2 — Comment children corrupt query JSON arrays.** `# c\n- 1\n- 2` prints
   `[,1,2]`; XML/HTML element comments print `[,{…}]`. Cause:
   `src/formats/json.rs:95-109` emits the comma by child index while
   `Node::Comment` writes nothing (`json.rs:157`).
3. **F3 — `query` is unusable on every INI document.** Root children are bare
   `Pair`s, so any query exits 4 `cannot render a bare pair`. Sources:
   `src/formats/ini.rs:5-6,217` (root layout) and `src/formats/json.rs:157-158`.
4. **F5 — HTML raw-text children are emitted unquoted.** Querying a document with
   `<title>`/`<script>` returns `children:[a &amp; b]`, which is not JSON. Cause:
   `src/formats/json.rs:153-156` writes `Node::Raw` verbatim, contradicting the
   `Raw → JSON string` projection in `src/formats/mod.rs`.
5. **F6 — Non-finite floats make invalid JSON.** YAML `.inf`/`.nan` and TOML
   `inf`/`nan` render as bare `inf`/`-inf`/`NaN` through both `query .` and
   `convert --to json`. Cause: `src/formats/json.rs:254-261` and
   `format_float` at `src/formats/json.rs:316-331`.
6. **F12 — Unbounded recursion overflows the stack.** 10k-deep YAML
   (`- - - …`) and 10k-deep HTML abort (SIGABRT, exit 134) in the debug binary;
   the release binary aborts at ~40k (YAML) and ~64k (HTML). YAML compact
   sequences bypass the `MAX_DEPTH` guard (`src/formats/yaml.rs:335-347` vs
   recursion in `parse_item_value`, `src/formats/yaml.rs:472-483`). HTML has no
   depth guard (`src/formats/html.rs:292-324`) and recurses in
   `render_node` (`src/formats/html.rs:585-592`).
7. **F7 — Markup self-conversion does not settle.** `convert --to xml` on an XML
   document wraps the root element in another `<root>`; a second hop wraps again.
   HTML doubles the document wrapper and re-encodes raw text
   (`&amp;` → `&amp;amp;` → `&amp;amp;amp;`). Cause:
   `src/formats/convert.rs:840-843` (`elem_projection` accepts only `Map`, not
   `Elem`) and `src/formats/convert.rs:1029-1032` (Raw re-encoded as text).
8. **F8 — XML rejects a UTF-8 BOM** (`1:1: text before the root element`). Every
   other parser strips it; `src/formats/xml.rs:268-271` does not.
9. **F9 — HTML treats a BOM as text.** `fmt` re-emits it and `query .` returns
   `"\ufeff"`. `src/formats/html.rs:292-295` does not strip it.
10. **F10 — YAML does not treat a lone CR as a line break** (YAML 1.2 does).
    `a: 1\rb: 2\r` becomes a scalar containing `\r` and a sequence.
    `src/formats/yaml.rs:147-159` splits only on LF.
11. **F11 — INI does not treat a lone CR as a line break.** The CR stays in the
    value, then rendering fails with exit 4 `INI values must stay on one line`.
    `src/formats/ini.rs:101-109` (split on LF only) and
    `src/formats/ini.rs:542-545` (renderer rejects `\r`).
12. **F13 — Render errors exit 4, not 2.** The usage text says "2 parse or render
    error", but `fmt` and `query` map render failures to `EXIT_IO`
    (`src/cli/run.rs:368-370`, `src/cli/run.rs:700-702`); `convert` correctly
    uses 2 (`src/cli/run.rs:555`). Visible through F1/F2/F3/F5/F11.
13. **F4 — Prolog/doctype leak into query results.** `query .` prints
    `<?xml…?>`/`<!doctype html>` before the JSON and `[0]` returns the prolog
    instead of the first element (`src/core/traverse.rs:15-22`). Not pinned by a
    new test because `tests/markup.rs:306-325` asserts this shape today; reported
    as a contract conflict with `src/query/print.rs`.
14. **F14 (low) — YAML and HTML accept NUL** as scalar text (YAML forbids it);
    JSON/TOML/XML/INI reject it. `src/formats/yaml.rs` scalar decoding and
    `src/formats/html.rs:331-349`.
15. **F15 (low) — XML does not normalise a lone CR** in text or attribute values
    (XML 1.0 §2.11 requires CR/CRLF → LF). `src/formats/xml.rs:293+`.

When this probe was written no source file was changed. F1, F2, F3, F5, F6,
F7, F8, F9, F10, F11 and F12 are now covered by the un-ignored tests in
`tests/regressions.rs`; F4, F13, F14 and F15 are covered by the fixes and
tests landed in the same commit range.
