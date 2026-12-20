//! Hand-written command line: five commands, explicit exit codes.

use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;

use crate::core::doc::Doc;
use crate::core::sink::{PlainSink, Sink};
use crate::core::traverse;
use crate::formats::convert;
use crate::formats::{self, Format, Options};
use crate::query::{self, print};
use crate::render::ansi::AnsiSink;
use crate::render::{MAX_INDENT, RenderOpts, Style, theme};

pub const EXIT_OK: i32 = 0;
pub const EXIT_USAGE: i32 = 1;
pub const EXIT_PARSE: i32 = 2;
pub const EXIT_EMPTY: i32 = 3;
pub const EXIT_IO: i32 = 4;

const USAGE: &str = "\
dq - jq for many formats

usage:
  dq fmt     [--from F] [--color WHEN] [--delim C] [--no-header]
             [--minify | --indent N] [FILE... | -]
  dq convert --to F [--from F] [--color WHEN] [--root NAME]
             [--delim C] [--no-header] [--minify | --indent N] [FILE... | -]
  dq query   [--from F] [--color WHEN] [--delim C] [--no-header]
             [-r | --raw] EXPR [FILE... | -]
  dq hl      [--from F] [--color WHEN] [FILE... | -]
  dq formats
  dq --help | --version

WHEN is auto (default), always or never. FILE '-' or no FILE reads standard
input. The format comes from --from, else the file extension, else from the
input itself. convert requires --to; it never guesses the target format.

--delim C and --no-header are csv/tsv only: C is the single-byte field
separator (use $'\\t' for a tab), --no-header treats the first row as data when
reading and suppresses the header row when writing CSV.

--root NAME names the markup wrapper for --to xml/html (default root).

EXPR is a jq-like path: .name, .\"key\", [\"key\"], [], [i], .*, .., ..name,
@attr, @\"attr\" and [path op lit], with stages joined by '|'. Comparisons are
== != < <= > >=; booleans and null only compare with == and !=.

exit codes: 0 ok, 1 usage, 2 parse or render error, 3 empty query result,
4 I/O error";

/// When to emit ANSI colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColorChoice {
    Auto,
    Always,
    Never,
}

impl ColorChoice {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "auto" => Some(Self::Auto),
            "always" => Some(Self::Always),
            "never" => Some(Self::Never),
            _ => None,
        }
    }

    fn enabled(self) -> bool {
        match self {
            Self::Always => true,
            Self::Never => false,
            Self::Auto => {
                let dumb = std::env::var("TERM").is_ok_and(|term| term == "dumb");
                io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none() && !dumb
            }
        }
    }
}

/// Entry point: dispatch on the command and turn the result into an exit code.
pub fn run<I: IntoIterator<Item = String>>(args: I) -> i32 {
    let args: Vec<String> = args.into_iter().collect();
    let Some((command, rest)) = args.split_first() else {
        return usage_error("no command given");
    };
    match command.as_str() {
        "-h" | "--help" => {
            println!("{USAGE}");
            EXIT_OK
        }
        "-V" | "--version" => {
            println!("dq {}", env!("CARGO_PKG_VERSION"));
            EXIT_OK
        }
        "fmt" => cmd_fmt(rest),
        "convert" => cmd_convert(rest),
        "query" => cmd_query(rest),
        "hl" => cmd_hl(rest),
        "formats" => cmd_formats(rest),
        other if other.starts_with('-') => usage_error(&format!("unknown option '{other}'")),
        other => usage_error(&format!("unknown command '{other}'")),
    }
}

fn usage_error(message: &str) -> i32 {
    eprintln!("dq: {message}");
    eprintln!();
    eprintln!("{USAGE}");
    EXIT_USAGE
}

struct Loaded {
    doc: Doc,
    format: &'static dyn Format,
    /// The text as read, before a parser strips a BOM or normalises it.
    raw: String,
}

/// Read one input, decode it, pick a format, parse. The returned exit code on
/// failure is the one the caller should propagate.
fn load_document(
    input: &str,
    forced: Option<&'static dyn Format>,
    target: Option<&'static dyn Format>,
    opts: &Options,
) -> Result<Loaded, i32> {
    let label = label_for(input);
    let bytes = match read_bytes(input) {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("dq: {label}: {err}");
            return Err(EXIT_IO);
        }
    };
    let text = match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(_) => {
            eprintln!("dq: {label}: input is not valid UTF-8");
            return Err(EXIT_PARSE);
        }
    };
    let candidates: Vec<&'static dyn Format> = match forced {
        Some(format) => vec![format],
        None => {
            let path = (input != "-").then(|| Path::new(input));
            let head = &text.as_bytes()[..text.len().min(4096)];
            let mut candidates = formats::detect_all(path, head);
            if candidates.is_empty() {
                candidates.push(formats::formats()[0]);
            }
            candidates
        }
    };
    let best = candidates[0];
    if let Err(err) = validate_options(best, target, opts) {
        return Err(usage_error(&err));
    }
    let mut best_error = None;
    for format in candidates {
        let mut opts = *opts;
        if opts.delim.is_none() && format.options().delim && has_extension(input, "tsv") {
            opts.delim = Some(b'\t');
        }
        match format.parse(&text, &opts) {
            Ok(doc) => {
                for diagnostic in &doc.diagnostics {
                    eprintln!("dq: {diagnostic}");
                }
                return Ok(Loaded {
                    doc,
                    format,
                    raw: text,
                });
            }
            Err(err) => {
                if best_error.is_none() {
                    best_error = Some(err);
                }
            }
        }
    }
    let err = best_error.expect("at least one candidate was tried");
    eprintln!("dq: {label}: {err}");
    Err(EXIT_PARSE)
}

fn has_extension(input: &str, wanted: &str) -> bool {
    input != "-"
        && Path::new(input)
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case(wanted))
}

fn read_bytes(input: &str) -> io::Result<Vec<u8>> {
    if input == "-" {
        let mut buf = Vec::new();
        io::stdin().lock().read_to_end(&mut buf)?;
        Ok(buf)
    } else {
        std::fs::read(input)
    }
}

fn label_for(input: &str) -> String {
    if input == "-" {
        "<stdin>".to_string()
    } else {
        input.to_string()
    }
}

fn resolve_format(name: Option<&str>) -> Result<Option<&'static dyn Format>, String> {
    match name {
        Some(name) => formats::by_name(name).map(Some).ok_or_else(|| {
            let valid: Vec<&str> = formats::formats()
                .iter()
                .map(|format| format.name())
                .collect();
            format!("unknown format '{name}' (valid: {})", valid.join(", "))
        }),
        None => Ok(None),
    }
}

fn parse_color(value: &str) -> Result<ColorChoice, String> {
    ColorChoice::parse(value)
        .ok_or_else(|| format!("--color needs auto, always or never, not '{value}'"))
}

/// Parse `--delim`: one printable ASCII byte, a literal tab, or the two-letter
/// escape `\t` for a tab. Quotes are rejected because RFC 4180 uses them for
/// field quoting.
fn parse_delim(value: &str) -> Result<u8, String> {
    let byte = if value == "\\t" {
        b'\t'
    } else if value.len() == 1 {
        value.as_bytes()[0]
    } else {
        return Err(format!("--delim needs a single byte, not '{value}'"));
    };
    if byte == b'"' {
        return Err("--delim cannot be a double quote".to_string());
    }
    if byte != b'\t' && !(0x20..=0x7e).contains(&byte) {
        return Err(format!(
            "--delim needs a printable ASCII character, not '{value}'"
        ));
    }
    Ok(byte)
}

fn parse_indent(value: &str) -> Result<usize, String> {
    let parsed = value
        .parse::<usize>()
        .map_err(|_| "--indent needs a non-negative integer".to_string())?;
    if parsed > MAX_INDENT {
        return Err(format!(
            "--indent must be at most {MAX_INDENT}, not {parsed}"
        ));
    }
    Ok(parsed)
}

fn inputs(files: Vec<String>) -> Vec<String> {
    if files.is_empty() {
        vec!["-".to_string()]
    } else {
        files
    }
}

fn cmd_fmt(args: &[String]) -> i32 {
    let mut from: Option<String> = None;
    let mut color = ColorChoice::Auto;
    let mut minify = false;
    let mut indent: Option<usize> = None;
    let mut options = Options::default();
    let mut files: Vec<String> = Vec::new();
    let mut rest_is_file = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if rest_is_file {
            files.push(arg.to_string());
        } else if arg == "--" {
            rest_is_file = true;
        } else if arg == "-" {
            files.push(arg.to_string());
        } else if arg == "-h" || arg == "--help" {
            println!("{USAGE}");
            return EXIT_OK;
        } else if arg == "--from" {
            match args.get(index + 1) {
                Some(value) => {
                    from = Some(value.clone());
                    index += 1;
                }
                None => return usage_error("--from needs a format name"),
            }
        } else if let Some(value) = arg.strip_prefix("--from=") {
            from = Some(value.to_string());
        } else if arg == "--color" {
            match args.get(index + 1) {
                Some(value) => match parse_color(value) {
                    Ok(choice) => {
                        color = choice;
                        index += 1;
                    }
                    Err(err) => return usage_error(&err),
                },
                None => return usage_error("--color needs a value"),
            }
        } else if let Some(value) = arg.strip_prefix("--color=") {
            match parse_color(value) {
                Ok(choice) => color = choice,
                Err(err) => return usage_error(&err),
            }
        } else if arg == "--delim" {
            match args.get(index + 1) {
                Some(value) => match parse_delim(value) {
                    Ok(byte) => {
                        options.delim = Some(byte);
                        index += 1;
                    }
                    Err(err) => return usage_error(&err),
                },
                None => return usage_error("--delim needs a character"),
            }
        } else if let Some(value) = arg.strip_prefix("--delim=") {
            match parse_delim(value) {
                Ok(byte) => options.delim = Some(byte),
                Err(err) => return usage_error(&err),
            }
        } else if arg == "--no-header" {
            options.no_header = true;
        } else if arg == "--minify" {
            if indent.is_some() {
                return usage_error("--minify conflicts with --indent");
            }
            minify = true;
        } else if arg == "--indent" {
            match args.get(index + 1) {
                Some(value) => match parse_indent(value) {
                    Ok(value) => {
                        if minify {
                            return usage_error("--indent conflicts with --minify");
                        }
                        indent = Some(value);
                        index += 1;
                    }
                    Err(err) => return usage_error(&err),
                },
                None => return usage_error("--indent needs a value"),
            }
        } else if let Some(value) = arg.strip_prefix("--indent=") {
            match parse_indent(value) {
                Ok(value) => {
                    if minify {
                        return usage_error("--indent conflicts with --minify");
                    }
                    indent = Some(value);
                }
                Err(err) => return usage_error(&err),
            }
        } else if arg.starts_with('-') {
            return usage_error(&format!("unknown option '{arg}'"));
        } else {
            files.push(arg.to_string());
        }
        index += 1;
    }

    let style = if minify {
        Style::Minify
    } else {
        Style::Pretty {
            indent: indent.unwrap_or(2),
        }
    };
    let forced = match resolve_format(from.as_deref()) {
        Ok(format) => format,
        Err(err) => return usage_error(&err),
    };

    let stdout = io::stdout();
    let mut out = stdout.lock();
    let color = color.enabled();
    for input in &inputs(files) {
        let Loaded { doc, format, .. } = match load_document(input, forced, None, &options) {
            Ok(loaded) => loaded,
            Err(code) => return code,
        };
        let mut render_options = options;
        if render_options.delim.is_none() && format.options().delim && has_extension(input, "tsv") {
            render_options.delim = Some(b'\t');
        }
        let opts = RenderOpts {
            style,
            options: render_options,
            root: "root".to_string(),
        };
        let mut plain = PlainSink::new();
        let rendered = if color {
            let mut sink = AnsiSink::new(&mut plain, &theme::DEFAULT);
            format.render(&doc, &opts, &mut sink)
        } else {
            format.render(&doc, &opts, &mut plain)
        };
        if let Err(err) = rendered {
            eprintln!("dq: {}: {err}", label_for(input));
            return EXIT_PARSE;
        }
        let mut text = plain.into_string();
        text.push('\n');
        if let Err(err) = out.write_all(text.as_bytes()) {
            eprintln!("dq: {err}");
            return EXIT_IO;
        }
    }
    if let Err(err) = out.flush() {
        eprintln!("dq: {err}");
        return EXIT_IO;
    }
    EXIT_OK
}

fn cmd_convert(args: &[String]) -> i32 {
    let mut from: Option<String> = None;
    let mut to: Option<String> = None;
    let mut root = "root".to_string();
    let mut root_given = false;
    let mut color = ColorChoice::Auto;
    let mut minify = false;
    let mut indent: Option<usize> = None;
    let mut options = Options::default();
    let mut files: Vec<String> = Vec::new();
    let mut rest_is_file = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if rest_is_file {
            files.push(arg.to_string());
        } else if arg == "--" {
            rest_is_file = true;
        } else if arg == "-" {
            files.push(arg.to_string());
        } else if arg == "-h" || arg == "--help" {
            println!("{USAGE}");
            return EXIT_OK;
        } else if arg == "--from" {
            match args.get(index + 1) {
                Some(value) => {
                    from = Some(value.clone());
                    index += 1;
                }
                None => return usage_error("--from needs a format name"),
            }
        } else if let Some(value) = arg.strip_prefix("--from=") {
            from = Some(value.to_string());
        } else if arg == "--to" {
            match args.get(index + 1) {
                Some(value) => {
                    to = Some(value.clone());
                    index += 1;
                }
                None => return usage_error("--to needs a format name"),
            }
        } else if let Some(value) = arg.strip_prefix("--to=") {
            to = Some(value.to_string());
        } else if arg == "--root" {
            match args.get(index + 1) {
                Some(value) => {
                    root = value.clone();
                    root_given = true;
                    index += 1;
                }
                None => return usage_error("--root needs an element name"),
            }
        } else if let Some(value) = arg.strip_prefix("--root=") {
            root = value.to_string();
            root_given = true;
        } else if arg == "--color" {
            match args.get(index + 1) {
                Some(value) => match parse_color(value) {
                    Ok(choice) => {
                        color = choice;
                        index += 1;
                    }
                    Err(err) => return usage_error(&err),
                },
                None => return usage_error("--color needs a value"),
            }
        } else if let Some(value) = arg.strip_prefix("--color=") {
            match parse_color(value) {
                Ok(choice) => color = choice,
                Err(err) => return usage_error(&err),
            }
        } else if arg == "--delim" {
            match args.get(index + 1) {
                Some(value) => match parse_delim(value) {
                    Ok(byte) => {
                        options.delim = Some(byte);
                        index += 1;
                    }
                    Err(err) => return usage_error(&err),
                },
                None => return usage_error("--delim needs a character"),
            }
        } else if let Some(value) = arg.strip_prefix("--delim=") {
            match parse_delim(value) {
                Ok(byte) => options.delim = Some(byte),
                Err(err) => return usage_error(&err),
            }
        } else if arg == "--no-header" {
            options.no_header = true;
        } else if arg == "--minify" {
            if indent.is_some() {
                return usage_error("--minify conflicts with --indent");
            }
            minify = true;
        } else if arg == "--indent" {
            match args.get(index + 1) {
                Some(value) => match parse_indent(value) {
                    Ok(value) => {
                        if minify {
                            return usage_error("--indent conflicts with --minify");
                        }
                        indent = Some(value);
                        index += 1;
                    }
                    Err(err) => return usage_error(&err),
                },
                None => return usage_error("--indent needs a value"),
            }
        } else if let Some(value) = arg.strip_prefix("--indent=") {
            match parse_indent(value) {
                Ok(value) => {
                    if minify {
                        return usage_error("--indent conflicts with --minify");
                    }
                    indent = Some(value);
                }
                Err(err) => return usage_error(&err),
            }
        } else if arg.starts_with('-') {
            return usage_error(&format!("unknown option '{arg}'"));
        } else {
            files.push(arg.to_string());
        }
        index += 1;
    }

    let Some(to) = to else {
        return usage_error("convert needs --to FORMAT");
    };
    let target = match resolve_format(Some(&to)) {
        Ok(Some(format)) => format,
        Ok(None) => unreachable!("a name was given"),
        Err(err) => return usage_error(&err),
    };
    if root_given && !target.options().root {
        return usage_error("--root is only valid with an xml or html target");
    }
    if target.options().root && !valid_markup_name(&root) {
        return usage_error(&format!("--root needs an XML element name, not '{root}'"));
    }
    let forced = match resolve_format(from.as_deref()) {
        Ok(format) => format,
        Err(err) => return usage_error(&err),
    };
    let style = if minify {
        Style::Minify
    } else {
        Style::Pretty {
            indent: indent.unwrap_or(2),
        }
    };

    let stdout = io::stdout();
    let mut out = stdout.lock();
    let color = color.enabled();
    for input in &inputs(files) {
        let Loaded { doc, .. } = match load_document(input, forced, Some(target), &options) {
            Ok(loaded) => loaded,
            Err(code) => return code,
        };
        let mut render_options = options;
        if render_options.delim.is_none() && target.options().delim && has_extension(input, "tsv") {
            render_options.delim = Some(b'\t');
        }
        let render_opts = RenderOpts {
            style,
            options: render_options,
            root: root.clone(),
        };
        let mut plain = PlainSink::new();
        let rendered = if color {
            let mut sink = AnsiSink::new(&mut plain, &theme::DEFAULT);
            convert::convert(target, &doc, &render_opts, &mut sink)
        } else {
            convert::convert(target, &doc, &render_opts, &mut plain)
        };
        if let Err(err) = rendered {
            eprintln!("dq: {}: {err}", label_for(input));
            return EXIT_PARSE;
        }
        let mut text = plain.into_string();
        text.push('\n');
        if let Err(err) = out.write_all(text.as_bytes()) {
            eprintln!("dq: {err}");
            return EXIT_IO;
        }
    }
    if let Err(err) = out.flush() {
        eprintln!("dq: {err}");
        return EXIT_IO;
    }
    EXIT_OK
}

/// Same rule as the markup projection: ASCII XML names only.
fn valid_markup_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '.'))
}

/// CSV options are valid when either end of the operation is a csv/tsv format.
fn validate_options(
    source: &dyn Format,
    target: Option<&dyn Format>,
    options: &Options,
) -> Result<(), String> {
    let source_support = source.options();
    let target_support = target.map(|format| format.options()).unwrap_or_default();
    let delim_ok = source_support.delim || target_support.delim;
    let no_header_ok = source_support.no_header || target_support.no_header;
    if (options.delim.is_some() && !delim_ok) || (options.no_header && !no_header_ok) {
        return Err(
            "--delim and --no-header are only valid when the source or target is csv/tsv (--to csv or --from csv)"
                .to_string(),
        );
    }
    Ok(())
}

fn cmd_query(args: &[String]) -> i32 {
    let mut from: Option<String> = None;
    let mut color = ColorChoice::Auto;
    let mut raw = false;
    let mut options = Options::default();
    let mut files: Vec<String> = Vec::new();
    let mut expr: Option<String> = None;
    let mut rest_is_file = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if rest_is_file {
            if expr.is_none() {
                return usage_error("query needs an expression");
            }
            files.push(arg.to_string());
        } else if arg == "--" {
            rest_is_file = true;
        } else if arg == "-h" || arg == "--help" {
            println!("{USAGE}");
            return EXIT_OK;
        } else if arg == "--from" {
            match args.get(index + 1) {
                Some(value) => {
                    from = Some(value.clone());
                    index += 1;
                }
                None => return usage_error("--from needs a format name"),
            }
        } else if let Some(value) = arg.strip_prefix("--from=") {
            from = Some(value.to_string());
        } else if arg == "--color" {
            match args.get(index + 1) {
                Some(value) => match parse_color(value) {
                    Ok(choice) => {
                        color = choice;
                        index += 1;
                    }
                    Err(err) => return usage_error(&err),
                },
                None => return usage_error("--color needs a value"),
            }
        } else if let Some(value) = arg.strip_prefix("--color=") {
            match parse_color(value) {
                Ok(choice) => color = choice,
                Err(err) => return usage_error(&err),
            }
        } else if arg == "--delim" {
            match args.get(index + 1) {
                Some(value) => match parse_delim(value) {
                    Ok(byte) => {
                        options.delim = Some(byte);
                        index += 1;
                    }
                    Err(err) => return usage_error(&err),
                },
                None => return usage_error("--delim needs a character"),
            }
        } else if let Some(value) = arg.strip_prefix("--delim=") {
            match parse_delim(value) {
                Ok(byte) => options.delim = Some(byte),
                Err(err) => return usage_error(&err),
            }
        } else if arg == "--no-header" {
            options.no_header = true;
        } else if arg == "-r" || arg == "--raw" {
            raw = true;
        } else if arg == "-" {
            if expr.is_none() {
                return usage_error("query needs an expression");
            }
            files.push(arg.to_string());
        } else if arg.starts_with('-') {
            return usage_error(&format!("unknown option '{arg}'"));
        } else if expr.is_none() {
            expr = Some(arg.to_string());
        } else {
            files.push(arg.to_string());
        }
        index += 1;
    }

    let Some(expr) = expr else {
        return usage_error("query needs an expression");
    };
    let program = match query::parse(&expr) {
        Ok(program) => program,
        Err(err) => return usage_error(&err.to_string()),
    };
    let forced = match resolve_format(from.as_deref()) {
        Ok(format) => format,
        Err(err) => return usage_error(&err),
    };

    let stdout = io::stdout();
    let mut out = stdout.lock();
    let mut total = 0_usize;
    let color = color.enabled();
    for input in &inputs(files) {
        let Loaded { doc, .. } = match load_document(input, forced, None, &options) {
            Ok(loaded) => loaded,
            Err(code) => return code,
        };
        for id in match query::eval(&doc, &program) {
            Ok(ids) => ids,
            Err(err) => {
                eprintln!("dq: {input}: {err}");
                return EXIT_USAGE;
            }
        } {
            total += 1;
            let mut plain = PlainSink::new();
            let rendered = if color {
                let mut sink = AnsiSink::new(&mut plain, &theme::DEFAULT);
                print::write_result(&doc, id, raw, &mut sink)
            } else {
                print::write_result(&doc, id, raw, &mut plain)
            };
            if let Err(err) = rendered {
                eprintln!("dq: {}: {err}", label_for(input));
                return EXIT_PARSE;
            }
            let mut line = plain.into_string();
            line.push('\n');
            if let Err(err) = out.write_all(line.as_bytes()) {
                eprintln!("dq: {err}");
                return EXIT_IO;
            }
        }
    }
    if let Err(err) = out.flush() {
        eprintln!("dq: {err}");
        return EXIT_IO;
    }
    if total == 0 { EXIT_EMPTY } else { EXIT_OK }
}

fn cmd_hl(args: &[String]) -> i32 {
    let mut from: Option<String> = None;
    let mut color = ColorChoice::Auto;
    let mut files: Vec<String> = Vec::new();
    let mut rest_is_file = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if rest_is_file {
            files.push(arg.to_string());
        } else if arg == "--" {
            rest_is_file = true;
        } else if arg == "-" {
            files.push(arg.to_string());
        } else if arg == "-h" || arg == "--help" {
            println!("{USAGE}");
            return EXIT_OK;
        } else if arg == "--from" {
            match args.get(index + 1) {
                Some(value) => {
                    from = Some(value.clone());
                    index += 1;
                }
                None => return usage_error("--from needs a format name"),
            }
        } else if let Some(value) = arg.strip_prefix("--from=") {
            from = Some(value.to_string());
        } else if arg == "--color" {
            match args.get(index + 1) {
                Some(value) => match parse_color(value) {
                    Ok(choice) => {
                        color = choice;
                        index += 1;
                    }
                    Err(err) => return usage_error(&err),
                },
                None => return usage_error("--color needs a value"),
            }
        } else if let Some(value) = arg.strip_prefix("--color=") {
            match parse_color(value) {
                Ok(choice) => color = choice,
                Err(err) => return usage_error(&err),
            }
        } else if arg.starts_with('-') {
            return usage_error(&format!("unknown option '{arg}'"));
        } else {
            files.push(arg.to_string());
        }
        index += 1;
    }

    let forced = match resolve_format(from.as_deref()) {
        Ok(format) => format,
        Err(err) => return usage_error(&err),
    };

    let stdout = io::stdout();
    let mut out = stdout.lock();
    let color = color.enabled();
    for input in &inputs(files) {
        let Loaded { doc, format, raw } =
            match load_document(input, forced, None, &Options::default()) {
                Ok(loaded) => loaded,
                Err(code) => return code,
            };
        let mut plain = PlainSink::new();
        if color {
            let mut sink = AnsiSink::new(&mut plain, &theme::DEFAULT);
            highlight(&doc, format, &mut sink);
        } else {
            highlight(&doc, format, &mut plain);
        }
        let mut text = String::new();
        if raw.starts_with('\u{feff}') && !doc.src.starts_with('\u{feff}') {
            text.push('\u{feff}');
        }
        text.push_str(&plain.into_string());
        if let Err(err) = out.write_all(text.as_bytes()) {
            eprintln!("dq: {err}");
            return EXIT_IO;
        }
    }
    if let Err(err) = out.flush() {
        eprintln!("dq: {err}");
        return EXIT_IO;
    }
    EXIT_OK
}

/// Walk every leaf span in document order, writing gaps verbatim and tokens
/// with the role the tree gives them, falling back to the format's own
/// classification for plain values. Bytes already emitted are skipped, so
/// overlapping spans cannot duplicate output.
fn highlight(doc: &Doc, format: &'static dyn Format, sink: &mut dyn Sink) {
    let roles = doc.roles();
    let mut ids = Vec::new();
    traverse::leaves(doc, doc.root, &mut ids);
    let mut cursor = 0_usize;
    for id in ids {
        let span = doc.span(id);
        let start = span.start as usize;
        let end = span.end as usize;
        if start > end || end > doc.src.len() || start < cursor {
            continue;
        }
        if let Some(gap) = doc.src.get(cursor..start) {
            sink.text(gap);
        }
        let kind = roles.kind(id).unwrap_or_else(|| format.tok(doc, id));
        sink.tok(kind, doc.slice(span));
        cursor = end;
    }
    if let Some(tail) = doc.src.get(cursor..) {
        sink.text(tail);
    }
}

/// A comma-joined column with `prefix` on every entry, or `-` when the list is
/// empty so every line keeps three fields. Extensions carry a leading dot.
fn column(values: &[&'static str], prefix: &str) -> String {
    if values.is_empty() {
        "-".to_string()
    } else {
        values
            .iter()
            .map(|value| format!("{prefix}{value}"))
            .collect::<Vec<_>>()
            .join(",")
    }
}

fn cmd_formats(args: &[String]) -> i32 {
    match args {
        [] => {}
        [arg] if arg == "-h" || arg == "--help" => {
            println!("{USAGE}");
            return EXIT_OK;
        }
        [arg, ..] => {
            return usage_error(&format!("formats takes no arguments, got '{arg}'"));
        }
    }
    let mut list = formats::formats().to_vec();
    list.sort_by_key(|format| format.name());
    let stdout = io::stdout();
    let mut out = stdout.lock();
    for format in list {
        let line = format!(
            "{} {} {}",
            format.name(),
            column(format.aliases(), ""),
            column(format.extensions(), ".")
        );
        if let Err(err) = writeln!(out, "{line}") {
            eprintln!("dq: {err}");
            return EXIT_IO;
        }
    }
    if let Err(err) = out.flush() {
        eprintln!("dq: {err}");
        return EXIT_IO;
    }
    EXIT_OK
}
