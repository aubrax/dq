//! End-to-end tests for CSV and TSV: golden output, quoting, detection, errors,
//! queries and highlighting.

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
    if let Some(mut stdin_pipe) = child.stdin.take() {
        let _ = stdin_pipe.write_all(stdin);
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

fn golden(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/csv")
        .join(name)
}

fn arg(path: &Path) -> String {
    path.to_str().expect("UTF-8 path").to_string()
}

fn sample() -> String {
    arg(&golden("input/sample.csv"))
}

#[test]
fn golden_pretty_minified_and_colour() {
    let input = sample();

    let pretty = run(&["fmt", &input]);
    assert_eq!(code(&pretty), 0, "{}", stderr(&pretty));
    let expected = fs::read_to_string(golden("pretty/sample.csv")).expect("pretty fixture");
    assert_eq!(stdout(&pretty), expected);

    // CSV has no pretty form: `fmt` and `fmt --minify` are identical.
    let minified = run(&["fmt", "--minify", &input]);
    assert_eq!(code(&minified), 0, "{}", stderr(&minified));
    let expected = fs::read_to_string(golden("minify/sample.csv")).expect("minify fixture");
    assert_eq!(stdout(&minified), expected);
    assert_eq!(stdout(&minified), stdout(&pretty));

    let coloured = run(&["fmt", "--color=always", &input]);
    assert_eq!(code(&coloured), 0, "{}", stderr(&coloured));
    let expected = fs::read(golden("pretty.color")).expect("colour fixture");
    assert_eq!(coloured.stdout, expected);
    assert!(stdout(&coloured).contains('\x1b'));
}

#[test]
fn hl_never_is_byte_identical_to_the_input() {
    for name in ["input/sample.csv", "input/data.tsv"] {
        let input = golden(name);
        let output = run(&["hl", "--color=never", &arg(&input)]);
        assert_eq!(code(&output), 0, "{name}: {}", stderr(&output));
        assert_eq!(
            output.stdout,
            fs::read(&input).expect("fixture bytes"),
            "{name}"
        );
    }
}

#[test]
fn quoted_field_keeps_comma_quote_and_newline() {
    let note = run(&["query", "-r", "[0].note", &sample()]);
    assert_eq!(code(&note), 0, "{}", stderr(&note));
    assert_eq!(stdout(&note), "comma, \"quoted\" and a newline\ninside\n");

    let role = run(&["query", "[2].role", &sample()]);
    assert_eq!(code(&role), 0, "{}", stderr(&role));
    assert_eq!(stdout(&role), "\"ops, on-call\"\n");

    let name = run(&["query", "[0].name", &sample()]);
    assert_eq!(stdout(&name), "\"ada\"\n");
}

#[test]
fn crlf_line_endings_are_accepted() {
    let output = run_with_stdin(
        &["query", "--from", "csv", "-r", "[1].a"],
        b"a,b\r\n1,2\r\n3,4\r\n",
    );
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "3\n");
}

#[test]
fn bom_is_stripped_and_a_trailing_blank_line_is_ignored() {
    let bom = run_with_stdin(
        &["query", "--from", "csv", "-r", "[0].a"],
        b"\xef\xbb\xbfa\n1\n",
    );
    assert_eq!(code(&bom), 0, "{}", stderr(&bom));
    assert_eq!(stdout(&bom), "1\n");

    let blank = run_with_stdin(&["query", "--from", "csv", "-r", "[0].a"], b"a,b\n1,2\n\n");
    assert_eq!(code(&blank), 0, "{}", stderr(&blank));
    assert_eq!(stdout(&blank), "1\n");
}

#[test]
fn tsv_extension_and_delimiter_flag_select_tabs() {
    let from_extension = run(&["fmt", "--minify", &arg(&golden("input/data.tsv"))]);
    assert_eq!(code(&from_extension), 0, "{}", stderr(&from_extension));
    assert_eq!(stdout(&from_extension), "name\tnote\nada\tx\nbob\ty\n");

    let literal_tab = run_with_stdin(
        &["query", "--from", "csv", "--delim", "\t", "-r", "[0].b"],
        b"a\tb\n1\t2\n",
    );
    assert_eq!(code(&literal_tab), 0, "{}", stderr(&literal_tab));
    assert_eq!(stdout(&literal_tab), "2\n");

    let escaped_tab = run_with_stdin(
        &["query", "--from", "csv", "--delim=\\t", "-r", "[0].b"],
        b"a\tb\n1\t2\n",
    );
    assert_eq!(code(&escaped_tab), 0, "{}", stderr(&escaped_tab));
    assert_eq!(stdout(&escaped_tab), "2\n");
}

#[test]
fn no_header_yields_sequences() {
    let formatted = run_with_stdin(
        &["fmt", "--from", "csv", "--minify", "--no-header"],
        b"a,b\n1,2\n",
    );
    assert_eq!(code(&formatted), 0, "{}", stderr(&formatted));
    assert_eq!(stdout(&formatted), "a,b\n1,2\n");

    let cell = run_with_stdin(
        &["query", "--from", "csv", "--no-header", "-r", "[1][0]"],
        b"a,b\n1,2\n",
    );
    assert_eq!(code(&cell), 0, "{}", stderr(&cell));
    assert_eq!(stdout(&cell), "1\n");
}

#[test]
fn ragged_rows_name_the_row_and_counts() {
    let output = run_with_stdin(&["fmt", "--from", "csv"], b"a,b\n1\n");
    assert_eq!(code(&output), 2);
    assert!(stdout(&output).is_empty());
    let errors = stderr(&output);
    assert!(errors.contains("row 2"), "{errors:?}");
    assert!(errors.contains("1 fields"), "{errors:?}");
    assert!(errors.contains("expected 2"), "{errors:?}");

    // Without a header the first row sets the width.
    let no_header = run_with_stdin(&["fmt", "--from", "csv", "--no-header"], b"1,2,3\n4\n");
    assert_eq!(code(&no_header), 2);
    assert!(
        stderr(&no_header).contains("row 2"),
        "{:?}",
        stderr(&no_header)
    );
}

#[test]
fn duplicate_header_names_are_rejected() {
    let output = run_with_stdin(&["fmt", "--from", "csv"], b"a,a\n1,2\n");
    assert_eq!(code(&output), 2);
    assert!(stdout(&output).is_empty());
    assert!(
        stderr(&output).contains("duplicate header name 'a'"),
        "{:?}",
        stderr(&output)
    );
}

#[test]
fn bad_delimiters_are_usage_errors() {
    for value in ["::", "\"", "é"] {
        let output = run(&["fmt", "--delim", value]);
        assert_eq!(code(&output), 1, "{value}: {}", stderr(&output));
        assert!(stdout(&output).is_empty(), "{value}");
        assert!(
            stderr(&output).contains("--delim"),
            "{value}: {:?}",
            stderr(&output)
        );
    }
    let missing = run(&["fmt", "--delim"]);
    assert_eq!(code(&missing), 1);
    assert!(stderr(&missing).contains("--delim needs a character"));
}

#[test]
fn fmt_with_semicolon_delimiter_round_trips() {
    let once = run_with_stdin(
        &["fmt", "--from", "csv", "--minify", "--delim", ";"],
        b"a;b\nx;y\n",
    );
    assert_eq!(code(&once), 0, "{}", stderr(&once));
    assert_eq!(stdout(&once), "a;b\nx;y\n");

    let twice = run_with_stdin(
        &["fmt", "--from", "csv", "--minify", "--delim", ";"],
        &once.stdout,
    );
    assert_eq!(code(&twice), 0, "{}", stderr(&twice));
    assert_eq!(stdout(&twice), stdout(&once));
}

#[test]
fn render_parse_render_is_idempotent() {
    let once = run(&["fmt", "--minify", &sample()]);
    assert_eq!(code(&once), 0, "{}", stderr(&once));
    let twice = run_with_stdin(&["fmt", "--minify", "--from", "csv"], &once.stdout);
    assert_eq!(code(&twice), 0, "{}", stderr(&twice));
    assert_eq!(twice.stdout, once.stdout);
}
