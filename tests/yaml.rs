//! End-to-end tests for the YAML format: golden output, detection, queries,
//! highlighting and the minify contract.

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
        .join("tests/golden/yaml")
        .join(name)
}

fn arg(path: &Path) -> String {
    path.to_str().expect("UTF-8 path").to_string()
}

fn sample() -> String {
    arg(&golden("input/sample.yaml"))
}

#[test]
fn golden_pretty_minified_and_colour() {
    for name in ["sample", "multi"] {
        let input = arg(&golden(&format!("input/{name}.yaml")));

        let pretty = run(&["fmt", &input]);
        assert_eq!(code(&pretty), 0, "{name}: {}", stderr(&pretty));
        let expected =
            fs::read_to_string(golden(&format!("pretty/{name}.yaml"))).expect("pretty fixture");
        assert_eq!(stdout(&pretty), expected, "pretty output for {name}");

        let minified = run(&["fmt", "--minify", &input]);
        assert_eq!(code(&minified), 0, "{name}: {}", stderr(&minified));
        let expected =
            fs::read_to_string(golden(&format!("minify/{name}.yaml"))).expect("minify fixture");
        assert_eq!(stdout(&minified), expected, "minified output for {name}");
    }

    let coloured = run(&["fmt", "--color=always", &sample()]);
    assert_eq!(code(&coloured), 0, "{}", stderr(&coloured));
    let expected = fs::read(golden("pretty.color")).expect("colour fixture");
    assert_eq!(coloured.stdout, expected);
    assert!(stdout(&coloured).contains('\x1b'));
}

#[test]
fn hl_never_is_byte_identical_to_the_input() {
    for name in ["input/sample.yaml", "input/multi.yaml", "input/small.yml"] {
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
fn detects_yaml_from_both_extensions_and_from_content() {
    let from_yaml = run(&["fmt", "--minify", &arg(&golden("input/sample.yaml"))]);
    assert_eq!(code(&from_yaml), 0, "{}", stderr(&from_yaml));
    assert_eq!(
        stdout(&from_yaml),
        fs::read_to_string(golden("minify/sample.yaml")).expect("minify fixture")
    );

    let from_yml = run(&["fmt", "--minify", &arg(&golden("input/small.yml"))]);
    assert_eq!(code(&from_yml), 0, "{}", stderr(&from_yml));
    assert_eq!(stdout(&from_yml), "{a: 1}\n");

    let forced = run_with_stdin(&["fmt", "--minify", "--from", "yaml"], b"a: 1\n");
    assert_eq!(code(&forced), 0, "{}", stderr(&forced));
    assert_eq!(stdout(&forced), "{a: 1}\n");

    let marker = run_with_stdin(&["fmt", "--minify"], b"---\na: 1\n");
    assert_eq!(code(&marker), 0, "{}", stderr(&marker));
    assert_eq!(stdout(&marker), "{a: 1}\n");

    let shaped = run_with_stdin(&["fmt", "--minify"], b"host: localhost\n");
    assert_eq!(code(&shaped), 0, "{}", stderr(&shaped));
    assert_eq!(stdout(&shaped), "{host: localhost}\n");
}

#[test]
fn queries_mappings_sequences_and_raw_block_scalars() {
    let input = sample();

    let host = run(&["query", ".server.host", &input]);
    assert_eq!(code(&host), 0, "{}", stderr(&host));
    assert_eq!(stdout(&host), "\"localhost\"\n");

    let keys = run(&["query", "..key", &input]);
    assert_eq!(code(&keys), 0, "{}", stderr(&keys));
    assert_eq!(stdout(&keys), "\"deep\"\n\"inner\"\n");

    let letters = run(&["query", ".letters[]", &input]);
    assert_eq!(code(&letters), 0, "{}", stderr(&letters));
    assert_eq!(stdout(&letters), "\"a\"\n\"b\"\n");

    let items = run(&["query", ".items[]", &input]);
    assert_eq!(code(&items), 0, "{}", stderr(&items));
    assert_eq!(
        stdout(&items),
        "\"alpha\"\n2\n{\"name\":\"nested\",\"key\":\"inner\"}\n"
    );

    let raw = run(&["query", "-r", ".multiline", &input]);
    assert_eq!(code(&raw), 0, "{}", stderr(&raw));
    assert_eq!(stdout(&raw), "line one\nline two\n");
}

#[test]
fn implicit_and_explicit_nulls_project_as_null() {
    let input = sample();
    for expression in [".empty", ".missing"] {
        let plain = run(&["query", expression, &input]);
        assert_eq!(code(&plain), 0, "{}", stderr(&plain));
        assert_eq!(stdout(&plain), "null\n", "{expression}");

        let raw = run(&["query", "-r", expression, &input]);
        assert_eq!(code(&raw), 0, "{}", stderr(&raw));
        assert_eq!(stdout(&raw), "null\n", "raw {expression}");
    }

    let formatted = run(&["fmt", &input]);
    assert_eq!(code(&formatted), 0, "{}", stderr(&formatted));
    assert!(
        stdout(&formatted).contains("empty: null\n"),
        "{}",
        stdout(&formatted)
    );
    assert!(
        stdout(&formatted).contains("missing: null\n"),
        "{}",
        stdout(&formatted)
    );
}

#[test]
fn comparisons_and_projection_use_the_resolved_value() {
    let data = "a: True\nb: TRUE\nc: 0x1f\nd: .inf\ne: ~\nt: 1_000\n";

    for (expression, expected) in [
        (".a [. == true]", "true\n"),
        (".b [. == true]", "true\n"),
        (".c [. == 31]", "31\n"),
        (".e [. == null]", "null\n"),
    ] {
        let output = run_with_stdin(&["query", "--from", "yaml", expression], data.as_bytes());
        assert_eq!(code(&output), 0, "{expression}: {}", stderr(&output));
        assert_eq!(stdout(&output), expected, "{expression}");
    }

    // The predicate resolves the non-finite value, but JSON cannot print it.
    let inf = run_with_stdin(&["query", "--from", "yaml", ".d [. > 0]"], data.as_bytes());
    assert_eq!(code(&inf), 2, "{}", stderr(&inf));

    // Projection reads the resolved value, with and without `-r`.
    for (expression, expected) in [(".a", "true\n"), (".c", "31\n"), (".t", "1000\n")] {
        let plain = run_with_stdin(&["query", "--from", "yaml", expression], data.as_bytes());
        assert_eq!(code(&plain), 0, "{expression}: {}", stderr(&plain));
        assert_eq!(stdout(&plain), expected, "{expression}");

        let raw = run_with_stdin(
            &["query", "--from", "yaml", "-r", expression],
            data.as_bytes(),
        );
        assert_eq!(code(&raw), 0, "-r {expression}: {}", stderr(&raw));
        assert_eq!(stdout(&raw), expected, "-r {expression}");
    }
}

#[test]
fn pretty_output_is_a_fixed_point() {
    let input = arg(&golden("pretty/sample.yaml"));
    let output = run(&["fmt", &input]);
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(
        output.stdout,
        fs::read(golden("pretty/sample.yaml")).expect("pretty fixture")
    );
}

#[test]
fn minified_output_is_idempotent_and_drops_comments() {
    let once = run(&["fmt", "--minify", &sample()]);
    assert_eq!(code(&once), 0, "{}", stderr(&once));
    assert!(!stdout(&once).contains('#'), "{}", stdout(&once));
    let twice = run_with_stdin(&["fmt", "--minify", "--from", "yaml"], &once.stdout);
    assert_eq!(code(&twice), 0, "{}", stderr(&twice));
    assert_eq!(twice.stdout, once.stdout);
}

#[test]
fn rejected_constructs_name_the_construct_and_position() {
    let cases = [
        ("a: &anchor\n", "anchors", "1:4"),
        ("a: *alias\n", "aliases", "1:4"),
        ("a: !tag x\n", "tags", "1:4"),
        ("<<: {a: 1}\n", "merge keys", "1:1"),
        ("%YAML 1.2\n---\na: 1\n", "directives", "1:1"),
        ("? key\n: value\n", "complex mapping keys", "1:1"),
        ("a:\n\tb: 1\n", "tabs", "2:1"),
        ("a: 1\na: 2\n", "duplicate key", "2:1"),
        ("a: 1\n  b: 2\n", "inconsistent indentation", "2:3"),
        ("a: [1, 2\n", "unclosed flow sequence", "1:4"),
        ("a: \"multi\nline\"\n", "multi-line quoted", "1:4"),
    ];
    for (input, needle, position) in cases {
        let output = run_with_stdin(&["fmt", "--from", "yaml"], input.as_bytes());
        assert_eq!(code(&output), 2, "{input:?}: {}", stderr(&output));
        let message = stderr(&output);
        assert!(message.contains(needle), "{input:?}: {message:?}");
        assert!(message.contains(position), "{input:?}: {message:?}");
    }
}
