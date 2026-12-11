//! End-to-end tests for colour, highlighting, format listing and detection.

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

fn stdout_bytes(output: &Output) -> Vec<u8> {
    output.stdout.clone()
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

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/json")
        .join(name)
}

fn fixture_arg(name: &str) -> String {
    fixture(name).to_str().expect("UTF-8 path").to_string()
}

#[test]
fn always_matches_the_colour_golden() {
    let output = run(&["fmt", "--color=always", &fixture_arg("input/sample.json")]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    let expected = fs::read(fixture("pretty.color")).expect("colour fixture");
    assert_eq!(stdout_bytes(&output), expected);
    assert!(stdout(&output).contains('\x1b'));
}

#[test]
fn auto_piped_output_has_no_escape_bytes() {
    let output = run(&["fmt", &fixture_arg("input/sample.json")]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert!(
        !stdout_bytes(&output).contains(&0x1b),
        "auto wrote an escape"
    );
    let plain = fs::read(fixture("pretty/sample.json")).expect("pretty fixture");
    assert_eq!(stdout_bytes(&output), plain);
}

#[test]
fn auto_colour_is_plain_with_no_color_set() {
    let output = dq()
        .args(["fmt", "--color=auto", &fixture_arg("input/sample.json")])
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("run dq");
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert!(!stdout_bytes(&output).contains(&0x1b));
    let plain = fs::read(fixture("pretty/sample.json")).expect("pretty fixture");
    assert_eq!(stdout_bytes(&output), plain);
}

#[test]
fn color_never_is_plain() {
    let output = run(&["fmt", "--color=never", &fixture_arg("input/sample.json")]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert!(!stdout_bytes(&output).contains(&0x1b));
}

#[test]
fn hl_never_is_byte_identical_to_the_input() {
    let input = fixture("input/sample.json");
    let output = run(&["hl", "--color=never", input.to_str().expect("path")]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(
        stdout_bytes(&output),
        fs::read(&input).expect("input fixture")
    );
}

#[test]
fn hl_always_colours_without_changing_the_text() {
    let input = fixture("input/sample.json");
    let output = run(&["hl", "--color=always", input.to_str().expect("path")]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    let coloured = stdout(&output);
    assert!(coloured.contains('\x1b'));
    // Stripping the SGR sequences restores the original bytes.
    let mut plain = String::new();
    let mut chars = coloured.chars();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' {
            for skipped in chars.by_ref() {
                if skipped == 'm' {
                    break;
                }
            }
        } else {
            plain.push(ch);
        }
    }
    assert_eq!(
        plain.as_bytes(),
        fs::read(&input).expect("input fixture").as_slice()
    );
}

#[test]
fn formats_lists_every_registered_format() {
    let output = run(&["formats"]);
    assert_eq!(code(&output), 0);
    assert_eq!(
        stdout(&output),
        "csv - .csv,.tsv\nhtml - .html,.htm\nini - .ini,.cfg\njson - .json\ntoml - .toml\nxml - .xml,.svg,.xhtml\nyaml yml .yaml,.yml\n"
    );
}

#[test]
fn keys_and_values_with_the_same_text_get_different_colours() {
    // The key is bold cyan, the value green, though both render as `"a"`.
    let key = "\x1b[1m\x1b[36m\"a\"\x1b[0m";
    let value = "\x1b[32m\"a\"\x1b[0m";
    let input = br#"{"a":"a"}"#;

    let formatted = run_with_stdin(&["fmt", "--minify", "--color=always"], input);
    assert_eq!(code(&formatted), 0, "{}", stderr(&formatted));
    let formatted = stdout(&formatted);
    assert!(formatted.contains(key), "fmt key: {formatted:?}");
    assert!(formatted.contains(value), "fmt value: {formatted:?}");

    let highlighted = run_with_stdin(&["hl", "--color=always"], input);
    assert_eq!(code(&highlighted), 0, "{}", stderr(&highlighted));
    let highlighted = stdout(&highlighted);
    assert!(highlighted.contains(key), "hl key: {highlighted:?}");
    assert!(highlighted.contains(value), "hl value: {highlighted:?}");
}

#[test]
fn detects_json_from_extension_and_from_stdin() {
    let from_file = run(&["fmt", "--minify", &fixture_arg("input/sample.json")]);
    assert_eq!(code(&from_file), 0, "{}", stderr(&from_file));
    assert_eq!(
        stdout(&from_file),
        fs::read_to_string(fixture("minify/sample.json")).expect("minify fixture")
    );

    let from_stdin = run_with_stdin(&["fmt", "--minify"], br#"{"a":1}"#);
    assert_eq!(code(&from_stdin), 0, "{}", stderr(&from_stdin));
    assert_eq!(stdout(&from_stdin), "{\"a\":1}\n");
}

#[test]
fn unknown_from_is_a_usage_error_listing_the_valid_names() {
    let output = run_with_stdin(&["fmt", "--from", "nope"], b"{}");
    assert_eq!(code(&output), 1);
    let message = stderr(&output);
    assert!(message.contains("unknown format 'nope'"), "{message:?}");
    assert!(message.contains("valid: json"), "{message:?}");
}

#[test]
fn bad_color_value_is_a_usage_error() {
    let output = run(&["fmt", "--color=sometimes"]);
    assert_eq!(code(&output), 1);
    assert!(stderr(&output).contains("--color"));
}
