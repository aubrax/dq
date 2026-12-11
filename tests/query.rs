//! End-to-end tests for `dq query`: the M1 expression subset, printing and
//! the exit-code contract.

use std::io::Write;
use std::path::Path;
use std::process::{Command, Output, Stdio};

fn run_with_stdin(args: &[&str], stdin: &str) -> Output {
    let mut child = Command::new(env!("CARGO_BIN_EXE_dq"))
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn dq");
    if let Some(mut stdin_pipe) = child.stdin.take() {
        // The child may exit before reading (usage errors); broken pipes are fine.
        let _ = stdin_pipe.write_all(stdin.as_bytes());
    }
    child.wait_with_output().expect("wait for dq")
}

fn run(args: &[&str]) -> Output {
    run_with_stdin(args, "")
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

fn golden(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden/json")
        .join(name);
    path.to_str().expect("UTF-8 path").to_string()
}

#[test]
fn field_and_nested_field() {
    let output = run_with_stdin(&["query", ".a"], r#"{"a":1,"b":2}"#);
    assert_eq!(code(&output), 0);
    assert_eq!(stdout(&output), "1\n");

    let nested = run_with_stdin(&["query", ".a.b"], r#"{"a":{"b":"x"}}"#);
    assert_eq!(stdout(&nested), "\"x\"\n");
}

#[test]
fn indexes_count_from_both_ends() {
    let data = "[10,20,30]";
    assert_eq!(stdout(&run_with_stdin(&["query", ".[1]"], data)), "20\n");
    assert_eq!(stdout(&run_with_stdin(&["query", ".[-1]"], data)), "30\n");
    let missing = run_with_stdin(&["query", ".[3]"], data);
    assert_eq!(code(&missing), 3);
    assert!(stdout(&missing).is_empty());
}

#[test]
fn each_walks_sequences_and_map_values() {
    let seq = run_with_stdin(&["query", ".a[]"], r#"{"a":[1,2]}"#);
    assert_eq!(stdout(&seq), "1\n2\n");

    let map = run_with_stdin(&["query", "[]"], r#"{"a":1,"b":2}"#);
    assert_eq!(stdout(&map), "1\n2\n");
}

#[test]
fn pipelines_apply_stage_after_stage() {
    let output = run_with_stdin(&["query", ".a | .b"], r#"{"a":{"b":42}}"#);
    assert_eq!(stdout(&output), "42\n");

    let each = run_with_stdin(
        &["query", ".items[] | .id"],
        r#"{"items":[{"id":1},{"id":2}]}"#,
    );
    assert_eq!(stdout(&each), "1\n2\n");
}

#[test]
fn leading_dot_is_the_document() {
    let output = run_with_stdin(&["query", "."], "{ \"a\" : [1] }");
    assert_eq!(stdout(&output), "{\"a\":[1]}\n");
}

#[test]
fn empty_results_exit_three_silently() {
    let missing = run_with_stdin(&["query", ".missing"], r#"{"a":1}"#);
    assert_eq!(code(&missing), 3);
    assert!(stdout(&missing).is_empty());
    assert!(stderr(&missing).is_empty());

    let drained = run_with_stdin(&["query", ".a[]"], r#"{"a":[]}"#);
    assert_eq!(code(&drained), 3);
}

#[test]
fn duplicate_keys_print_in_document_order() {
    let output = run_with_stdin(&["query", ".a"], r#"{"a":1,"a":2}"#);
    assert_eq!(code(&output), 0);
    assert_eq!(stdout(&output), "1\n2\n");
}

#[test]
fn raw_prints_strings_without_quotes() {
    let output = run_with_stdin(&["query", "-r", ".name"], r#"{"name":"dq"}"#);
    assert_eq!(code(&output), 0);
    assert_eq!(stdout(&output), "dq\n");

    let long = run_with_stdin(&["query", "--raw", ".name"], r#"{"name":"déjà"}"#);
    assert_eq!(stdout(&long), "déjà\n");

    let number = run_with_stdin(&["query", "-r", ".n"], r#"{"n":-0.5e2}"#);
    assert_eq!(stdout(&number), "-0.5e2\n");
}

#[test]
fn queries_a_file_and_several_files() {
    let sample = golden("input/sample.json");
    let one = run(&["query", ".name", &sample]);
    assert_eq!(stdout(&one), "\"dq\"\n");

    let tags = run(&["query", ".tags[]", &sample]);
    assert_eq!(stdout(&tags), "\"json\"\n\"query\"\n");

    let twice = run(&["query", "-r", ".name", &sample, &sample]);
    assert_eq!(stdout(&twice), "dq\ndq\n");
}

#[test]
fn from_forces_the_parser() {
    let output = run_with_stdin(&["query", "--from", "json", ".a"], r#"{"a":true}"#);
    assert_eq!(stdout(&output), "true\n");

    let unknown = run(&["query", "--from", "toml", ".a"]);
    assert_eq!(code(&unknown), 1);
    assert!(stderr(&unknown).contains("unknown format"));
}

#[test]
fn broken_expressions_and_missing_arguments_are_usage_errors() {
    for expression in ["a", ".a[", "", "|"] {
        let output = run_with_stdin(&["query", expression], "{}");
        assert_eq!(code(&output), 1, "expression {expression:?}");
        assert!(stdout(&output).is_empty());
        assert!(
            stderr(&output).contains("usage:"),
            "expression {expression:?}"
        );
    }

    let missing = run(&["query"]);
    assert_eq!(code(&missing), 1);
    assert!(stderr(&missing).contains("usage:"));
}

#[test]
fn unparseable_document_exits_two() {
    let output = run_with_stdin(&["query", ".a"], r#"{"a":1,}"#);
    assert_eq!(code(&output), 2);
    assert!(stderr(&output).contains("1:8: trailing comma in object"));
}

#[test]
fn each_on_a_scalar_yields_nothing() {
    let output = run_with_stdin(&["query", "[]"], "42");
    assert_eq!(code(&output), 3);
}
