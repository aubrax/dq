//! End-to-end tests for the TOML format: golden output, detection, queries and
//! highlighting.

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
        .join("tests/golden/toml")
        .join(name)
}

fn arg(path: &Path) -> String {
    path.to_str().expect("UTF-8 path").to_string()
}

fn sample() -> String {
    arg(&golden("input/sample.toml"))
}

#[test]
fn golden_pretty_minified_and_colour() {
    let input = sample();

    let pretty = run(&["fmt", &input]);
    assert_eq!(code(&pretty), 0, "{}", stderr(&pretty));
    let expected = fs::read_to_string(golden("pretty/sample.toml")).expect("pretty fixture");
    assert_eq!(stdout(&pretty), expected);

    let minified = run(&["fmt", "--minify", &input]);
    assert_eq!(code(&minified), 0, "{}", stderr(&minified));
    let expected = fs::read_to_string(golden("minify/sample.toml")).expect("minify fixture");
    assert_eq!(stdout(&minified), expected);

    let coloured = run(&["fmt", "--color=always", &input]);
    assert_eq!(code(&coloured), 0, "{}", stderr(&coloured));
    let expected = fs::read(golden("pretty.color")).expect("colour fixture");
    assert_eq!(coloured.stdout, expected);
    assert!(stdout(&coloured).contains('\x1b'));
}

#[test]
fn hl_never_is_byte_identical_to_the_input() {
    let input = golden("input/sample.toml");
    let output = run(&["hl", "--color=never", &arg(&input)]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(output.stdout, fs::read(&input).expect("fixture bytes"));
}

#[test]
fn detects_toml_from_extension_and_from_content() {
    let input = sample();
    let output = run(&["fmt", "--minify", &input]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        fs::read_to_string(golden("minify/sample.toml")).expect("minify fixture")
    );

    let forced = run_with_stdin(&["fmt", "--minify", "--from", "toml"], b"a = 1\n");
    assert_eq!(code(&forced), 0, "{}", stderr(&forced));
    assert_eq!(stdout(&forced), "a=1\n");

    // A leading comment avoids the JSON scalar sniff, so content detection can
    // pick TOML without an extension.
    let sniffed = run_with_stdin(&["fmt", "--minify"], b"# note\nname = 1\n");
    assert_eq!(code(&sniffed), 0, "{}", stderr(&sniffed));
    assert_eq!(stdout(&sniffed), "name=1\n");
}

#[test]
fn queries_tables_dotted_keys_and_datetimes() {
    let input = sample();

    let host = run(&["query", ".server.host", &input]);
    assert_eq!(code(&host), 0, "{}", stderr(&host));
    assert_eq!(stdout(&host), "\"localhost\"\n");

    let dotted = run(&["query", ".dotted.key.path", &input]);
    assert_eq!(stdout(&dotted), "\"deep\"\n");

    let names = run(&["query", "..name", &input]);
    assert_eq!(stdout(&names), "\"alpha\"\n\"beta\"\n");

    let keys = run(&["query", "..key", &input]);
    assert_eq!(stdout(&keys), "{\"path\":\"deep\"}\n");

    let attribute = run(&["query", ".server | @host", &input]);
    assert_eq!(stdout(&attribute), "\"host\"\n");

    // A Raw datetime keeps its source text, projected as a JSON string.
    let when = run(&["query", ".when", &input]);
    assert_eq!(stdout(&when), "\"1979-05-27T07:32:00Z\"\n");

    let mixed = run(&["query", ".mixed", &input]);
    assert_eq!(stdout(&mixed), "[1,2.5,\"three\"]\n");
}

#[test]
fn comparisons_and_projection_use_the_resolved_value() {
    let data = "a = 1_000\nb = 0x1f\nc = inf\n";

    for (expression, expected) in [(".a [. == 1000]", "1000\n"), (".b [. == 31]", "31\n")] {
        let output = run_with_stdin(&["query", "--from", "toml", expression], data.as_bytes());
        assert_eq!(code(&output), 0, "{expression}: {}", stderr(&output));
        assert_eq!(stdout(&output), expected, "{expression}");
    }

    // The predicate resolves the non-finite value, but JSON cannot print it.
    let inf = run_with_stdin(&["query", "--from", "toml", ".c [. > 0]"], data.as_bytes());
    assert_eq!(code(&inf), 2, "{}", stderr(&inf));

    for (expression, expected) in [(".a", "1000\n"), (".b", "31\n")] {
        let plain = run_with_stdin(&["query", "--from", "toml", expression], data.as_bytes());
        assert_eq!(code(&plain), 0, "{expression}: {}", stderr(&plain));
        assert_eq!(stdout(&plain), expected, "{expression}");

        let raw = run_with_stdin(
            &["query", "--from", "toml", "-r", expression],
            data.as_bytes(),
        );
        assert_eq!(code(&raw), 0, "-r {expression}: {}", stderr(&raw));
        assert_eq!(stdout(&raw), expected, "-r {expression}");
    }
}

#[test]
fn raw_prints_decoded_strings() {
    let output = run(&["query", "-r", ".escaped", &sample()]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "tab:\there\nnewline\n");
}

#[test]
fn minified_output_is_idempotent() {
    let once = run(&["fmt", "--minify", &sample()]);
    assert_eq!(code(&once), 0, "{}", stderr(&once));
    let twice = run_with_stdin(&["fmt", "--minify", "--from", "toml"], &once.stdout);
    assert_eq!(code(&twice), 0, "{}", stderr(&twice));
    assert_eq!(twice.stdout, once.stdout);
}
