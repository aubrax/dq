//! End-to-end tests for `dq query`: the v1 expression language, printing and
//! the exit-code contract.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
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

fn query_golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/query")
}

fn query_fixture() -> String {
    query_golden_dir()
        .join("users.json")
        .to_str()
        .expect("UTF-8 path")
        .to_string()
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

    let unknown = run(&["query", "--from", "nope", ".a"]);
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

#[test]
fn golden_query_expressions() {
    let dir = query_golden_dir();
    let fixture = query_fixture();
    let mut cases: Vec<PathBuf> = fs::read_dir(&dir)
        .expect("read query golden directory")
        .map(|entry| entry.expect("directory entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "expr"))
        .collect();
    cases.sort();
    assert!(!cases.is_empty(), "no query goldens");

    for path in cases {
        let name = path
            .file_name()
            .expect("file name")
            .to_string_lossy()
            .into_owned();
        let expr = fs::read_to_string(&path).expect("expression fixture");
        let output = run(&["query", expr.trim_end(), &fixture]);
        assert_eq!(code(&output), 0, "{name}: {}", stderr(&output));
        let expected = fs::read_to_string(path.with_extension("out")).expect("golden output");
        assert_eq!(stdout(&output), expected, "golden output for {name}");
    }
}

#[test]
fn predicates_recursion_and_wildcards_over_users_and_roles() {
    let fixture = query_fixture();

    let names = run(&["query", "-r", ".users[] | [.age >= 30] | .name", &fixture]);
    assert_eq!(code(&names), 0, "{}", stderr(&names));
    assert_eq!(stdout(&names), "ana\ncy\ndee\n");

    let recursive = run(&["query", "-r", "..name", &fixture]);
    assert_eq!(stdout(&recursive), "dq\nana\nbo\ncy\ndee\n");

    let wildcard = run(&["query", "-r", ".users[1].*", &fixture]);
    assert_eq!(stdout(&wildcard), "bo\n24\n[\"dev\"]\nfalse\n");

    let roles = run(&["query", ".users[0].roles", &fixture]);
    assert_eq!(stdout(&roles), "[\"admin\",\"dev\"]\n");
}

#[test]
fn a_predicate_without_matches_exits_three() {
    let output = run_with_stdin(
        &["query", ".users[] [.age > 99]"],
        r#"{"users":[{"age":1}]}"#,
    );
    assert_eq!(code(&output), 3);
    assert!(stdout(&output).is_empty());
    assert!(stderr(&output).is_empty());
}

#[test]
fn json_comparisons_use_the_number_value_not_its_spelling() {
    let data = r#"{"big":1e3,"neg":-0}"#;

    for expr in [".[.big == 1000]", ".[.neg == 0]", ".[.big > 999.5]"] {
        let output = run_with_stdin(&["query", "--from", "json", expr], data);
        assert_eq!(code(&output), 0, "{expr}: {}", stderr(&output));
        assert_eq!(stdout(&output), format!("{data}\n"), "{expr}");
    }

    let below = run_with_stdin(&["query", "--from", "json", ".[.neg < 0]"], data);
    assert_eq!(code(&below), 3, "negative zero is zero");
    assert!(stdout(&below).is_empty());
}

#[test]
fn query_errors_exit_one_and_name_a_column() {
    for expression in [".[", ".[.age > true]", ".[.age = 30]", ".[.age == ]"] {
        let output = run_with_stdin(&["query", expression], r#"{"age":30}"#);
        assert_eq!(code(&output), 1, "expression {expression:?}");
        assert!(stdout(&output).is_empty(), "expression {expression:?}");
        assert!(
            stderr(&output).contains("column"),
            "expression {expression:?}: {}",
            stderr(&output)
        );
    }
}

#[test]
fn evaluation_errors_name_the_file_they_came_from() {
    let file = golden("input/sample.json");
    let from_file = run_with_stdin(&["query", ".[.nested.nil > 1]", &file], "{}");
    assert_eq!(code(&from_file), 1, "{}", stderr(&from_file));
    assert!(
        stderr(&from_file).starts_with(&format!("dq: {file}:")),
        "{:?}",
        stderr(&from_file)
    );

    let from_stdin = run_with_stdin(&["query", ".[.flag > 1]"], r#"{"flag":true}"#);
    assert_eq!(code(&from_stdin), 1);
    assert!(
        stderr(&from_stdin).starts_with("dq: -:"),
        "{:?}",
        stderr(&from_stdin)
    );
}
