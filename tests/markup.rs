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

#[test]
fn text_comparisons_read_the_decoded_string() {
    let cases = [
        (
            "xml",
            "<r><item>alpha</item><item>beta</item></r>",
            r#".item[] [. == "alpha"]"#,
            r#".item[] [. < "beta"]"#,
            "alpha",
        ),
        (
            "html",
            "<div><p>alpha</p><p>beta</p></div>",
            r#".p[] [. == "beta"]"#,
            r#".p[] [. < "beta"]"#,
            "beta",
        ),
    ];
    for (format, source, equal, less, expected) in cases {
        let matched = run_with_stdin(&["query", "--from", format, equal], source.as_bytes());
        assert_eq!(code(&matched), 0, "{format} {equal}: {}", stderr(&matched));
        assert_eq!(
            stdout(&matched),
            format!("\"{expected}\"\n"),
            "{format} {equal}"
        );

        let raw = run_with_stdin(&["query", "--from", format, "-r", less], source.as_bytes());
        assert_eq!(code(&raw), 0, "{format} {less}: {}", stderr(&raw));
        assert_eq!(stdout(&raw), "alpha\n", "{format} {less}");
    }
}

/// The entity spellings both formats must decode in the tree and re-encode
/// exactly once on output. `&#65;`/`&#x42;` decode to `A`/`B`, so a correct
/// document renders `&amp;&lt;AB`.
const ENTITY_XML: &str = "<wrap><a x=\"&amp;&lt;&#65;&#x42;\">&amp;&lt;&#65;&#x42;</a></wrap>";
const ENTITY_HTML: &str = "<div><p x=\"&amp;&lt;&#65;&#x42;\">&amp;&lt;&#65;&#x42;</p></div>";
const ENTITY_DECODED: &str = "&<AB";

#[test]
fn entities_render_with_one_layer_and_are_idempotent() {
    let cases = [
        (
            "xml",
            ENTITY_XML,
            "<wrap><a x=\"&amp;&lt;AB\">&amp;&lt;AB</a></wrap>\n",
        ),
        (
            "html",
            ENTITY_HTML,
            "<div><p x=\"&amp;&lt;AB\">&amp;&lt;AB</p></div>\n",
        ),
    ];
    for (format, source, expected) in cases {
        let minified = run_with_stdin(&["fmt", "--minify", "--from", format], source.as_bytes());
        assert_eq!(code(&minified), 0, "{format}: {}", stderr(&minified));
        assert_eq!(stdout(&minified), expected, "{format} first pass");
        assert!(
            !stdout(&minified).contains("&amp;amp;"),
            "{format} double-encoded: {}",
            stdout(&minified)
        );

        let again = run_with_stdin(&["fmt", "--minify", "--from", format], &minified.stdout);
        assert_eq!(code(&again), 0, "{format}: {}", stderr(&again));
        assert_eq!(again.stdout, minified.stdout, "{format} is not idempotent");
    }
}

/// The entity half of the contract: the tree stores decoded text, so query and
/// the JSON projection see `&<AB`, while the renderer puts back a single layer.
#[test]
fn entities_are_decoded_in_the_tree() {
    let cases = [
        ("xml", ENTITY_XML, ".a[]", ".a.x"),
        ("html", ENTITY_HTML, ".p[]", ".p.x"),
    ];
    for (format, source, text_expr, attr_expr) in cases {
        let text = run_with_stdin(
            &["query", "--from", format, "-r", text_expr],
            source.as_bytes(),
        );
        assert_eq!(code(&text), 0, "{format}: {}", stderr(&text));
        assert_eq!(
            stdout(&text),
            format!("{ENTITY_DECODED}\n"),
            "{format} text"
        );

        let attr = run_with_stdin(
            &["query", "--from", format, "-r", attr_expr],
            source.as_bytes(),
        );
        assert_eq!(code(&attr), 0, "{format}: {}", stderr(&attr));
        assert_eq!(
            stdout(&attr),
            format!("{ENTITY_DECODED}\n"),
            "{format} attr"
        );

        let projection = run_with_stdin(&["query", "--from", format, text_expr], source.as_bytes());
        assert_eq!(
            stdout(&projection),
            format!("\"{ENTITY_DECODED}\"\n"),
            "{format} JSON projection"
        );
    }

    // JSON has the same seam: the parser stores the decoded string, so `-r`
    // prints the character rather than the escape.
    let json = run_with_stdin(
        &["query", "--from", "json", "-r", ".k"],
        br#"{"k":"a\u0041b"}"#,
    );
    assert_eq!(code(&json), 0, "{}", stderr(&json));
    assert_eq!(stdout(&json), "aAb\n");
    let projection = run_with_stdin(&["query", "--from", "json", ".k"], br#"{"k":"a\u0041b"}"#);
    assert_eq!(stdout(&projection), "\"aAb\"\n");
}

#[test]
fn root_field_matches_past_a_prolog_or_doctype() {
    let xml = b"<?xml version=\"1.0\"?>\n<root><item name=\"alpha\">one</item></root>";
    let html = b"<!doctype html><html><body><item name=\"alpha\">one</item></body></html>";

    let xml_root = run_with_stdin(&["query", "--from", "xml", ".root"], xml);
    assert_eq!(code(&xml_root), 0, "{}", stderr(&xml_root));
    assert_eq!(
        stdout(&xml_root),
        "{\"tag\":\"root\",\"attrs\":{},\"children\":[{\"tag\":\"item\",\"attrs\":{\"name\":\"alpha\"},\"children\":[\"one\"]}]}\n"
    );

    let html_root = run_with_stdin(&["query", "--from", "html", ".html"], html);
    assert_eq!(code(&html_root), 0, "{}", stderr(&html_root));
    assert!(
        stdout(&html_root).starts_with("{\"tag\":\"html\""),
        "{}",
        stdout(&html_root)
    );

    // `.` is the document content: the prolog/doctype is metadata, not a value.
    let xml_dot = run_with_stdin(&["query", "--from", "xml", "."], xml);
    assert_eq!(code(&xml_dot), 0, "{}", stderr(&xml_dot));
    assert_eq!(
        stdout(&xml_dot),
        "{\"tag\":\"root\",\"attrs\":{},\"children\":[{\"tag\":\"item\",\"attrs\":{\"name\":\"alpha\"},\"children\":[\"one\"]}]}\n"
    );
    let html_dot = run_with_stdin(&["query", "--from", "html", "."], html);
    assert_eq!(code(&html_dot), 0, "{}", stderr(&html_dot));
    assert!(
        stdout(&html_dot).starts_with("{\"tag\":\"html\""),
        "{}",
        stdout(&html_dot)
    );

    // `[0]` indexes that same content: the root element, not the prolog.
    let xml_first = run_with_stdin(&["query", "--from", "xml", ".[0]"], xml);
    assert_eq!(code(&xml_first), 0, "{}", stderr(&xml_first));
    assert_eq!(stdout(&xml_first), stdout(&xml_dot));
    let html_first = run_with_stdin(&["query", "--from", "html", ".[0]"], html);
    assert_eq!(code(&html_first), 0, "{}", stderr(&html_first));
    assert_eq!(stdout(&html_first), stdout(&html_dot));

    // Recursive descent is unchanged by the root rule.
    let xml_name = run_with_stdin(&["query", "--from", "xml", "-r", "..name"], xml);
    assert_eq!(stdout(&xml_name), "alpha\n");
    let html_name = run_with_stdin(&["query", "--from", "html", "-r", "..name"], html);
    assert_eq!(stdout(&html_name), "alpha\n");

    // The JSON path does not see a synthetic root.
    let json = run_with_stdin(&["query", "--from", "json", ".k"], br#"{"k":1}"#);
    assert_eq!(stdout(&json), "1\n");
    let json_first = run_with_stdin(&["query", "--from", "json", ".[0]"], b"[10,20]");
    assert_eq!(stdout(&json_first), "10\n");
    let json_dot = run_with_stdin(&["query", "--from", "json", "."], b"{\"k\":1}");
    assert_eq!(stdout(&json_dot), "{\"k\":1}\n");
}

#[test]
fn xml_rejects_nul_and_markup_targets_reject_projected_nul() {
    let xml = run_with_stdin(&["fmt", "--from", "xml"], b"<a>x\x00y</a>");
    assert_eq!(code(&xml), 2, "{}", stderr(&xml));
    let err = stderr(&xml);
    assert!(err.contains("1:5"), "{err:?}");
    assert!(err.contains("NUL"), "{err:?}");
    assert!(stdout(&xml).is_empty());

    for target in ["xml", "html"] {
        let output = run_with_stdin(
            &["convert", "--from", "json", "--to", target, "-"],
            br#"{"a":"x\u0000y"}"#,
        );
        assert_eq!(code(&output), 2, "{target}: {}", stderr(&output));
        assert!(
            stderr(&output).contains("NUL"),
            "{target}: {}",
            stderr(&output)
        );
        assert!(stdout(&output).is_empty(), "{target}");
    }
}
