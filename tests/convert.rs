//! End-to-end tests for `dq convert`: projection, round trips, errors, colour.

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
        // The child may exit before reading; broken pipes are fine.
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

fn convert_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/golden/convert")
}

fn fixture(name: &str) -> String {
    convert_dir()
        .join("input")
        .join(name)
        .to_str()
        .expect("UTF-8 path")
        .to_string()
}

fn expected(name: &str) -> String {
    fs::read_to_string(convert_dir().join("expected").join(name))
        .unwrap_or_else(|err| panic!("read expected/{name}: {err}"))
}

fn convert_file(name: &str, to: &str) -> Output {
    let path = fixture(name);
    run(&["convert", "--to", to, "--minify", &path])
}

fn convert_text(text: &str, from: &str, to: &str) -> Output {
    run_with_stdin(
        &["convert", "--from", from, "--to", to, "--minify", "-"],
        text.as_bytes(),
    )
}

fn ok_text(output: &Output) -> String {
    assert_eq!(code(output), 0, "{}", stderr(output));
    assert!(stderr(output).is_empty(), "{}", stderr(output));
    stdout(output)
}

/// The canonical byte-exact directions: source fixture, target, golden name.
const DIRECTIONS: &[(&str, &str, &str)] = &[
    ("sample.json", "json", "sample.json.to-json.out"),
    ("sample.json", "yaml", "sample.json.to-yaml.out"),
    ("sample.yaml", "json", "sample.yaml.to-json.out"),
    ("sample.json", "toml", "sample.json.to-toml.out"),
    ("sample.toml", "json", "sample.toml.to-json.out"),
    ("sample.json", "xml", "sample.json.to-xml.out"),
    ("sample.xml", "json", "sample.xml.to-json.out"),
    ("sample.json", "html", "sample.json.to-html.out"),
    ("sample.html", "json", "sample.html.to-json.out"),
    ("table.json", "csv", "table.json.to-csv.out"),
    ("sample.csv", "json", "sample.csv.to-json.out"),
    ("flat.json", "ini", "flat.json.to-ini.out"),
    ("sample.ini", "json", "sample.ini.to-json.out"),
    ("sample.yaml", "toml", "sample.yaml.to-toml.out"),
];

#[test]
fn canonical_directions_match_byte_exact_goldens() {
    for &(input, to, golden) in DIRECTIONS {
        let output = convert_file(input, to);
        let actual = ok_text(&output);
        assert_eq!(
            actual,
            expected(golden),
            "{input} -> {to} differs from expected/{golden}"
        );
    }
}

#[test]
fn convert_to_json_on_every_fixture_uses_the_documented_projection() {
    let cases = [
        ("sample.json", "sample.json.to-json.out"),
        ("sample.yaml", "sample.yaml.to-json.out"),
        ("sample.toml", "sample.toml.to-json.out"),
        ("sample.xml", "sample.xml.to-json.out"),
        ("sample.html", "sample.html.to-json.out"),
        ("sample.csv", "sample.csv.to-json.out"),
        ("sample.ini", "sample.ini.to-json.out"),
    ];
    for (input, golden) in cases {
        let actual = ok_text(&convert_file(input, "json"));
        assert_eq!(actual, expected(golden), "{input} -> json");
    }
}

#[test]
fn xml_projection_keeps_attributes_and_text_exactly() {
    let actual = ok_text(&convert_file("sample.xml", "json"));
    assert_eq!(
        actual,
        concat!(
            r#"{"tag":"doc","attrs":{"id":"7","lang":"en"},"children":"#,
            r#"[{"tag":"title","attrs":{},"children":["Hello & goodbye"]},"#,
            r#"{"tag":"empty","attrs":{},"children":[]},"#,
            r#"{"tag":"item","attrs":{},"children":["1"]},"#,
            r#"{"tag":"item","attrs":{},"children":["2"]}]}"#,
            "\n"
        )
    );
}

/// Pairs whose round trip must settle: after the first hop the two sides stay
/// byte-identical when converted through each other again.
const ROUND_TRIPS: &[(&str, &str, &str)] = &[
    ("sample.json", "json", "yaml"),
    ("sample.json", "json", "toml"),
    ("sample.json", "json", "xml"),
    ("sample.json", "json", "html"),
    ("table.json", "json", "csv"),
    ("flat.json", "json", "ini"),
    ("sample.yaml", "yaml", "toml"),
];

#[test]
fn round_trips_are_stable_after_one_hop() {
    for &(input, j, k) in ROUND_TRIPS {
        let source = fs::read_to_string(fixture(input)).expect("read fixture");

        let k1 = ok_text(&convert_text(&source, j, k));
        let j1 = ok_text(&convert_text(&k1, k, j));
        let k2 = ok_text(&convert_text(&j1, j, k));
        let j2 = ok_text(&convert_text(&k2, k, j));

        assert_eq!(k1, k2, "{input}: {j} -> {k} is not stable");
        assert_eq!(j1, j2, "{input}: {k} -> {j} is not stable");
    }
}

#[test]
fn convert_requires_an_explicit_target() {
    let output = run_with_stdin(&["convert", "-"], br#"{"a":1}"#);
    assert_eq!(code(&output), 1);
    assert!(stderr(&output).contains("--to"), "{}", stderr(&output));
}

#[test]
fn root_names_the_markup_wrapper() {
    let path = fixture("sample.json");
    let output = run(&["convert", "--to", "xml", "--minify", "--root", "doc", &path]);
    let text = ok_text(&output);
    assert!(text.starts_with("<doc>"), "{text}");
    assert!(text.ends_with("</doc>\n"), "{text}");
}

#[test]
fn unknown_target_is_a_usage_error_naming_the_valid_formats() {
    let output = run_with_stdin(&["convert", "--to", "nope", "-"], br#"{"a":1}"#);
    assert_eq!(code(&output), 1);
    let err = stderr(&output);
    assert!(err.contains("unknown format"), "{err}");
    assert!(err.contains("json"), "{err}");
}

#[test]
fn toml_rejects_null_with_the_key_in_the_message() {
    let output = run_with_stdin(
        &["convert", "--from", "json", "--to", "toml", "-"],
        br#"{"a":{"b":null}}"#,
    );
    assert_eq!(code(&output), 2);
    let err = stderr(&output);
    assert!(err.contains("null"), "{err}");
    assert!(err.contains("b"), "{err}");
}

#[test]
fn toml_rejects_an_element_with_its_name_in_the_message() {
    let output = run_with_stdin(
        &["convert", "--from", "xml", "--to", "toml", "-"],
        b"<doc><child/></doc>",
    );
    assert_eq!(code(&output), 2);
    let err = stderr(&output);
    assert!(err.contains("element"), "{err}");
    assert!(err.contains("doc"), "{err}");
}

#[test]
fn csv_from_an_object_is_a_render_error() {
    let output = run_with_stdin(
        &["convert", "--from", "json", "--to", "csv", "-"],
        br#"{"a":1}"#,
    );
    assert_eq!(code(&output), 2);
    assert!(stderr(&output).contains("CSV"), "{}", stderr(&output));
}

#[test]
fn convert_from_csv_no_header_to_json_succeeds() {
    let output = run_with_stdin(
        &[
            "convert",
            "--from",
            "csv",
            "--no-header",
            "--to",
            "json",
            "--minify",
            "-",
        ],
        b"1,2\n3,4\n",
    );
    assert_eq!(code(&output), 0, "{}", stderr(&output));
    assert_eq!(stdout(&output), "[[\"1\",\"2\"],[\"3\",\"4\"]]\n");
}

#[test]
fn delim_with_json_source_and_yaml_target_is_a_usage_error() {
    let output = run_with_stdin(
        &[
            "convert", "--from", "json", "--to", "yaml", "--delim", ";", "-",
        ],
        br#"{"a":1}"#,
    );
    assert_eq!(code(&output), 1, "{}", stderr(&output));
}

#[test]
fn delim_with_a_json_target_is_a_usage_error() {
    let output = run_with_stdin(
        &[
            "convert", "--from", "json", "--to", "json", "--delim", ";", "-",
        ],
        br#"{"a":1}"#,
    );
    assert_eq!(code(&output), 1);
    assert!(stderr(&output).contains("--to csv"), "{}", stderr(&output));
}

#[test]
fn colour_is_optional_and_never_matches_plain_output() {
    let path = fixture("sample.json");

    let always = run(&[
        "convert",
        "--to",
        "yaml",
        "--minify",
        "--color=always",
        &path,
    ]);
    assert_eq!(code(&always), 0, "{}", stderr(&always));
    assert!(stdout(&always).contains('\x1b'));

    let never = run(&[
        "convert",
        "--to",
        "yaml",
        "--minify",
        "--color=never",
        &path,
    ]);
    let plain = run(&["convert", "--to", "yaml", "--minify", &path]);
    assert_eq!(code(&never), 0, "{}", stderr(&never));
    assert_eq!(stdout(&never), stdout(&plain));
    assert!(!stdout(&never).contains('\x1b'));
}
