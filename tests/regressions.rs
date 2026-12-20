//! Independent probe regressions for the shipped `dq` binary.
//!
//! Each test states behaviour the CLI contract promises (see `src/formats/mod.rs`
//! and `src/query/print.rs`). Tests marked `#[ignore]` pin a defect that is
//! present in `src/` and cannot be fixed from `tests/`; every one is listed in
//! `tests/findings.md`. Run them with:
//!
//! `cargo test --test regressions -- --ignored`
//!
//! The un-ignored tests are behaviour that already holds and should keep
//! holding.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

fn dq() -> Command {
    Command::new(env!("CARGO_BIN_EXE_dq"))
}

fn run_with_stdin(args: &[&str], stdin: &[u8]) -> Output {
    let mut child = dq()
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dq");
    if let Some(mut pipe) = child.stdin.take() {
        let _ = pipe.write_all(stdin);
    }
    child.wait_with_output().expect("wait for dq")
}

fn run(args: &[&str]) -> Output {
    run_with_stdin(args, b"")
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn code(output: &Output) -> i32 {
    output.status.code().expect("dq exited via a code")
}

fn golden(rel: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(rel)
}

fn arg(path: &Path) -> String {
    path.to_str().expect("UTF-8 path").to_string()
}

/// Panic, abort and stack-overflow signals are never a parse error.
fn assert_no_abort(output: &Output, what: &str) {
    let code = output.status.code();
    assert!(
        code.is_some(),
        "{what}: dq died from a signal (stack overflow/abort): {}",
        stderr(output)
    );
    assert_ne!(code, Some(101), "{what}: dq panicked: {}", stderr(output));
    assert_ne!(code, Some(134), "{what}: dq aborted: {}", stderr(output));
}

/// The JSON projection of a query/convert result must itself be JSON: feed it
/// back through `dq fmt --from json`.
fn assert_valid_json(bytes: &[u8], what: &str) {
    let output = run_with_stdin(&["fmt", "--from", "json"], bytes);
    assert_eq!(
        code(&output),
        0,
        "{what}: output is not valid JSON: {:?} (reparse: {})",
        String::from_utf8_lossy(&bytes[..bytes.len().min(200)]),
        stderr(&output)
    );
}

fn strip_ansi(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == 0x1b && bytes.get(index + 1) == Some(&b'[') {
            index += 2;
            while index < bytes.len() && !bytes[index].is_ascii_alphabetic() {
                index += 1;
            }
            index += 1;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    out
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create temp dir");
    dir
}

// ---------------------------------------------------------------------------
// Probe 3: UTF-8 and spans
// ---------------------------------------------------------------------------

fn multibyte_fixtures() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        (
            "json",
            "{\"na\u{ef}ve\":\"caf\u{e9}\",\"\u{65e5}\u{672c}\u{8a9e}\":\"\u{5024}\",\"emoji\":\"\u{1f600}\u{1f389}\",\"comb\":\"e\u{301}\"}\n".into(),
        ),
        (
            "yaml",
            "na\u{ef}ve: caf\u{e9}\n\u{65e5}\u{672c}\u{8a9e}: \u{5024}\nemoji: \u{1f600}\ncomb: e\u{301}\n".into(),
        ),
        (
            "toml",
            "\"na\u{ef}ve\" = \"caf\u{e9}\"\n\"\u{65e5}\u{672c}\u{8a9e}\" = \"\u{5024}\"\nemoji = \"\u{1f600}\"\n".into(),
        ),
        (
            "xml",
            "<r a=\"na\u{ef}ve\" b=\"\u{65e5}\u{672c}\u{8a9e}\"><c>\u{1f600} e\u{301}</c></r>\n".into(),
        ),
        (
            "html",
            "<html><body><p>na\u{ef}ve \u{65e5}\u{672c}\u{8a9e} \u{1f600} e\u{301}</p></body></html>\n".into(),
        ),
        ("csv", "name,note\ncaf\u{e9},\"\u{65e5}\u{672c}, \u{1f600}\"\n".into()),
        (
            "ini",
            "na\u{ef}ve = caf\u{e9}\n\u{65e5}\u{672c}\u{8a9e} = \u{5024}\n".into(),
        ),
    ]
}

#[test]
fn hl_never_is_byte_identical_for_multibyte_text() {
    for (format, input) in multibyte_fixtures() {
        let output = run_with_stdin(&["hl", "--color=never", "--from", format], &input);
        assert_eq!(code(&output), 0, "{format}: {}", stderr(&output));
        assert_eq!(output.stdout, input, "{format}: hl changed bytes");
    }
}

#[test]
fn hl_always_keeps_utf8_and_strips_back_to_the_input() {
    for (format, input) in multibyte_fixtures() {
        let output = run_with_stdin(&["hl", "--color=always", "--from", format], &input);
        assert_eq!(code(&output), 0, "{format}: {}", stderr(&output));
        assert!(
            std::str::from_utf8(&output.stdout).is_ok(),
            "{format}: colour output is not valid UTF-8"
        );
        assert!(
            output.stdout.contains(&0x1b),
            "{format}: --color=always emitted no escapes"
        );
        assert_eq!(
            strip_ansi(&output.stdout),
            input,
            "{format}: escapes changed the text"
        );
    }
}

// ---------------------------------------------------------------------------
// Probe 4: line endings and BOM
// ---------------------------------------------------------------------------

#[test]
fn crlf_round_trips_without_doubling_carriage_returns() {
    let cases = [
        ("json", "json/input/sample.json"),
        ("yaml", "yaml/input/sample.yaml"),
        ("toml", "toml/input/sample.toml"),
        ("xml", "xml/input/sample.xml"),
        ("html", "html/input/sample.html"),
        ("csv", "csv/input/sample.csv"),
        ("ini", "ini/input/sample.ini"),
    ];
    for (format, rel) in cases {
        let source = fs::read(golden(rel)).expect("read fixture");
        let crlf = String::from_utf8_lossy(&source).replace('\n', "\r\n");
        let first = run_with_stdin(&["fmt", "--from", format], crlf.as_bytes());
        assert_eq!(code(&first), 0, "{format}: {}", stderr(&first));
        let second = run_with_stdin(&["fmt", "--from", format], &first.stdout);
        assert_eq!(code(&second), 0, "{format}: {}", stderr(&second));
        assert_eq!(first.stdout, second.stdout, "{format}: not idempotent");
        // Record separators are LF; a CR may only survive inside a CSV field.
        if format != "csv" {
            assert!(
                !first.stdout.contains(&b'\r'),
                "{format}: CR survived formatting"
            );
        }
        assert!(
            !first.stdout.windows(3).any(|w| w == b"\r\r\n"),
            "{format}: CRLF was doubled"
        );
    }
}

#[test]
fn utf8_bom_is_stripped_by_json_yaml_toml_csv_and_ini() {
    // XML and HTML are pinned by `xml_bom_is_accepted` / `html_bom_is_not_content`.
    let cases = [
        ("json", b"{\"a\":1}".as_slice()),
        ("yaml", b"a: 1".as_slice()),
        ("toml", b"a = 1".as_slice()),
        ("csv", b"a\n1".as_slice()),
        ("ini", b"a = 1".as_slice()),
    ];
    for (format, body) in cases {
        let mut input = b"\xef\xbb\xbf".to_vec();
        input.extend_from_slice(body);
        let output = run_with_stdin(&["fmt", "--minify", "--from", format], &input);
        assert_eq!(code(&output), 0, "{format}: {}", stderr(&output));
        assert!(
            !output.stdout.starts_with(b"\xef\xbb\xbf"),
            "{format}: BOM was re-emitted"
        );
    }
}

// ---------------------------------------------------------------------------
// Probe 5: round-trip stability
// ---------------------------------------------------------------------------

#[test]
fn fmt_is_a_fixed_point_for_every_golden_fixture() {
    for (format, dir) in [
        ("json", "json/input"),
        ("yaml", "yaml/input"),
        ("toml", "toml/input"),
        ("xml", "xml/input"),
        ("html", "html/input"),
        ("csv", "csv/input"),
        ("ini", "ini/input"),
    ] {
        for entry in fs::read_dir(golden(dir)).expect("read golden dir") {
            let path = entry.expect("entry").path();
            let source = fs::read(&path).expect("read fixture");
            let first = run_with_stdin(&["fmt", "--from", format], &source);
            assert_eq!(
                code(&first),
                0,
                "{format}/{}: {}",
                path.display(),
                stderr(&first)
            );
            let second = run_with_stdin(&["fmt", "--from", format], &first.stdout);
            assert_eq!(
                code(&second),
                0,
                "{format}/{}: {}",
                path.display(),
                stderr(&second)
            );
            assert_eq!(
                first.stdout,
                second.stdout,
                "{format}/{}: fmt is not idempotent",
                path.display()
            );
        }
    }
}

#[test]
fn minified_output_reparses_for_every_golden_fixture() {
    for (format, dir) in [
        ("json", "json/input"),
        ("yaml", "yaml/input"),
        ("toml", "toml/input"),
        ("xml", "xml/input"),
        ("html", "html/input"),
        ("csv", "csv/input"),
        ("ini", "ini/input"),
    ] {
        for entry in fs::read_dir(golden(dir)).expect("read golden dir") {
            let path = entry.expect("entry").path();
            let source = fs::read(&path).expect("read fixture");
            let minified = run_with_stdin(&["fmt", "--minify", "--from", format], &source);
            assert_eq!(
                code(&minified),
                0,
                "{format}/{}: {}",
                path.display(),
                stderr(&minified)
            );
            let reparsed = run_with_stdin(&["fmt", "--from", format], &minified.stdout);
            assert_eq!(
                code(&reparsed),
                0,
                "{format}/{} minified does not reparse: {}",
                path.display(),
                stderr(&reparsed)
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Probe 7: pipes and colour
// ---------------------------------------------------------------------------

#[test]
fn piped_output_is_plain_and_forced_colour_is_not() {
    let input = b"{\"a\":1,\"b\":[true,null]}";
    let plain = [
        vec!["fmt"],
        vec!["convert", "--to", "yaml"],
        vec!["query", "."],
        vec!["hl"],
    ];
    for args in &plain {
        let output = run_with_stdin(args, input);
        assert_eq!(code(&output), 0, "{args:?}: {}", stderr(&output));
        assert!(
            !output.stdout.contains(&0x1b),
            "{args:?}: a pipe got escape bytes"
        );
    }
    let formats = run(&["formats"]);
    assert!(!formats.stdout.contains(&0x1b), "formats: escape bytes");

    let always = [
        vec!["fmt", "--color=always"],
        vec!["convert", "--to", "yaml", "--color=always"],
        vec!["query", "--color=always", "."],
        vec!["hl", "--color=always"],
    ];
    for args in &always {
        let output = run_with_stdin(args, input);
        assert_eq!(code(&output), 0, "{args:?}: {}", stderr(&output));
        assert!(
            output.stdout.contains(&0x1b),
            "{args:?}: --color=always emitted no escapes"
        );
    }
}

#[test]
fn no_color_and_dumb_term_still_disable_colour_on_a_pipe() {
    let input = b"{\"a\":1}";
    for env in [("NO_COLOR", "1"), ("NO_COLOR", ""), ("TERM", "dumb")] {
        let output = dq()
            .args(["fmt"])
            .env(env.0, env.1)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                child.stdin.take().expect("stdin").write_all(input)?;
                child.wait_with_output()
            })
            .expect("run dq");
        assert!(
            !output.stdout.contains(&0x1b),
            "{}={}: escape bytes to a pipe",
            env.0,
            env.1
        );
    }
}

// ---------------------------------------------------------------------------
// Probe 8: multiple files
// ---------------------------------------------------------------------------

#[test]
fn multiple_files_and_stdin_keep_argument_order() {
    let dir = temp_dir("order");
    let a = dir.join("a.json");
    let b = dir.join("b.json");
    fs::write(&a, "{\"n\":1}\n").expect("write a");
    fs::write(&b, "{\"n\":3}\n").expect("write b");

    let output = run_with_stdin(
        &["fmt", "--minify", &arg(&a), "-", &arg(&b)],
        b"{\"n\":2}\n",
    );
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "{\"n\":1}\n{\"n\":2}\n{\"n\":3}\n");
}

#[test]
fn a_bad_second_file_keeps_the_first_output_complete() {
    let dir = temp_dir("bad-second");
    let good = dir.join("good.json");
    let bad = dir.join("bad.json");
    fs::write(&good, "{\"n\":1}\n").expect("write good");
    fs::write(&bad, "not json\n").expect("write bad");

    let output = run(&["fmt", &arg(&good), &arg(&bad)]);
    assert_eq!(code(&output), 2, "{}", stderr(&output));
    // The first document was emitted as a complete, newline-terminated record.
    assert_eq!(stdout(&output), "{\n  \"n\": 1\n}\n");
}

// ---------------------------------------------------------------------------
// Probe 2: exit codes
// ---------------------------------------------------------------------------

#[test]
fn exit_codes_follow_the_documented_table() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let missing = arg(&manifest.join("target/does-not-exist-dq.json"));
    let dir_arg = arg(manifest);

    let usage: &[&[&str]] = &[
        &[],
        &["nope"],
        &["--bogus"],
        &["formats", "extra"],
        &["fmt", "--from", "nope"],
        &["fmt", "--to", "nope"],
        &["fmt", "--color", "bogus"],
        &["fmt", "--indent", "-1"],
        &["fmt", "--indent", "x"],
        &["fmt", "--delim", "ab"],
        &["fmt", "--minify", "--indent", "2"],
        &["convert"],
        &["convert", "--to", "nope"],
        &["convert", "--to", "json", "--delim", ","],
        &["query"],
        &["query", "["],
        &["query", "--from", "nope", "."],
    ];
    for args in usage {
        let output = run_with_stdin(args, b"{}");
        assert_eq!(code(&output), 1, "{args:?}: {}", stderr(&output));
    }

    // 0: a successful, non-empty query.
    assert_eq!(code(&run_with_stdin(&["query", ".."], b"{\"a\":1}")), 0);
    // 0: the largest indent is legal; one more is a usage error.
    assert_eq!(
        code(&run_with_stdin(&["fmt", "--indent", "64"], b"{\"a\":1}")),
        0
    );
    assert_eq!(
        code(&run_with_stdin(&["fmt", "--indent", "65"], b"{\"a\":1}")),
        1
    );
    assert_eq!(
        code(&run_with_stdin(
            &["fmt", "--indent", "18446744073709551615"],
            b"{\"a\":1}"
        )),
        1
    );
    // 2: parse errors.
    assert_eq!(
        code(&run_with_stdin(&["fmt", "--from", "json"], b"")),
        2,
        "empty document"
    );
    assert_eq!(
        code(&run_with_stdin(&["fmt", "--from", "json"], b"\xff\xfe")),
        2,
        "invalid UTF-8"
    );
    // 3: an empty query result.
    assert_eq!(code(&run_with_stdin(&["query", ".nope"], b"{\"a\":1}")), 3);
    // 4: I/O failures.
    assert_eq!(code(&run(&["fmt", &missing])), 4, "missing file");
    assert_eq!(code(&run(&["fmt", &dir_arg])), 4, "directory as file");
    assert_eq!(code(&run(&["hl", &missing])), 4, "missing file for hl");
    assert_eq!(
        code(&run(&["query", ".a", &missing])),
        4,
        "missing file for query"
    );

    // An unreadable file is an I/O error, not a panic.
    let unreadable = temp_dir("unreadable").join("secret.json");
    fs::write(&unreadable, "{\"a\":1}\n").expect("write unreadable");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o000)).expect("chmod");
        let output = run(&["fmt", &arg(&unreadable)]);
        // Restore so the temp directory can be cleaned up by the OS later.
        let _ = fs::set_permissions(&unreadable, fs::Permissions::from_mode(0o644));
        assert_eq!(code(&output), 4, "unreadable file: {}", stderr(&output));
    }
}

// ---------------------------------------------------------------------------
// Probe 6: query semantics (these hold today)
// ---------------------------------------------------------------------------

#[test]
fn bracket_each_walks_map_values_in_document_order() {
    let output = run_with_stdin(&["query", "[]"], br#"{"b":2,"a":1,"b":3}"#);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "2\n1\n3\n");
}

#[test]
fn raw_prints_null_bool_float_and_multiline_strings() {
    let data = br#"{"n":null,"b":true,"f":1.5,"s":"a\nb"}"#;
    for (expr, expected) in [
        (".n", "null\n"),
        (".b", "true\n"),
        (".f", "1.5\n"),
        (".s", "a\nb\n"),
    ] {
        let output = run_with_stdin(&["query", "-r", expr], data);
        assert_eq!(code(&output), 0, "{expr}: {}", stderr(&output));
        assert_eq!(stdout(&output), expected, "{expr}");
    }
}

// ---------------------------------------------------------------------------
// Probe 1/6: depth. `src/` has no bound on YAML compact sequences or HTML
// nesting, so the debug binary overflows its stack on the 10k-deep documents
// the brief names. Same finding F12.
// ---------------------------------------------------------------------------

#[test]
fn ten_thousand_deep_yaml_is_a_parse_error_not_an_abort() {
    let mut input = Vec::new();
    for _ in 0..10_000 {
        input.extend_from_slice(b"- ");
    }
    input.extend_from_slice(b"1\n");
    let output = run_with_stdin(&["fmt", "--from", "yaml"], &input);
    assert_no_abort(&output, "10k-deep YAML");
    assert_eq!(code(&output), 2, "{}", stderr(&output));
    assert!(stderr(&output).contains("256"), "{}", stderr(&output));
}

#[test]
fn ten_thousand_deep_html_is_a_parse_error_not_an_abort() {
    let mut input = Vec::new();
    for _ in 0..10_000 {
        input.extend_from_slice(b"<div>");
    }
    input.push(b'x');
    for _ in 0..10_000 {
        input.extend_from_slice(b"</div>");
    }
    let output = run_with_stdin(&["fmt", "--from", "html"], &input);
    assert_no_abort(&output, "10k-deep HTML");
    assert_eq!(code(&output), 2, "{}", stderr(&output));
    assert!(stderr(&output).contains("256"), "{}", stderr(&output));
}

#[test]
fn ten_thousand_deep_json_and_xml_are_parse_errors_not_aborts() {
    let json = format!("{}1{}", "[".repeat(10_000), "]".repeat(10_000));
    let xml = format!("{}1{}", "<a>".repeat(10_000), "</a>".repeat(10_000));
    for (format, input) in [("json", json), ("xml", xml)] {
        let output = run_with_stdin(&["fmt", "--from", format], input.as_bytes());
        assert_no_abort(&output, &format!("10k-deep {format}"));
        assert_eq!(code(&output), 2, "{format}: {}", stderr(&output));
        assert!(
            stderr(&output).contains("256"),
            "{format}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn recursive_descent_terminates_on_ten_thousand_deep_yaml() {
    let mut input = Vec::new();
    for _ in 0..10_000 {
        input.extend_from_slice(b"- ");
    }
    input.extend_from_slice(b"1\n");
    let output = run_with_stdin(&["query", "..", "--from", "yaml"], &input);
    assert_no_abort(&output, "10k-deep YAML `..`");
    assert_eq!(code(&output), 2, "{}", stderr(&output));
    assert!(stdout(&output).is_empty());
    assert!(stderr(&output).contains("256"), "{}", stderr(&output));
}

// ---------------------------------------------------------------------------
// Probe 1/3/5: query projection of comments, pairs, Raw text and non-finite
// floats. Findings F1, F2, F3, F5, F6.
// ---------------------------------------------------------------------------

#[test]
fn yaml_map_comment_projects_as_json() {
    let output = run_with_stdin(&["query", ".", "--from", "yaml"], b"# c\nname: x\n");
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "{\"name\":\"x\"}\n");
}

#[test]
fn toml_map_comment_projects_as_json() {
    let output = run_with_stdin(&["query", ".", "--from", "toml"], b"# c\na = 1\n");
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "{\"a\":1}\n");
}

#[test]
fn yaml_sequence_comment_projects_as_json() {
    let output = run_with_stdin(&["query", ".", "--from", "yaml"], b"# c\n- 1\n- 2\n");
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "[1,2]\n");
}

#[test]
fn xml_element_comment_projects_as_json() {
    let output = run_with_stdin(&["query", ".", "--from", "xml"], b"<r><!--c--><a>1</a></r>");
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "{\"tag\":\"r\",\"attrs\":{},\"children\":[{\"tag\":\"a\",\"attrs\":{},\"children\":[\"1\"]}]}\n"
    );
}

#[test]
fn html_element_comment_projects_as_json() {
    let output = run_with_stdin(
        &["query", ".", "--from", "html"],
        b"<div><!--c--><p>x</p></div>",
    );
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_valid_json(&output.stdout, "html comment projection");
    assert_eq!(
        stdout(&output),
        "{\"tag\":\"div\",\"attrs\":{},\"children\":[{\"tag\":\"p\",\"attrs\":{},\"children\":[\"x\"]}]}\n"
    );
}

#[test]
fn ini_query_projects_the_root_mapping() {
    let output = run_with_stdin(&["query", ".", "--from", "ini"], b"a = 1\nb = 2\n");
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "{\"a\":\"1\",\"b\":\"2\"}\n");
}

#[test]
fn html_rawtext_query_is_json() {
    let output = run_with_stdin(
        &["query", ".", "--from", "html"],
        b"<html><head><title>a &amp; b</title></head></html>",
    );
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_valid_json(&output.stdout, "html <title> projection");
}

#[test]
fn yaml_non_finite_floats_are_render_errors() {
    // JSON has no inf/nan, so the projection names the value and exits 2.
    for (source, value) in [
        ("a: .inf\n", "inf"),
        ("a: -.inf\n", "-inf"),
        ("a: .nan\n", "NaN"),
    ] {
        for args in [
            vec!["convert", "--to", "json", "--from", "yaml"],
            vec!["query", ".", "--from", "yaml"],
        ] {
            let output = run_with_stdin(&args, source.as_bytes());
            assert_eq!(code(&output), 2, "{args:?} {source:?}: {}", stderr(&output));
            assert!(
                stdout(&output).is_empty(),
                "{args:?} {source:?}: wrote a value"
            );
            assert!(
                stderr(&output).contains(value),
                "{args:?} {source:?}: error does not name {value:?}: {}",
                stderr(&output)
            );
        }
    }
}

#[test]
fn toml_non_finite_floats_are_render_errors() {
    for (source, value) in [
        ("a = inf\n", "inf"),
        ("a = -inf\n", "-inf"),
        ("a = nan\n", "NaN"),
    ] {
        for args in [
            vec!["convert", "--to", "json", "--from", "toml"],
            vec!["query", ".", "--from", "toml"],
        ] {
            let output = run_with_stdin(&args, source.as_bytes());
            assert_eq!(code(&output), 2, "{args:?} {source:?}: {}", stderr(&output));
            assert!(
                stdout(&output).is_empty(),
                "{args:?} {source:?}: wrote a value"
            );
            assert!(
                stderr(&output).contains(value),
                "{args:?} {source:?}: error does not name {value:?}: {}",
                stderr(&output)
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Probe 6: the document root. Finding F4 (prolog/doctype leaking) and F13
// (render errors exiting 4).
// ---------------------------------------------------------------------------

#[test]
fn prolog_and_doctype_are_not_query_values() {
    let xml = b"<?xml version=\"1.0\"?>\n<root><item>one</item></root>";
    let xml_value = "{\"tag\":\"root\",\"attrs\":{},\"children\":[{\"tag\":\"item\",\"attrs\":{},\"children\":[\"one\"]}]}\n";
    // `.` and `[0]` agree: the root element is the first document value.
    for expr in [".", ".[0]"] {
        let output = run_with_stdin(&["query", "--from", "xml", expr], xml);
        assert_eq!(code(&output), 0, "{expr}: {}", stderr(&output));
        assert_eq!(stdout(&output), xml_value, "{expr}");
    }

    let html = b"<!doctype html><html><body><p>x</p></body></html>";
    let html_value = "{\"tag\":\"html\",\"attrs\":{},\"children\":[{\"tag\":\"body\",\"attrs\":{},\"children\":[{\"tag\":\"p\",\"attrs\":{},\"children\":[\"x\"]}]}]}\n";
    for expr in [".", ".[0]"] {
        let output = run_with_stdin(&["query", "--from", "html", expr], html);
        assert_eq!(code(&output), 0, "{expr}: {}", stderr(&output));
        assert_eq!(stdout(&output), html_value, "{expr}");
    }

    // A document with metadata only has no content: nothing, not the prolog.
    let doctype_only = run_with_stdin(&["query", ".", "--from", "html"], b"<!doctype html>");
    assert_eq!(code(&doctype_only), 3, "{}", stderr(&doctype_only));
    assert!(stdout(&doctype_only).is_empty());

    // A multi-document stream keeps one value per document.
    let stream = run_with_stdin(&["query", ".", "--from", "yaml"], b"a: 1\n---\nb: 2\n");
    assert_eq!(code(&stream), 0, "{}", stderr(&stream));
    assert_eq!(stdout(&stream), "{\"a\":1}\n{\"b\":2}\n");
}

#[test]
fn render_errors_exit_2() {
    // `query`: a non-finite float has no JSON projection (F6).
    let query = run_with_stdin(&["query", ".", "--from", "yaml"], b"a: .inf\n");
    assert_eq!(code(&query), 2, "{}", stderr(&query));
    // `fmt`: an INI section name containing '[' parses but cannot be rendered;
    // the exit code is the render-error contract, not an I/O failure.
    let fmt = run_with_stdin(&["fmt", "--from", "ini"], b"[a[b]\nx = 1\n");
    assert_eq!(code(&fmt), 2, "{}", stderr(&fmt));
}

// ---------------------------------------------------------------------------
// Probe 4: BOM and lone CR per format. Findings F8, F9, F10, F11.
// ---------------------------------------------------------------------------

#[test]
fn xml_bom_is_accepted() {
    let output = run_with_stdin(
        &["fmt", "--minify", "--from", "xml"],
        b"\xef\xbb\xbf<r><a>1</a></r>",
    );
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "<r><a>1</a></r>\n");
}

#[test]
fn html_bom_is_not_content() {
    let formatted = run_with_stdin(
        &["fmt", "--minify", "--from", "html"],
        b"\xef\xbb\xbf<p>x</p>",
    );
    assert_eq!(code(&formatted), 0, "{}", stderr(&formatted));
    assert_eq!(stdout(&formatted), "<p>x</p>\n");

    let dot = run_with_stdin(&["query", ".", "--from", "html"], b"\xef\xbb\xbf<p>x</p>");
    assert_eq!(code(&dot), 0, "{}", stderr(&dot));
    assert_eq!(
        stdout(&dot),
        "{\"tag\":\"p\",\"attrs\":{},\"children\":[\"x\"]}\n"
    );
}

#[test]
fn yaml_lone_cr_is_a_line_break() {
    let output = run_with_stdin(&["fmt", "--from", "yaml"], b"a: 1\rb: 2\r");
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "a: 1\nb: 2\n");
}

#[test]
fn ini_lone_cr_is_a_line_break() {
    let output = run_with_stdin(&["fmt", "--from", "ini"], b"a = 1\rb = 2\r");
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "a = 1\nb = 2\n");
}

#[test]
fn yaml_rejects_a_literal_nul_with_line_and_column() {
    let output = run_with_stdin(&["fmt", "--from", "yaml"], b"a: x\x00y\n");
    assert_no_abort(&output, "YAML NUL");
    assert_eq!(code(&output), 2, "{}", stderr(&output));
    let err = stderr(&output);
    assert!(err.contains("NUL"), "{err:?}");
    assert!(err.contains("1:5"), "{err:?}");
    assert!(stdout(&output).is_empty());
}

#[test]
fn html_replaces_nul_with_replacement_character() {
    let output = run_with_stdin(
        &["fmt", "--minify", "--from", "html"],
        b"<p title=\"a\x00b\">c\x00d</p>",
    );
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "<p title=\"a\u{fffd}b\">c\u{fffd}d</p>\n");

    let dot = run_with_stdin(&["query", ".", "--from", "html"], b"<p>a\x00b</p>");
    assert_eq!(code(&dot), 0, "{}", stderr(&dot));
    assert_eq!(
        stdout(&dot),
        "{\"tag\":\"p\",\"attrs\":{},\"children\":[\"a\u{fffd}b\"]}\n"
    );
}

#[test]
fn xml_normalises_cr_and_crlf_to_lf_in_text_and_attributes() {
    let source = b"<a x=\"1\r\n2\r3\">t\r\n4\r5</a>";
    let output = run_with_stdin(&["query", ".", "--from", "xml"], source);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        "{\"tag\":\"a\",\"attrs\":{\"x\":\"1\\n2\\n3\"},\"children\":[\"t\\n4\\n5\"]}\n"
    );
}

// ---------------------------------------------------------------------------
// Probe 5: converting a markup document to its own format must settle.
// Finding F7.
// ---------------------------------------------------------------------------

fn assert_self_conversion_settles(format: &str, fixture: &str) {
    let source = fs::read(golden(fixture)).expect("read fixture");
    let hop1 = run_with_stdin(&["convert", "--to", format, "--from", format], &source);
    assert_eq!(code(&hop1), 0, "{fixture} hop 1: {}", stderr(&hop1));
    let hop2 = run_with_stdin(&["convert", "--to", format, "--from", format], &hop1.stdout);
    assert_eq!(code(&hop2), 0, "{fixture} hop 2: {}", stderr(&hop2));
    assert_eq!(
        stdout(&hop1),
        stdout(&hop2),
        "{fixture}: {format} -> {format} is not stable after the first hop"
    );
}

#[test]
fn xml_to_xml_conversion_settles() {
    assert_self_conversion_settles("xml", "xml/input/sample.xml");
}

#[test]
fn html_to_html_conversion_settles() {
    assert_self_conversion_settles("html", "html/input/sample.html");
}

#[test]
fn markup_self_conversion_keeps_rawtext_and_cdata_verbatim() {
    let cases = [
        (
            "html",
            "<html><body><script>if (a < b) {}</script><pre>x  y</pre></body></html>",
            "<script>if (a < b) {}</script>",
        ),
        (
            "xml",
            "<root><data><![CDATA[x < y && z]]></data></root>",
            "<![CDATA[x < y && z]]>",
        ),
    ];
    for (format, source, raw) in cases {
        let hop1 = run_with_stdin(
            &["convert", "--to", format, "--from", format, "--minify"],
            source.as_bytes(),
        );
        assert_eq!(code(&hop1), 0, "{format} hop 1: {}", stderr(&hop1));
        let text = stdout(&hop1);
        assert!(text.contains(raw), "{format}: raw text changed: {text}");
        let hop2 = run_with_stdin(
            &["convert", "--to", format, "--from", format, "--minify"],
            &hop1.stdout,
        );
        assert_eq!(code(&hop2), 0, "{format} hop 2: {}", stderr(&hop2));
        assert_eq!(stdout(&hop1), stdout(&hop2), "{format} did not settle");
    }
}

// ---------------------------------------------------------------------------
// Correctness blockers: YAML escapes and quoting, canonical scalars, control
// characters, query integer precision, markup void keys/comments, Raw tokens.
// ---------------------------------------------------------------------------

#[test]
fn yaml_hex_escapes_reject_non_ascii_without_panicking() {
    for input in [
        "a: \"\\x€€\"\n",
        "a: \"\\u€€\"\n",
        "a: \"\\U€€\"\n",
        "a: \"\\x1\"\n",
        "a: \"\\u123\"\n",
        "a: \"\\U1234567\"\n",
        "a: \"\\xzz\"\n",
    ] {
        let output = run_with_stdin(&["fmt", "--from", "yaml"], input.as_bytes());
        assert_no_abort(&output, &format!("{input:?}"));
        assert_eq!(code(&output), 2, "{input:?}: {}", stderr(&output));
        let err = stderr(&output);
        assert!(err.contains("1:"), "{input:?}: {err:?}");
        assert!(
            err.contains("hexadecimal") || err.contains("escape"),
            "{input:?}: {err:?}"
        );
    }
    let valid = run_with_stdin(
        &["query", "--from", "yaml", "-r", ".a"],
        b"a: \"\\x41\\u0042\\U00000043\"\n",
    );
    assert_eq!(code(&valid), 0, "{}", stderr(&valid));
    assert_eq!(stdout(&valid), "ABC\n");
}

#[test]
fn convert_scalar_matrix_reparses_in_every_target() {
    let sources: &[(&str, &str)] = &[
        ("json", r#"{"s":"str","i":31,"f":2.5,"b":true,"n":null}"#),
        ("yaml", "s: str\ni: 0x1f\nf: 2.5\nb: True\nn: ~\n"),
        ("yaml", "i: 0x1f\nf: .inf\ng: -.inf\nh: .nan\nb: True\n"),
        ("toml", "s = \"str\"\ni = 0x1f\nf = 2.5\nb = true\n"),
        ("toml", "i = 0x1f\nf = inf\ng = -inf\nh = nan\nb = true\n"),
    ];
    for (source, data) in sources {
        let has_null = data.contains("null") || data.contains("~");
        let nonfinite = data.contains(".inf")
            || data.contains(".nan")
            || data.contains("inf")
            || data.contains("nan");
        for target in ["json", "yaml", "toml"] {
            let output = run_with_stdin(
                &["convert", "--from", source, "--to", target, "--minify", "-"],
                data.as_bytes(),
            );
            let expected_error = (target == "toml" && has_null) || (target == "json" && nonfinite);
            if expected_error {
                assert_eq!(
                    code(&output),
                    2,
                    "{source}->{target} {data:?}: {}",
                    stderr(&output)
                );
                continue;
            }
            assert_eq!(
                code(&output),
                0,
                "{source}->{target} {data:?}: {}",
                stderr(&output)
            );
            let reparsed = run_with_stdin(&["fmt", "--from", target, "--minify"], &output.stdout);
            assert_eq!(
                code(&reparsed),
                0,
                "{source}->{target} output does not reparse: {:?}: {}",
                String::from_utf8_lossy(&output.stdout),
                stderr(&reparsed)
            );
        }
    }

    let yaml_to_toml = run_with_stdin(
        &["convert", "--from", "yaml", "--to", "toml", "--minify", "-"],
        b"a: True\nb: 0x1f\nc: .inf\nd: .nan\n",
    );
    assert_eq!(code(&yaml_to_toml), 0, "{}", stderr(&yaml_to_toml));
    assert_eq!(stdout(&yaml_to_toml), "a=true\nb=31\nc=inf\nd=nan\n");

    let toml_to_yaml = run_with_stdin(
        &["convert", "--from", "toml", "--to", "yaml", "--minify", "-"],
        b"a = true\nb = 0x1f\nc = inf\nd = nan\n",
    );
    assert_eq!(code(&toml_to_yaml), 0, "{}", stderr(&toml_to_yaml));
    assert_eq!(
        stdout(&toml_to_yaml),
        "{a: true, b: 31, c: .inf, d: .nan}\n"
    );
}

#[test]
fn yaml_renderer_escapes_carriage_return_and_controls() {
    let cases = [
        (r#"{"a":"x\ry"}"#, r#"{"a":"x\ry"}"#),
        (r#"{"a":"x\u0000y"}"#, r#"{"a":"x\u0000y"}"#),
        (r#"{"a":"x\u001fy"}"#, r#"{"a":"x\u001fy"}"#),
    ];
    for (input, expected_json) in cases {
        let yaml = run_with_stdin(
            &["convert", "--from", "json", "--to", "yaml", "--minify", "-"],
            input.as_bytes(),
        );
        assert_eq!(code(&yaml), 0, "{input}: {}", stderr(&yaml));
        let yaml_text = stdout(&yaml);
        assert!(
            !yaml_text.contains('\r') && !yaml_text.contains('\0') && !yaml_text.contains('\u{1f}'),
            "{input}: raw control leaked: {yaml_text:?}"
        );
        let formatted =
            run_with_stdin(&["fmt", "--from", "yaml", "--minify"], yaml_text.as_bytes());
        assert_eq!(
            code(&formatted),
            0,
            "{input} -> {yaml_text:?}: {}",
            stderr(&formatted)
        );
        let json = run_with_stdin(
            &["convert", "--from", "yaml", "--to", "json", "--minify", "-"],
            yaml_text.as_bytes(),
        );
        assert_eq!(code(&json), 0, "{input}: {}", stderr(&json));
        assert_eq!(
            stdout(&json),
            format!("{expected_json}\n"),
            "{input} did not round-trip"
        );
    }
}

#[test]
fn yaml_quotes_document_end_and_merge_keys_round_trip() {
    for input in [r#"{"a":"...","<<":"v"}"#, r#"{"<<x":"v"}"#] {
        let yaml = run_with_stdin(
            &["convert", "--from", "json", "--to", "yaml", "--minify", "-"],
            input.as_bytes(),
        );
        assert_eq!(code(&yaml), 0, "{input}: {}", stderr(&yaml));
        let yaml_text = stdout(&yaml);
        if input.contains("...") {
            assert!(yaml_text.contains("\"...\""), "{yaml_text}");
            assert!(yaml_text.contains("\"<<\""), "{yaml_text}");
        } else {
            assert!(yaml_text.contains("\"<<x\""), "{yaml_text}");
        }
        let json = run_with_stdin(
            &["convert", "--from", "yaml", "--to", "json", "--minify", "-"],
            yaml_text.as_bytes(),
        );
        assert_eq!(code(&json), 0, "{input}: {}", stderr(&json));
        assert_eq!(stdout(&json), format!("{input}\n"), "{input}");
    }

    let quoted = run_with_stdin(&["fmt", "--from", "yaml", "--minify"], b"\"<<\": v\n");
    assert_eq!(code(&quoted), 0, "{}", stderr(&quoted));
    assert_eq!(stdout(&quoted), "{\"<<\": v}\n");

    let plain = run_with_stdin(&["fmt", "--from", "yaml"], b"<<: v\n");
    assert_eq!(code(&plain), 2, "{}", stderr(&plain));
    assert!(stderr(&plain).contains("merge keys"), "{}", stderr(&plain));
}

#[test]
fn query_compares_i64_exactly_and_parsers_reject_overflow() {
    let data = "[9007199254740992,9007199254740993]";
    let high = run_with_stdin(
        &["query", "--from", "json", ".[] [. == 9007199254740993]"],
        data.as_bytes(),
    );
    assert_eq!(code(&high), 0, "{}", stderr(&high));
    assert_eq!(stdout(&high), "9007199254740993\n");

    let low = run_with_stdin(
        &["query", "--from", "json", ".[] [. == 9007199254740992]"],
        data.as_bytes(),
    );
    assert_eq!(code(&low), 0, "{}", stderr(&low));
    assert_eq!(stdout(&low), "9007199254740992\n");

    let none = run_with_stdin(
        &["query", "--from", "json", ".[] [. == 9007199254740993]"],
        b"[9007199254740992]",
    );
    assert_eq!(code(&none), 3, "{}", stderr(&none));

    let bad = run_with_stdin(
        &["query", "--from", "json", ".[.a == 9223372036854775808]"],
        br#"{"a":1}"#,
    );
    assert_eq!(code(&bad), 1, "{}", stderr(&bad));
    assert!(
        stderr(&bad).contains("range") || stderr(&bad).contains("column"),
        "{}",
        stderr(&bad)
    );

    let extremes = [
        (
            "json",
            r#"{"min":-9223372036854775808,"max":9223372036854775807}"#,
        ),
        (
            "yaml",
            "min: -9223372036854775808\nmax: 9223372036854775807\n",
        ),
        (
            "toml",
            "min = -9223372036854775808\nmax = 9223372036854775807\n",
        ),
    ];
    for (format, data) in extremes {
        let check = run_with_stdin(&["fmt", "--from", format, "--minify"], data.as_bytes());
        assert_eq!(code(&check), 0, "{format}: {}", stderr(&check));
        let min = run_with_stdin(&["query", "--from", format, "-r", ".min"], data.as_bytes());
        assert_eq!(code(&min), 0, "{format}: {}", stderr(&min));
        assert_eq!(stdout(&min), "-9223372036854775808\n", "{format} min");
        let max = run_with_stdin(&["query", "--from", format, "-r", ".max"], data.as_bytes());
        assert_eq!(code(&max), 0, "{format}: {}", stderr(&max));
        assert_eq!(stdout(&max), "9223372036854775807\n", "{format} max");
    }

    for (format, data) in [
        ("json", r#"{"a":9223372036854775808}"#),
        ("yaml", "a: 9223372036854775808\n"),
        ("toml", "a = 9223372036854775808\n"),
    ] {
        let output = run_with_stdin(&["fmt", "--from", format], data.as_bytes());
        assert_eq!(code(&output), 2, "{format}: {}", stderr(&output));
        assert!(
            stderr(&output).contains("1:"),
            "{format}: {}",
            stderr(&output)
        );
    }

    for op in ["==", "!=", "<", "<=", ">", ">="] {
        let expr = format!(".[.a {op} 1]");
        let output = run_with_stdin(&["query", "--from", "yaml", expr.as_str()], b"a: .nan\n");
        assert_eq!(code(&output), 3, "{expr}: {}", stderr(&output));
    }

    let high_float = run_with_stdin(
        &["query", "--from", "json", ".[] [. > 9223372036854775807]"],
        b"[1e300]",
    );
    assert_eq!(code(&high_float), 0, "{}", stderr(&high_float));
    assert_eq!(stdout(&high_float), "1e300\n");
    let low_float = run_with_stdin(
        &["query", "--from", "json", ".[] [. < -9223372036854775808]"],
        b"[-1e300]",
    );
    assert_eq!(code(&low_float), 0, "{}", stderr(&low_float));
    assert_eq!(stdout(&low_float), "-1e300\n");
}

#[test]
fn convert_void_keys_with_children_become_entry() {
    let map_key = run_with_stdin(
        &["convert", "--from", "json", "--to", "html", "--minify", "-"],
        br#"{"br":{"a":1}}"#,
    );
    assert_eq!(code(&map_key), 0, "{}", stderr(&map_key));
    let text = stdout(&map_key);
    assert!(
        text.contains("<entry name=\"br\"><a>1</a></entry>"),
        "{text}"
    );
    assert!(!text.contains("<br>"), "{text}");

    let projected = run_with_stdin(
        &["convert", "--from", "json", "--to", "html", "--minify", "-"],
        br#"{"tag":"br","attrs":{},"children":[{"tag":"a","attrs":{},"children":["1"]}]}"#,
    );
    assert_eq!(code(&projected), 0, "{}", stderr(&projected));
    let text = stdout(&projected);
    assert!(text.contains("<entry name=\"br\">"), "{text}");
    assert!(text.contains("<a>1</a>"), "{text}");
    assert!(!text.contains("<br>"), "{text}");

    let empty = run_with_stdin(
        &["convert", "--from", "json", "--to", "html", "--minify", "-"],
        br#"{"tag":"br","attrs":{},"children":[]}"#,
    );
    assert_eq!(code(&empty), 0, "{}", stderr(&empty));
    assert!(stdout(&empty).contains("<br>"), "{}", stdout(&empty));

    for output in [&map_key, &projected] {
        let reparsed = run_with_stdin(&["fmt", "--from", "html", "--minify"], &output.stdout);
        assert_eq!(code(&reparsed), 0, "{}", stderr(&reparsed));
    }
}

#[test]
fn convert_keeps_root_comments_for_markup_targets() {
    let comment = b"<!-- top --><doc><a>1</a></doc>";
    for target in ["xml", "html"] {
        let output = run_with_stdin(
            &["convert", "--from", "xml", "--to", target, "--minify", "-"],
            comment,
        );
        assert_eq!(code(&output), 0, "{target}: {}", stderr(&output));
        let text = stdout(&output);
        assert!(
            text.contains("<!-- top -->"),
            "{target}: comment dropped: {text}"
        );
        let reparsed = run_with_stdin(&["fmt", "--from", target, "--minify"], text.as_bytes());
        assert_eq!(
            code(&reparsed),
            0,
            "{target}: output does not reparse: {}: {text}",
            stderr(&reparsed)
        );
    }

    let yaml = run_with_stdin(
        &["convert", "--from", "yaml", "--to", "xml", "--minify", "-"],
        b"# top\na: 1\n",
    );
    assert_eq!(code(&yaml), 0, "{}", stderr(&yaml));
    let text = stdout(&yaml);
    assert!(text.contains("<!--") && text.contains("top"), "{text}");
    let reparsed = run_with_stdin(&["fmt", "--from", "xml", "--minify"], text.as_bytes());
    assert_eq!(
        code(&reparsed),
        0,
        "yaml comment XML does not reparse: {}: {text}",
        stderr(&reparsed)
    );
}

#[test]
fn convert_projects_raw_tokens_across_formats_as_escaped_text() {
    let html_to_xml = run_with_stdin(
        &["convert", "--from", "html", "--to", "xml", "--minify", "-"],
        b"<script>if (a < b)</script>",
    );
    assert_eq!(code(&html_to_xml), 0, "{}", stderr(&html_to_xml));
    let xml = stdout(&html_to_xml);
    assert!(xml.contains("&lt;"), "{xml}");
    assert!(!xml.contains("if (a < b)"), "{xml}");
    let reparsed = run_with_stdin(&["fmt", "--from", "xml", "--minify"], xml.as_bytes());
    assert_eq!(
        code(&reparsed),
        0,
        "XML does not reparse: {}: {xml}",
        stderr(&reparsed)
    );

    let xml_to_html = run_with_stdin(
        &["convert", "--from", "xml", "--to", "html", "--minify", "-"],
        b"<root><data><![CDATA[x < y && z]]></data></root>",
    );
    assert_eq!(code(&xml_to_html), 0, "{}", stderr(&xml_to_html));
    let html = stdout(&xml_to_html);
    assert!(html.contains("x &lt; y &amp;&amp; z"), "{html}");
    assert!(!html.contains("<![CDATA["), "{html}");
    assert!(!html.contains("<!--"), "{html}");
    let reparsed = run_with_stdin(&["fmt", "--from", "html", "--minify"], html.as_bytes());
    assert_eq!(
        code(&reparsed),
        0,
        "HTML does not reparse: {}: {html}",
        stderr(&reparsed)
    );

    let same_html = run_with_stdin(
        &["convert", "--from", "html", "--to", "html", "--minify", "-"],
        b"<script>if (a < b) {}</script>",
    );
    assert_eq!(code(&same_html), 0, "{}", stderr(&same_html));
    assert!(
        stdout(&same_html).contains("<script>if (a < b) {}</script>"),
        "{}",
        stdout(&same_html)
    );
    let same_xml = run_with_stdin(
        &["convert", "--from", "xml", "--to", "xml", "--minify", "-"],
        b"<root><data><![CDATA[x < y && z]]></data></root>",
    );
    assert_eq!(code(&same_xml), 0, "{}", stderr(&same_xml));
    assert!(
        stdout(&same_xml).contains("<![CDATA[x < y && z]]>"),
        "{}",
        stdout(&same_xml)
    );
}
