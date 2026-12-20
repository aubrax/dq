//! End-to-end tests for the `dq` binary: formatting, flags and exit codes.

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
        // The child may exit before reading (usage errors); broken pipes are fine.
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

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/json")
}

fn golden(name: &str) -> String {
    golden_dir()
        .join(name)
        .to_str()
        .expect("UTF-8 path")
        .to_string()
}

fn case_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read golden directory")
        .map(|entry| {
            entry
                .expect("directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn golden_pretty_and_minified() {
    for name in case_names(&golden_dir().join("input")) {
        let input = golden(&format!("input/{name}"));

        let pretty = run(&["fmt", &input]);
        assert_eq!(code(&pretty), 0, "{name}: {}", stderr(&pretty));
        let expected =
            fs::read_to_string(golden_dir().join("pretty").join(&name)).expect("pretty fixture");
        assert_eq!(stdout(&pretty), expected, "pretty output for {name}");

        let minified = run(&["fmt", "--minify", &input]);
        assert_eq!(code(&minified), 0, "{name}: {}", stderr(&minified));
        let expected =
            fs::read_to_string(golden_dir().join("minify").join(&name)).expect("minify fixture");
        assert_eq!(stdout(&minified), expected, "minified output for {name}");
    }
}

#[test]
fn golden_parse_errors() {
    let dir = golden_dir().join("invalid");
    for name in case_names(&dir) {
        if !name.ends_with(".json") {
            continue;
        }
        let input = golden(&format!("invalid/{name}"));
        let output = run(&["fmt", &input]);
        assert_eq!(code(&output), 2, "{name}: {}", stderr(&output));
        assert!(stdout(&output).is_empty(), "{name} wrote to stdout");
        let expected = fs::read_to_string(dir.join(format!("{name}.err"))).expect("error fixture");
        let expected = expected.trim();
        let actual = stderr(&output);
        assert!(
            actual.contains(expected),
            "{name}: {actual:?} lacks {expected:?}"
        );
    }
}

#[test]
fn fmt_pretty_reads_stdin_with_two_space_indent() {
    let output = run_with_stdin(&["fmt"], b"{\"a\":1,\"b\":[true,null]}");
    assert_eq!(code(&output), 0);
    assert_eq!(
        stdout(&output),
        "{\n  \"a\": 1,\n  \"b\": [\n    true,\n    null\n  ]\n}\n"
    );
}

#[test]
fn fmt_minify_reads_stdin() {
    let output = run_with_stdin(
        &["fmt", "--minify"],
        b"{ \"a\" : 1 , \"b\" : [ true , null ] }",
    );
    assert_eq!(code(&output), 0);
    assert_eq!(stdout(&output), "{\"a\":1,\"b\":[true,null]}\n");
}

#[test]
fn fmt_honours_indent_widths() {
    let four = run_with_stdin(&["fmt", "--indent", "4"], b"{\"a\":1}");
    assert_eq!(stdout(&four), "{\n    \"a\": 1\n}\n");

    let zero = run_with_stdin(&["fmt", "--indent=0"], b"{\"a\":1}");
    assert_eq!(stdout(&zero), "{\n\"a\": 1\n}\n");
}

#[test]
fn fmt_concatenates_multiple_files() {
    let first = golden("input/numbers.json");
    let second = golden("input/empty-array.json");
    let output = run(&["fmt", "--minify", &first, &second]);
    assert_eq!(code(&output), 0);
    assert_eq!(stdout(&output), "[0,-1,2.5,1e3,1E-2,-0]\n[]\n");
}

#[test]
fn dash_reads_stdin() {
    let output = run_with_stdin(&["fmt", "--minify", "-"], b"[ 1 ]");
    assert_eq!(code(&output), 0);
    assert_eq!(stdout(&output), "[1]\n");
}

#[test]
fn help_and_version_exit_zero() {
    let help = run(&["--help"]);
    assert_eq!(code(&help), 0);
    assert!(stdout(&help).contains("dq query"));
    assert!(stdout(&help).contains("@\"attr\""));
    assert!(stderr(&help).is_empty());

    let version = run(&["--version"]);
    assert_eq!(code(&version), 0);
    assert!(stdout(&version).starts_with("dq "));
}

#[test]
fn no_arguments_is_a_usage_error() {
    let output = run(&[]);
    assert_eq!(code(&output), 1);
    assert!(stdout(&output).is_empty());
    assert!(stderr(&output).contains("usage:"));
}

#[test]
fn unknown_option_and_command_are_usage_errors() {
    let option = run(&["fmt", "--colour"]);
    assert_eq!(code(&option), 1);
    assert!(stderr(&option).contains("unknown option"));

    let command = run(&["pretty"]);
    assert_eq!(code(&command), 1);
    assert!(stderr(&command).contains("unknown command"));
}

#[test]
fn missing_file_is_an_io_error() {
    let output = run(&["fmt", "/nonexistent/dq-m1.json"]);
    assert_eq!(code(&output), 4);
    assert!(stdout(&output).is_empty());
    assert!(stderr(&output).contains("dq:"));
}

#[test]
fn invalid_utf8_is_a_parse_error() {
    let output = run_with_stdin(&["fmt"], &[0xff, 0xfe, 0x00]);
    assert_eq!(code(&output), 2);
    assert!(stderr(&output).contains("UTF-8"));
}

#[test]
fn utf8_bom_is_accepted() {
    let output = run_with_stdin(&["fmt", "--minify"], b"\xef\xbb\xbf{\"a\":1}");
    assert_eq!(code(&output), 0);
    assert_eq!(stdout(&output), "{\"a\":1}\n");
}

#[test]
fn from_selects_the_format() {
    let forced = run_with_stdin(&["fmt", "--minify", "--from", "json"], b"{ \"a\" : 1 }");
    assert_eq!(code(&forced), 0);
    assert_eq!(stdout(&forced), "{\"a\":1}\n");

    let unknown = run_with_stdin(&["fmt", "--from", "nope"], b"{}");
    assert_eq!(code(&unknown), 1);
    assert!(stderr(&unknown).contains("unknown format"));
}

#[test]
fn conflicting_style_flags_are_usage_errors() {
    let minified = run(&["fmt", "--minify", "--indent", "4"]);
    assert_eq!(code(&minified), 1);
    let indented = run(&["fmt", "--indent", "4", "--minify"]);
    assert_eq!(code(&indented), 1);
}

#[test]
fn empty_input_is_a_parse_error() {
    let output = run_with_stdin(&["fmt"], b"  \n\t");
    assert_eq!(code(&output), 2);
    assert!(stderr(&output).contains("empty document"));
}

#[test]
fn stdin_table_header_parses_without_error() {
    let output = run_with_stdin(&["fmt"], b"[s]\na=1\n");
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "[s]\na = 1\n");
}

#[test]
fn formats_help_exits_zero() {
    for flag in ["-h", "--help"] {
        let output = run(&["formats", flag]);
        assert_eq!(code(&output), 0, "{flag}: {}", stderr(&output));
        assert!(stdout(&output).contains("usage:"), "{flag}");
        assert!(stderr(&output).is_empty(), "{flag}");
    }
}

#[test]
fn indent_above_the_cap_is_a_usage_error() {
    for args in [
        vec!["fmt", "--indent", "65"],
        vec!["fmt", "--indent=18446744073709551615"],
        vec!["convert", "--to", "json", "--indent", "65"],
    ] {
        let output = run_with_stdin(&args, b"{\"a\":1}");
        assert_eq!(code(&output), 1, "{args:?}: {}", stderr(&output));
        assert!(stderr(&output).contains("--indent"), "{args:?}");
    }
    let max = run_with_stdin(&["convert", "--to", "json", "--indent", "64"], b"{\"a\":1}");
    assert_eq!(code(&max), 0, "{}", stderr(&max));
}

#[test]
fn root_is_rejected_when_no_target_supports_it() {
    let cases: &[&[&str]] = &[
        &["fmt", "--root", "x"],
        &["convert", "--to", "json", "--root", "x"],
        &["query", "--root", "x", "."],
        &["hl", "--root", "x"],
        &["formats", "--root", "x"],
    ];
    for args in cases {
        let output = run_with_stdin(args, b"{}");
        assert_eq!(code(&output), 1, "{args:?}: {}", stderr(&output));
        assert!(stderr(&output).contains("--root"), "{args:?}");
    }
}

#[test]
fn delim_is_rejected_when_neither_side_is_csv() {
    let cases: &[&[&str]] = &[
        &["fmt", "--delim", ","],
        &["convert", "--to", "json", "--delim", ","],
        &["query", "--delim", ",", "."],
        &["hl", "--delim", ","],
        &["formats", "--delim", ","],
    ];
    for args in cases {
        let output = run_with_stdin(args, b"{}");
        assert_eq!(code(&output), 1, "{args:?}: {}", stderr(&output));
        assert!(stderr(&output).contains("--delim"), "{args:?}");
    }
}

#[test]
fn no_header_is_rejected_when_neither_side_is_csv() {
    let cases: &[&[&str]] = &[
        &["fmt", "--no-header"],
        &["convert", "--to", "json", "--no-header"],
        &["query", "--no-header", "."],
        &["hl", "--no-header"],
        &["formats", "--no-header"],
    ];
    for args in cases {
        let output = run_with_stdin(args, b"{}");
        assert_eq!(code(&output), 1, "{args:?}: {}", stderr(&output));
        assert!(stderr(&output).contains("--no-header"), "{args:?}");
    }
}

#[test]
fn quoted_attribute_names_in_queries() {
    let xml = run_with_stdin(
        &["query", "--from", "xml", r#"@"data-id""#],
        br#"<r id="x" data-id="7"><item>v</item></r>"#,
    );
    assert_eq!(code(&xml), 0, "{}", stderr(&xml));
    assert_eq!(stdout(&xml), "\"data-id\"\n");

    let html = run_with_stdin(
        &["query", "--from", "html", r#"@"data-id""#],
        br#"<div id="x" data-id="7"><p>v</p></div>"#,
    );
    assert_eq!(code(&html), 0, "{}", stderr(&html));
    assert_eq!(stdout(&html), "\"data-id\"\n");

    let id = run_with_stdin(
        &["query", "--from", "xml", "@id"],
        br#"<r id="x"><item>v</item></r>"#,
    );
    assert_eq!(code(&id), 0, "{}", stderr(&id));
    assert_eq!(stdout(&id), "\"id\"\n");

    let map = run_with_stdin(&["query", "--from", "json", r#"@"a b""#], br#"{"a b":1}"#);
    assert_eq!(code(&map), 0, "{}", stderr(&map));
    assert_eq!(stdout(&map), "\"a b\"\n");
}

#[test]
fn table_headers_and_sniff_fallbacks_resolve_without_misdetection() {
    let cases: &[(&[u8], &str)] = &[
        // TOML/INI headers are not JSON; INI parses a bare header.
        (b"[t]\n", "[t]\n"),
        (b"[table]\n", "[table]\n"),
        // `[1]` and `["k"]` are also valid JSON arrays and stay JSON.
        (b"[1]\n", "[\n  1\n]\n"),
        (b"[\"k\"]\n", "[\n  \"k\"\n]\n"),
        // TOML parses first; an ambiguous header falls back to INI.
        (b"[s]\na=1\n", "[s]\na = 1\n"),
        (b"[s]\na=hello\n", "[s]\na = hello\n"),
        (b"[1, 2]\n", "[\n  1,\n  2\n]\n"),
    ];
    for (input, expected) in cases {
        let output = run_with_stdin(&["fmt"], input);
        assert_eq!(
            code(&output),
            0,
            "{:?}: {}",
            String::from_utf8_lossy(input),
            stderr(&output)
        );
        assert_eq!(
            stdout(&output),
            *expected,
            "{:?}",
            String::from_utf8_lossy(input)
        );
    }
}

#[test]
fn unknown_extension_sniffs_and_falls_back_between_candidates() {
    let path = std::env::temp_dir().join(format!("dq-unknown-ext-{}.data", std::process::id()));
    fs::write(&path, "[s]\na=hello\n").expect("write temp file");
    let output = run(&["fmt", path.to_str().expect("UTF-8 path")]);
    let _ = fs::remove_file(&path);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "[s]\na = hello\n");
}
