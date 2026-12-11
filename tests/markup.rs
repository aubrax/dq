//! End-to-end tests for the XML and HTML formats: golden output, extension and
//! content detection, highlighting and the query projection.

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

fn golden(format: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(format)
}

fn arg(path: &Path) -> String {
    path.to_str().expect("UTF-8 path").to_string()
}

#[test]
fn golden_pretty_minified_and_colour() {
    for format in ["xml", "html"] {
        let dir = golden(format);
        let input = dir.join("input").join(format!("sample.{format}"));
        let input = arg(&input);

        let pretty = run(&["fmt", &input]);
        assert_eq!(code(&pretty), 0, "{format}: {}", stderr(&pretty));
        let expected = fs::read_to_string(dir.join("pretty").join(format!("sample.{format}")))
            .expect("pretty fixture");
        assert_eq!(stdout(&pretty), expected, "pretty output for {format}");

        let minified = run(&["fmt", "--minify", &input]);
        assert_eq!(code(&minified), 0, "{format}: {}", stderr(&minified));
        let expected = fs::read_to_string(dir.join("minify").join(format!("sample.{format}")))
            .expect("minify fixture");
        assert_eq!(stdout(&minified), expected, "minified output for {format}");

        let coloured = run(&["fmt", "--color=always", &input]);
        assert_eq!(code(&coloured), 0, "{format}: {}", stderr(&coloured));
        let expected = fs::read(dir.join("pretty.color")).expect("colour fixture");
        assert_eq!(coloured.stdout, expected, "colour output for {format}");
        assert!(stdout(&coloured).contains('\x1b'));
    }
}

#[test]
fn hl_never_is_byte_identical_to_every_fixture() {
    let fixtures = [
        "xml/input/sample.xml",
        "xml/query.xml",
        "xml/icon.svg",
        "html/input/sample.html",
        "html/query.html",
    ];
    for fixture in fixtures {
        let path = golden(fixture);
        let output = run(&["hl", "--color=never", &arg(&path)]);
        assert_eq!(code(&output), 0, "{fixture}: {}", stderr(&output));
        assert_eq!(
            output.stdout,
            fs::read(&path).expect("fixture bytes"),
            "{fixture}"
        );
    }
}

#[test]
fn from_selects_xml_and_html() {
    let xml = run_with_stdin(&["fmt", "--minify", "--from", "xml"], b"<a x='1'>t</a>");
    assert_eq!(code(&xml), 0, "{}", stderr(&xml));
    assert_eq!(stdout(&xml), "<a x=\"1\">t</a>\n");

    let html = run_with_stdin(
        &["fmt", "--minify", "--from", "html"],
        b"<div><br><p>t</div>",
    );
    assert_eq!(code(&html), 0, "{}", stderr(&html));
    assert_eq!(stdout(&html), "<div><br><p>t</p></div>\n");
}

#[test]
fn detects_xml_and_html_from_extensions_and_content() {
    for fixture in [
        "xml/input/sample.xml",
        "xml/icon.svg",
        "html/input/sample.html",
    ] {
        let output = run(&["fmt", "--minify", &arg(&golden(fixture))]);
        assert_eq!(code(&output), 0, "{fixture}: {}", stderr(&output));
    }

    let svg = run(&["fmt", "--minify", &arg(&golden("xml/icon.svg"))]);
    assert!(stdout(&svg).contains("<rect"), "{}", stdout(&svg));

    let from_prolog = run_with_stdin(&["fmt", "--minify"], b"<?xml version=\"1.0\"?><r/>");
    assert_eq!(code(&from_prolog), 0, "{}", stderr(&from_prolog));
    assert_eq!(stdout(&from_prolog), "<?xml version=\"1.0\"?><r/>\n");

    let from_doctype = run_with_stdin(&["fmt", "--minify"], b"<!doctype html><html><p>x");
    assert_eq!(code(&from_doctype), 0, "{}", stderr(&from_doctype));
    assert_eq!(
        stdout(&from_doctype),
        "<!doctype html><html><p>x</p></html>\n"
    );
}

#[test]
fn query_projects_elements_attributes_and_names() {
    for fixture in ["xml/query.xml", "html/query.html"] {
        let path = arg(&golden(fixture));

        let items = run(&["query", ".root.item", &path]);
        assert_eq!(code(&items), 0, "{fixture}: {}", stderr(&items));
        assert_eq!(
            stdout(&items),
            concat!(
                "{\"tag\":\"item\",\"attrs\":{\"id\":\"a\",\"name\":\"alpha\"},\"children\":[\"one\"]}\n",
                "{\"tag\":\"item\",\"attrs\":{\"id\":\"b\",\"name\":\"beta\"},\"children\":[\"two\"]}\n",
            ),
            "{fixture}"
        );

        let ids = run(&["query", "@id", &path]);
        assert_eq!(stdout(&ids), "\"id\"\n", "{fixture}");

        let names = run(&["query", "-r", "..name", &path]);
        assert_eq!(stdout(&names), "alpha\nbeta\n", "{fixture}");
    }
}
