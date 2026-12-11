//! End-to-end tests for INI: golden output, comments, duplicates, detection,
//! queries and the continuation rejection.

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
        .join("tests/golden/ini")
        .join(name)
}

fn arg(path: &Path) -> String {
    path.to_str().expect("UTF-8 path").to_string()
}

fn sample() -> String {
    arg(&golden("input/sample.ini"))
}

#[test]
fn golden_pretty_minified_and_colour() {
    let input = sample();

    let pretty = run(&["fmt", &input]);
    assert_eq!(code(&pretty), 0, "{}", stderr(&pretty));
    let expected = fs::read_to_string(golden("pretty/sample.ini")).expect("pretty fixture");
    assert_eq!(stdout(&pretty), expected);
    assert!(stdout(&pretty).contains("# global settings"));
    assert!(stdout(&pretty).contains("; server settings"));
    assert!(stdout(&pretty).contains("; trailing comment"));

    let minified = run(&["fmt", "--minify", &input]);
    assert_eq!(code(&minified), 0, "{}", stderr(&minified));
    let expected = fs::read_to_string(golden("minify/sample.ini")).expect("minify fixture");
    assert_eq!(stdout(&minified), expected);
    assert!(
        !stdout(&minified).contains("\n\n"),
        "minify has no blank lines"
    );

    let coloured = run(&["fmt", "--color=always", &input]);
    assert_eq!(code(&coloured), 0, "{}", stderr(&coloured));
    let expected = fs::read(golden("pretty.color")).expect("colour fixture");
    assert_eq!(coloured.stdout, expected);
    assert!(stdout(&coloured).contains('\x1b'));
}

#[test]
fn hl_never_is_byte_identical_to_the_input() {
    let input = golden("input/sample.ini");
    let output = run(&["hl", "--color=never", &arg(&input)]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(output.stdout, fs::read(&input).expect("fixture bytes"));
}

#[test]
fn both_separators_and_sections_query() {
    let equal = run(&["query", "-r", ".name", &sample()]);
    assert_eq!(code(&equal), 0, "{}", stderr(&equal));
    assert_eq!(stdout(&equal), "dq\n");

    let colon = run(&["query", "-r", ".version", &sample()]);
    assert_eq!(stdout(&colon), "0.1\n");

    let nested = run(&["query", "-r", ".server.port", &sample()]);
    assert_eq!(stdout(&nested), "8080\n");

    let quoted = run(&["query", "-r", ".paths.root", &sample()]);
    assert_eq!(stdout(&quoted), "/srv/app\n");

    let dotted = run(&["query", "-r", ".paths.log", &sample()]);
    assert_eq!(stdout(&dotted), "/var/log/dq.log\n");

    let empty = run(&["query", "-r", ".empty", &sample()]);
    assert_eq!(stdout(&empty), "\n");
}

#[test]
fn duplicate_key_keeps_last_and_warns_on_stderr() {
    let output = run_with_stdin(
        &["query", "--from", "ini", "-r", ".a.x"],
        b"[a]\nx = 1\nx = 2\n",
    );
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "2\n");
    let warnings = stderr(&output);
    assert!(warnings.contains("duplicate key 'x'"), "{warnings:?}");
    assert!(warnings.contains("line 3"), "{warnings:?}");
    assert!(warnings.contains("last value wins"), "{warnings:?}");
}

#[test]
fn duplicate_section_merges() {
    let output = run_with_stdin(
        &["query", "--from", "ini", ".a"],
        b"[a]\nx = 1\n[a]\ny = 2\n",
    );
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "{\"x\":\"1\",\"y\":\"2\"}\n");
}

#[test]
fn keys_before_the_first_section_stay_top_level() {
    let output = run_with_stdin(
        &["query", "--from", "ini", "-r", ".top"],
        b"top = 1\n[a]\nx = 2\n",
    );
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "1\n");

    let section = run_with_stdin(
        &["query", "--from", "ini", "-r", ".a.x"],
        b"top = 1\n[a]\nx = 2\n",
    );
    assert_eq!(stdout(&section), "2\n");
}

#[test]
fn line_continuation_is_rejected_with_a_position() {
    let output = run_with_stdin(&["fmt", "--from", "ini"], b"a = 1\nb = x\\\n");
    assert_eq!(code(&output), 2);
    assert!(stdout(&output).is_empty());
    let errors = stderr(&output);
    assert!(errors.contains("2:6"), "{errors:?}");
    assert!(errors.contains("continuation"), "{errors:?}");
}

#[test]
fn cfg_extension_is_detected() {
    let output = run(&["fmt", "--minify", &arg(&golden("input/small.cfg"))]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "[a]\nk=v\n");
}

#[test]
fn render_parse_render_is_idempotent() {
    let once = run(&["fmt", "--minify", &sample()]);
    assert_eq!(code(&once), 0, "{}", stderr(&once));
    let twice = run_with_stdin(&["fmt", "--minify", "--from", "ini"], &once.stdout);
    assert_eq!(code(&twice), 0, "{}", stderr(&twice));
    assert_eq!(twice.stdout, once.stdout);
}
