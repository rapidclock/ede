//! End-to-end helper behavior through the shipped executable and its private pipes.

use std::{
    io::Write,
    process::{Command, Output, Stdio},
};

/// The wire category for level-one headings, independent of the active palette.
const HEADING_1: u8 = 15;
const QUOTE_MARKER: u8 = 23;
const CODE_DELIMITER: u8 = 24;
const EMPHASIS: u8 = 26;
const STRIKETHROUGH: u8 = 28;
const LINK: u8 = 29;
const SEPARATOR: u8 = 34;
const RST: u8 = 13;
const CSV: u8 = 14;
const TSV: u8 = 15;
const C: u8 = 16;
const CPP: u8 = 17;
const JAVA: u8 = 18;
const GO: u8 = 19;
/// The Markdown inline query follows every registered language on the wire.
const MARKDOWN_INLINE: u8 = 20;
const STRING: u8 = 1;
const NUMBER: u8 = 2;
const KEYWORD: u8 = 3;
const TYPE: u8 = 4;
const PROPERTY: u8 = 5;
const FUNCTION: u8 = 7;
const CONSTANT: u8 = 8;
const OPERATOR: u8 = 9;
const VARIABLE: u8 = 11;
const ATTRIBUTE: u8 = 13;

/// Build a worker request from original logical bytes and one scalar-aligned viewport.
fn request(language: u8, text: &str, rules: &[(u8, &str)]) -> Vec<u8> {
    request_with_aliases(language, text, &[], rules)
}

/// [`request`] with Markdown fence aliases, as configured ones are sent:
/// lowercase alias and target language code (0 for plain).
fn request_with_aliases(
    language: u8,
    text: &str,
    aliases: &[(&str, u8)],
    rules: &[(u8, &str)],
) -> Vec<u8> {
    let mut input = vec![b'O', language];
    push(&mut input, aliases.len() as u32);
    for (alias, target) in aliases {
        push(&mut input, alias.len() as u32);
        input.extend_from_slice(alias.as_bytes());
        input.push(*target);
    }
    push(&mut input, rules.len() as u32);
    for (id, source) in rules {
        input.push(*id);
        push(&mut input, source.len() as u32);
        input.extend_from_slice(source.as_bytes());
    }
    push(&mut input, text.len() as u32);
    input.extend_from_slice(text.as_bytes());
    input.push(b'P');
    push(&mut input, 250);
    push(&mut input, 1);
    let mut runs: Vec<(u32, u32, u32)> = Vec::new();
    for (offset, scalar) in text.char_indices() {
        let offset = offset as u32;
        let bytes = scalar.len_utf8() as u32;
        if let Some(last) = runs.last_mut()
            && last.1 == offset
            && last.2 == bytes
        {
            last.1 += bytes;
        } else {
            runs.push((offset, offset + bytes, bytes));
        }
    }
    push(&mut input, runs.len() as u32);
    for (start, end, stride) in runs {
        push(&mut input, start);
        push(&mut input, end);
        push(&mut input, stride);
    }
    input
}

fn push(packet: &mut Vec<u8>, number: u32) {
    packet.extend_from_slice(&number.to_le_bytes());
}

/// Exercise the production CLI before any terminal modes or configuration paths are opened.
///
/// A reply that only timed out is retried (see [`retry_timeouts`]).
fn run_worker(packet: Vec<u8>) -> Output {
    retry_timeouts(|| run_command(Command::new(env!("CARGO_BIN_EXE_ede")), packet.clone()))
}

/// How many times a request that timed out is tried in all.
const TIMEOUT_ATTEMPTS: usize = 5;

/// Run a worker request, again in a fresh worker while it answers TIMEOUT.
///
/// Every request asks for the production maximum budget (250 ms). On a
/// loaded test machine a correct worker can exceed it and answer `RRT`
/// (READY, READY, TIMEOUT), the intended fallback, which says nothing about
/// highlighting. Only that exact reply from a cleanly exiting worker is
/// retried, at most [`TIMEOUT_ATTEMPTS`] times in all; any other reply, or
/// the last timeout, is returned for the caller to judge.
fn retry_timeouts(mut run: impl FnMut() -> Output) -> Output {
    let mut output = run();
    for _ in 1..TIMEOUT_ATTEMPTS {
        if !(output.status.success() && output.stdout == b"RRT") {
            break;
        }
        eprintln!("syntax worker timed out under load; retrying");
        output = run();
    }
    output
}

fn run_command(mut command: Command, packet: Vec<u8>) -> Output {
    let mut worker = command
        .arg("--ede-syntax-worker")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = worker.stdin.take().unwrap();
    let writer = std::thread::spawn(move || input.write_all(&packet));
    let output = worker.wait_with_output().unwrap();
    let _ = writer.join().unwrap();
    output
}

#[derive(Debug)]
struct Reply {
    arena: u32,
    native: u32,
    ranges: Vec<(u32, u32, u8)>,
}

impl Reply {
    fn parse(output: Output) -> Self {
        let data = output.stdout;
        assert!(
            output.status.success(),
            "{:?} {:?}: {}",
            output.status,
            data,
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            data.starts_with(b"RRD"),
            "unexpected response {data:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let number = |index| u32::from_le_bytes(data[index..index + 4].try_into().unwrap());
        assert_eq!(number(3), 1);
        let count = number(15) as usize;
        assert_eq!(data.len(), 19 + count * 9);
        Self {
            arena: number(7),
            native: number(11),
            ranges: (0..count)
                .map(|i| {
                    let start = 19 + i * 9;
                    (number(start), number(start + 4), data[start + 8])
                })
                .collect(),
        }
    }

    fn at(&self, text: &str, token: &str) -> Option<u8> {
        let at = text.find(token).unwrap() as u32;
        self.ranges
            .iter()
            .find(|&&(start, end, _)| start <= at && at < end)
            .map(|&(_, _, category)| category)
    }
}

/// A worker that times out is asked again; any other reply is final, and a
/// worker that times out every time is judged on its last reply.
#[test]
fn timed_out_requests_are_retried_a_bounded_number_of_times() {
    use std::os::unix::process::ExitStatusExt;
    let reply = |stdout: &[u8]| Output {
        status: std::process::ExitStatus::from_raw(0),
        stdout: stdout.to_vec(),
        stderr: Vec::new(),
    };
    let mut answers = vec![reply(b"RRT"), reply(b"RRT"), reply(b"RRD")].into_iter();
    let mut runs = 0;
    let output = retry_timeouts(|| {
        runs += 1;
        answers.next().unwrap_or_else(|| reply(b"RRD"))
    });
    assert_eq!((runs, output.stdout.as_slice()), (3, &b"RRD"[..]));

    let mut runs = 0;
    let output = retry_timeouts(|| {
        runs += 1;
        reply(b"RRI")
    });
    assert_eq!((runs, output.stdout.as_slice()), (1, &b"RRI"[..]));

    let mut runs = 0;
    let output = retry_timeouts(|| {
        runs += 1;
        reply(b"RRT")
    });
    assert_eq!(
        (runs, output.stdout.as_slice()),
        (TIMEOUT_ATTEMPTS, &b"RRT"[..])
    );
}

/// H01: semantics and real native allocation routing with the bundled runtime on each platform.
#[test]
fn installed_worker_highlights_all_bundled_languages() {
    for (id, source, token, category) in [
        (1, "# Heading\n\nOrdinary text", "Heading", HEADING_1),
        (2, "[table]\nnumber = 42\n", "42", 2),
        (3, "top: &here 'é'\nvalue: *here\n", "value", 5),
        (4, r#"{"key": 42}"#, "\"key", 5),
        (5, "const n = `hi ${42}`;", "const", 3),
        (6, "interface Example<T> { value: T }", "Example", 4),
        (7, "def hello():\n    return f'hi {42}'\n", "42", 2),
        (8, "fn main() { println!(r#\"é\"#); }", "r#", 1),
        (9, "# comment\n[section]\nk=v ; text\nlast=value", "last", 5),
        (10, "<root a=\"é\">&amp;<![CDATA[<]]></root>", "&amp;", 8),
        (11, "<p class='hi'><!-- comment --></p>", "class", 13),
        (12, ".foo { color: #ffaabb; width: 2px; }", "color", 5),
        (RST, "Résumé\n======\n", "Résumé", HEADING_1),
        (CSV, "name,42", "42", 2),
        (TSV, "name\t42", "42", 2),
        (C, "int main(void) { return 0; }", "main", FUNCTION),
        (CPP, "auto x = nullptr;", "nullptr", CONSTANT),
        (JAVA, "class A { void run() {} }", "run", FUNCTION),
        (GO, "package main\nfunc main() {}\n", "func", KEYWORD),
    ] {
        let reply = Reply::parse(run_worker(request(id, source, &[])));
        assert_eq!(
            reply.at(source, token),
            Some(category),
            "{source:?}: {reply:?}"
        );
        assert!(
            reply.arena > 0 && reply.arena <= 64 * 1024 * 1024,
            "{reply:?}"
        );
        assert!(
            reply.native > 0,
            "C allocations bypassed the arena for grammar {id}"
        );
    }
}

/// A2: reStructuredText styles source markup while preserving plain prose.
#[test]
fn restructuredtext_highlights_structural_and_inline_markup() {
    let source = concat!(
        "Résumé\n======\n\n",
        "Plain *emphasis*, **strong**, ``literal`` and project_.\n\n",
        ".. a comment\n\n",
        ".. note::\n\n   Directive body.\n",
    );
    let reply = Reply::parse(run_worker(request(RST, source, &[])));
    for (token, expected) in [
        ("Résumé", Some(HEADING_1)),
        ("Plain", None),
        ("emphasis", Some(EMPHASIS)),
        ("strong", Some(27)),
        ("literal", Some(14)),
        ("project_", Some(LINK)),
        ("a comment", Some(0)),
        ("note", Some(3)),
    ] {
        assert_eq!(reply.at(source, token), expected, "{token}: {reply:?}");
    }
}

/// A3: both delimiters distinguish quoted separators from record separators.
#[test]
fn delimited_highlighting_handles_quoted_and_empty_fields() {
    for (id, delimiter, other_delimiter) in [(CSV, ',', '\t'), (TSV, '\t', ',')] {
        let source = format!(
            "{delimiter}header{delimiter}{delimiter}\r\n\r\nplain{other_delimiter}text{delimiter}\"café{delimiter}inside\"\"quote\r\ncontinued\"{delimiter}-1.25e+3{delimiter}true\r\n\"simple\"{delimiter}7"
        );
        let reply = Reply::parse(run_worker(request(id, &source, &[])));
        for (token, expected) in [
            (format!("{delimiter}header"), Some(SEPARATOR)),
            (format!("{delimiter}inside"), Some(1)),
            (format!("{other_delimiter}text"), None),
            ("header".into(), None),
            ("\"\"quote".into(), Some(1)),
            ("continued".into(), Some(1)),
            (format!("{delimiter}-1"), Some(SEPARATOR)),
            ("-1.25e+3".into(), Some(2)),
            ("true".into(), Some(8)),
            ("simple".into(), Some(1)),
            ("7".into(), Some(2)),
        ] {
            assert_eq!(reply.at(&source, &token), expected, "{token:?}: {reply:?}");
        }
    }
}

/// A3: literal quotes in plain TSV fields leave subsequent fields highlighted.
#[test]
fn tsv_unquoted_fields_can_include_literal_quotes() {
    let source = "item\tquantity\n4\" pipe\t42\nunit\ttrue\n\"note\t7";
    let reply = Reply::parse(run_worker(request(TSV, source, &[])));
    for (token, category) in [
        ("4\" pipe", None),
        ("\t42", Some(SEPARATOR)),
        ("42", Some(2)),
        ("true", Some(8)),
        ("\"note", None),
        ("7", Some(2)),
    ] {
        assert_eq!(reply.at(source, token), category, "{token:?}: {reply:?}");
    }
}

/// A1: bundled Markdown aliases use the new parsers and their custom queries.
#[test]
fn markdown_fences_use_new_languages_and_custom_queries() {
    let source = concat!(
        "```REST\nHeading\n=======\n```\n\n",
        "```csv\nleft,42\n```\n\n",
        "```tsv\nright\ttrue\n```\n",
    );
    let rules = &[(CSV, "(unquoted_field) @property")];
    let reply = Reply::parse(run_worker(request(1, source, rules)));
    assert_eq!(reply.at(source, "Heading"), Some(HEADING_1));
    assert_eq!(reply.at(source, ",42"), Some(SEPARATOR));
    assert_eq!(reply.at(source, "42"), Some(5));
    assert_eq!(reply.at(source, "\ttrue"), Some(SEPARATOR));
    assert_eq!(reply.at(source, "true"), Some(8));
}

/// Assert the first occurrence of each token against its expected wire category.
fn assert_tokens(language: u8, source: &str, expected: &[(&str, Option<u8>)]) {
    let reply = Reply::parse(run_worker(request(language, source, &[])));
    for &(token, category) in expected {
        assert_eq!(reply.at(source, token), category, "{token:?}: {reply:?}");
    }
}

/// A2/A5: C colors declarations, member calls, fields, literals, and the preprocessor.
#[test]
fn c_highlights_declarations_calls_fields_and_literals() {
    let source = concat!(
        "#include <stdio.h>\n",
        "#define MAX_LEN 16\n",
        "/* note */\n",
        "static const char *name = \"hi\\n\";\n",
        "struct point { int xs; double *weights; };\n",
        "auto int add(int left, int right) { return left + right; }\n",
        "int main(void) {\n",
        "    struct point p = { .xs = 1 };\n",
        "    char letter = 'z';\n",
        "    bool ok = true;\n",
        "    void *none = NULL;\n",
        "    void *other = nullptr;\n",
        "    p.xs = add(p.xs, MAX_LEN);\n",
        "    ops.run(local);\n",
        "    int (paren)(int, int);\n",
        "    (paren)(1, 2);\n",
        "    (ops.step)(1);\n",
        "    ops.step = 0;\n",
        "    int (*hook)(int);\n",
        "    (*hook)(1);\n",
        "    int (/*decl*/ named)(int value);\n",
        "    (/*call*/ named)(1);\n",
        "    return 0x1F;\n",
        "}\n",
    );
    assert_tokens(
        C,
        source,
        &[
            ("#include", Some(KEYWORD)),
            ("<stdio.h>", Some(STRING)),
            ("#define", Some(KEYWORD)),
            ("MAX_LEN", Some(CONSTANT)),
            // The grammar keeps macro bodies as opaque preprocessor text.
            ("16", None),
            ("/* note */", Some(0)),
            ("static", Some(KEYWORD)),
            ("char", Some(TYPE)),
            ("\"hi", Some(STRING)),
            ("\\n", Some(STRING)),
            ("point", Some(TYPE)),
            ("xs;", Some(PROPERTY)),
            ("weights", Some(PROPERTY)),
            ("auto", Some(KEYWORD)),
            ("add", Some(FUNCTION)),
            ("left", None),
            ("+", Some(OPERATOR)),
            ("xs = 1", Some(PROPERTY)),
            ("'z'", Some(STRING)),
            ("true", Some(CONSTANT)),
            ("NULL", Some(CONSTANT)),
            // Not upper case, so only the null literal pattern colors it.
            ("nullptr", Some(CONSTANT)),
            ("xs = add", Some(PROPERTY)),
            ("ops", None),
            ("run", Some(FUNCTION)),
            ("add(p.xs", Some(FUNCTION)),
            ("paren)(int", Some(FUNCTION)),
            ("paren)(1", Some(FUNCTION)),
            ("step)(1", Some(FUNCTION)),
            ("step = 0", Some(PROPERTY)),
            // Function pointers are variables, not function names.
            ("hook)(int", None),
            ("hook)(1", None),
            // Comments inside parentheses do not hide the function name.
            ("named)(int", Some(FUNCTION)),
            ("named)(1", Some(FUNCTION)),
            ("local", None),
            ("return", Some(KEYWORD)),
            ("0x1F", Some(NUMBER)),
        ],
    );
}

/// A2/A5: C++ adds classes, methods, qualified names, templates, and its own literals.
#[test]
fn cpp_highlights_classes_methods_and_qualified_names() {
    let source = concat!(
        "#include <vector>\n",
        "namespace App {\n",
        "class Widget {\n",
        "public:\n",
        "    virtual void draw() const;\n",
        "    int count;\n",
        "};\n",
        "}\n",
        "void App::Widget::draw() const {\n",
        "    auto self = this;\n",
        "    std::vector<int> items;\n",
        "    items.push_back(42);\n",
        "    App::Widget *pointer = nullptr;\n",
        "    auto now = std::chrono::steady_clock::now();\n",
        "    auto raw = R\"(text)\";\n",
        "    std::sort(items.begin(), items.end());\n",
        "    item.Base::paint();\n",
        "    pointer->App::Base::render();\n",
        "    item.Base::size = 1;\n",
        "    item.~Gadget();\n",
        "    (item.wipe)();\n",
        "    item.wipe = 0;\n",
        "    item.a::b::Base::sketch();\n",
        "    pointer->a::b::Base::trace();\n",
        "    item.a::b::Base::depth = 1;\n",
        "    (item.a::b::Base::shade)();\n",
        "    (pointer->Base::blend)();\n",
        "    (item.Base::fill)();\n",
        "    (item.~Ghost)();\n",
        "    (item.a::b::Base::width) = 2;\n",
        "    a::b::c::d::deep();\n",
        "    item.a::b::c::Base::deeper();\n",
        "    auto cast = static_cast<int>(raw);\n",
        "    dynamic_cast<Base *>(pointer);\n",
        "    const_cast<int *>(&cast);\n",
        "    reinterpret_cast<long>(pointer);\n",
        "    typeid(cast);\n",
        "    make<int>();\n",
        "    item.call<int>();\n",
        "    order = left <=> right;\n",
        "    item.*member;\n",
        "    pointer->*member;\n",
        "    bool ok = false && MAX_SIZE;\n",
        "    // done\n",
        "}\n",
        "App::Widget::~Widget() {}\n",
        "a::b::W::~W() {}\n",
        "struct Derived : Shape { void reset() { Shape::~Shape(); } };\n",
        "template<class T> T twice(T x) { return x + x; }\n",
        "template<class T> void use(T& obj, T* p) {\n",
        "    obj.template invoke<int>();\n",
        "    p->template fetch<double>();\n",
        "    T::template create<int>();\n",
        "    (/*dispatch*/ obj.daub)();\n",
        "}\n",
        "auto reference = &twice<int>;\n",
        "struct Relic { ~ /*note*/ Relic(); };\n",
    );
    assert_tokens(
        CPP,
        source,
        &[
            ("#include", Some(KEYWORD)),
            ("namespace", Some(KEYWORD)),
            ("App", Some(TYPE)),
            ("class", Some(KEYWORD)),
            ("Widget", Some(TYPE)),
            ("public", Some(KEYWORD)),
            ("virtual", Some(KEYWORD)),
            ("void", Some(TYPE)),
            ("draw", Some(FUNCTION)),
            ("count", Some(PROPERTY)),
            ("draw() const {", Some(FUNCTION)),
            ("auto", Some(TYPE)),
            ("self", None),
            ("this", Some(VARIABLE)),
            ("std", None),
            ("push_back", Some(FUNCTION)),
            ("42", Some(NUMBER)),
            ("nullptr", Some(CONSTANT)),
            ("R\"(text)\"", Some(STRING)),
            ("now()", Some(FUNCTION)),
            ("sort", Some(FUNCTION)),
            ("paint", Some(FUNCTION)),
            ("render", Some(FUNCTION)),
            ("size", Some(PROPERTY)),
            ("Gadget", Some(FUNCTION)),
            ("wipe)()", Some(FUNCTION)),
            ("wipe = 0", Some(PROPERTY)),
            ("sketch", Some(FUNCTION)),
            ("trace", Some(FUNCTION)),
            ("depth", Some(PROPERTY)),
            ("shade", Some(FUNCTION)),
            ("blend", Some(FUNCTION)),
            ("fill", Some(FUNCTION)),
            ("Ghost", Some(FUNCTION)),
            ("width", Some(PROPERTY)),
            ("deep()", Some(FUNCTION)),
            ("deeper", Some(FUNCTION)),
            ("Shape(); }", Some(FUNCTION)),
            ("invoke", Some(FUNCTION)),
            ("fetch", Some(FUNCTION)),
            ("create", Some(FUNCTION)),
            ("daub", Some(FUNCTION)),
            // The reference, not the earlier definition `twice(T x)`.
            ("twice<int>", Some(FUNCTION)),
            ("Relic(); }", Some(FUNCTION)),
            ("static_cast", Some(KEYWORD)),
            ("dynamic_cast", Some(KEYWORD)),
            ("const_cast", Some(KEYWORD)),
            ("reinterpret_cast", Some(KEYWORD)),
            ("typeid", Some(KEYWORD)),
            ("make", Some(FUNCTION)),
            ("call", Some(FUNCTION)),
            ("<=>", Some(OPERATOR)),
            (".*", Some(OPERATOR)),
            ("->*", Some(OPERATOR)),
            ("begin", Some(FUNCTION)),
            ("false", Some(CONSTANT)),
            ("MAX_SIZE", Some(CONSTANT)),
            ("// done", Some(0)),
            ("Widget() {}", Some(FUNCTION)),
            // A single capital would otherwise match the upper-case constant rule.
            ("W() {}", Some(FUNCTION)),
        ],
    );
}

/// A3/A5: Java colors types, methods, annotations, literals, and constants.
#[test]
fn java_highlights_types_methods_annotations_and_literals() {
    let source = concat!(
        "package demo;\n",
        "import java.util.List;\n",
        "/** Doc */\n",
        "@Deprecated\n",
        "public class Greeter extends Base {\n",
        "    private static final int MAX_COUNT = 3;\n",
        "    static final int K = 0b1010;\n",
        "    int scaled = K * 2;\n",
        "    // line\n",
        "    public Greeter() { super(); }\n",
        "    String greet(char letter) {\n",
        "        String local = \"hi\\t\";\n",
        "        boolean ok = true;\n",
        "        Object none = null;\n",
        "        items.add(local);\n",
        "        return Math.max(1, 2.5) + 'x';\n",
        "    }\n",
        "}\n",
    );
    assert_tokens(
        JAVA,
        source,
        &[
            ("package", Some(KEYWORD)),
            ("import", Some(KEYWORD)),
            ("/** Doc */", Some(0)),
            ("@", Some(OPERATOR)),
            ("Deprecated", Some(ATTRIBUTE)),
            ("Greeter", Some(TYPE)),
            ("extends", Some(KEYWORD)),
            ("Base", Some(TYPE)),
            ("int", Some(TYPE)),
            ("MAX_COUNT", Some(CONSTANT)),
            ("K =", Some(CONSTANT)),
            ("0b1010", Some(NUMBER)),
            ("K *", Some(CONSTANT)),
            ("Greeter()", Some(TYPE)),
            ("3;", Some(NUMBER)),
            ("// line", Some(0)),
            ("super", Some(FUNCTION)),
            ("String", Some(TYPE)),
            ("greet", Some(FUNCTION)),
            ("letter", None),
            ("\"hi", Some(STRING)),
            ("\\t", Some(STRING)),
            ("boolean", Some(TYPE)),
            ("true", Some(CONSTANT)),
            ("null", Some(CONSTANT)),
            ("items", None),
            ("add", Some(FUNCTION)),
            ("Math", Some(TYPE)),
            ("max", Some(FUNCTION)),
            ("2.5", Some(NUMBER)),
            ("'x'", Some(STRING)),
        ],
    );
}

/// A4/A5: Go method names outrank the generic field capture at declarations and calls.
#[test]
fn go_highlights_methods_builtins_and_literals() {
    let source = concat!(
        "package main\n\n",
        "import \"fmt\"\n\n",
        "// Shape is documented.\n",
        "type Point struct {\n",
        "\tX int\n",
        "}\n\n",
        "func (p *Point) Scale(factor float64) {\n",
        "\tlocal := factor * 2.5i\n",
        "\tp.X = len(fmt.Sprintf(\"%d\\n\", 'r'))\n",
        "\tp.Scale(1)\n",
        "\tvar err error = nil\n",
        "\t_ = local == true || iota == 0\n",
        "\tnamed := Point{X: 1}\n",
        "\tanon := struct{ Field int }{Field: 42}\n",
        "\tlookup := map[int]int{key: 7}\n",
        "\tnamed.X &^= 3 &^ 1\n",
        "}\n",
    );
    assert_tokens(
        GO,
        source,
        &[
            ("package", Some(KEYWORD)),
            ("\"fmt\"", Some(STRING)),
            ("// Shape", Some(0)),
            ("Point", Some(TYPE)),
            ("struct", Some(KEYWORD)),
            ("X int", Some(PROPERTY)),
            ("int\n", Some(TYPE)),
            ("func", Some(KEYWORD)),
            ("Scale", Some(FUNCTION)),
            ("float64", Some(TYPE)),
            ("local", None),
            (":=", Some(OPERATOR)),
            ("2.5i", Some(NUMBER)),
            ("X = len", Some(PROPERTY)),
            ("len", Some(FUNCTION)),
            ("fmt.", None),
            ("Sprintf", Some(FUNCTION)),
            ("\\n", Some(STRING)),
            ("'r'", Some(STRING)),
            ("Scale(1)", Some(FUNCTION)),
            ("err", None),
            ("nil", Some(CONSTANT)),
            ("true", Some(CONSTANT)),
            ("iota", Some(CONSTANT)),
            ("X: 1", Some(PROPERTY)),
            ("Field int", Some(PROPERTY)),
            ("Field: 42", Some(PROPERTY)),
            // Map keys are ordinary expressions and keep their terminal color.
            ("key: 7", None),
            ("&^=", Some(OPERATOR)),
            ("&^ 1", Some(OPERATOR)),
        ],
    );
}

/// A1: Markdown fences accept the new extensions as aliases and honor custom queries.
#[test]
fn markdown_fences_use_c_family_java_and_go() {
    let source = concat!(
        "```C\nint first(void);\n```\n\n",
        "```c++\nauto second = nullptr;\n```\n\n",
        "```java\nclass Third {}\n```\n\n",
        "```go\nvar fourth = nil\n```\n",
    );
    let rules = &[(GO, "(identifier) @tag")];
    let reply = Reply::parse(run_worker(request(1, source, rules)));
    assert_eq!(reply.at(source, "first"), Some(FUNCTION), "{reply:?}");
    assert_eq!(reply.at(source, "nullptr"), Some(CONSTANT), "{reply:?}");
    assert_eq!(reply.at(source, "Third"), Some(TYPE), "{reply:?}");
    assert_eq!(reply.at(source, "fourth"), Some(12), "{reply:?}");
    assert_eq!(reply.at(source, "nil"), Some(CONSTANT), "{reply:?}");
}

/// H02/H09: nested original-byte offsets, unknown HTML type, and custom capture order.
#[test]
fn nested_markdown_html_and_user_query_priorities() {
    let markdown = concat!(
        "---\r\nname: é\r\n---\r\n\r\n",
        "~~old~~ and `~~code~~`\n\n",
        "```rust\nfn local() {}\n",
    );
    let reply = Reply::parse(run_worker(request(1, markdown, &[])));
    for (token, category) in [
        ("name", 5),
        ("~~old~~", STRIKETHROUGH),
        ("`~~code~~`", CODE_DELIMITER),
        ("~~code~~", 14),
        ("fn local", 3),
    ] {
        assert_eq!(
            reply.at(markdown, token),
            Some(category),
            "{token}: {reply:?}"
        );
    }

    // Keep the cold grammar loads for front matter and Rust out of the nested
    // HTML request's deadline. A multibyte CRLF prefix still shifts byte offsets.
    let source = concat!(
        "Résumé\r\n\r\n",
        ">   ~~~HTML extra\n",
        ">   <script type=\"MODULE\">const js = 42;</script>\n",
        ">   <style type=' Text/CSS '>p { color: red; }</style>\n",
        ">   <script type=\"application/json\">{ \"n\": 11 }</script>\n",
        ">   ~~~\n",
    );
    let rules = [(
        5,
        "((number) @type (#eq? @type \"42\"))\n((number) @keyword (#eq? @keyword \"42\"))",
    )];
    let reply = Reply::parse(run_worker(request(1, source, &rules)));
    for (token, category) in [("const js", 3), ("42", 3), ("color", 5), ("{ \"n\"", 14)] {
        assert_eq!(
            reply.at(source, token),
            Some(category),
            "{token}: {reply:?}"
        );
    }
}

/// H04/H08: real aggregate allocation failure in the installed subprocess.
#[test]
#[ignore = "run in release mode; records the real helper's arena and OS RSS"]
fn oversized_projection_reaches_fixed_heap_ceiling() {
    // A cheap parse followed by a deliberately oversized glyph projection
    // forces the heap limit independently of parser speed or CPU scheduling.
    let source = " ".repeat(4 * 1024 * 1024) + "0";
    let command = if cfg!(target_os = "macos") {
        let mut command = Command::new("/usr/bin/time");
        command.args(["-l", env!("CARGO_BIN_EXE_ede")]);
        command
    } else {
        let mut command = Command::new("/usr/bin/time");
        command.args(["-v", env!("CARGO_BIN_EXE_ede")]);
        command
    };
    let output = run_command(command, request(4, &source, &[]));
    eprintln!("{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        output.status.code(),
        Some(73),
        "{:?} {:?}",
        output.status,
        output.stdout
    );
    assert_eq!(output.stdout, b"RR");
}

/// Ordinary CommonMark metadata lookalikes remain source constructs.
#[test]
fn strict_markdown_frontmatter_and_multiline_prefixes() {
    for source in [
        "--- \n# Ordinary heading\n---\n",
        "  ---\n# Ordinary heading\n---\n",
        "---\n# Ordinary heading\n",
    ] {
        let reply = Reply::parse(run_worker(request(1, source, &[])));
        assert_eq!(
            reply.at(source, "Ordinary"),
            Some(HEADING_1),
            "{source:?}: {reply:?}"
        );
    }
    let source = "+++\n*inside*\n+++\n";
    assert_eq!(
        Reply::parse(run_worker(request(1, source, &[]))).at(source, "*inside*"),
        Some(EMPHASIS)
    );
    let source = concat!(
        "> **first\n> second**\n\n",
        "> ~~~html\n> <script>const str = `first\n> rest`; let y = 2;</script>\n",
        "> <style type=\"\n> text/css \">p { color: red; }</style>\n> ~~~\n",
    );
    let reply = Reply::parse(run_worker(request(1, source, &[])));
    for (token, color) in [
        ("> second", QUOTE_MARKER),
        ("> rest", QUOTE_MARKER),
        ("rest`", 1),
        ("color", 5),
    ] {
        assert_eq!(reply.at(source, token), Some(color), "{token:?}: {reply:?}");
    }
}

/// User rules can address Markdown inline syntax and custom matches stay in their layer.
#[test]
fn markdown_inline_query_and_string_interpolations() {
    let source = "prefix *remark* and `literal`\n";
    let reply = Reply::parse(run_worker(request(
        1,
        source,
        &[(MARKDOWN_INLINE, "(emphasis) @keyword")],
    )));
    assert_eq!(reply.at(source, "*remark*"), Some(3));
    assert_eq!(reply.at(source, "`literal`"), Some(CODE_DELIMITER));
    assert_eq!(reply.at(source, "literal"), Some(14));

    for (id, source, expression, delimiter) in [
        (5, "const x = `begin ${value + 42} end`;", "value", "${"),
        (6, "const x = `begin ${value + 42} end`;", "value", "${"),
        (7, "x = f'begin {value + 42} end'\n", "value", "{"),
    ] {
        let reply = Reply::parse(run_worker(request(id, source, &[])));
        assert_eq!(reply.at(source, expression), None, "{source:?}: {reply:?}");
        assert_eq!(reply.at(source, "42"), Some(2), "{source:?}: {reply:?}");
        assert_eq!(
            reply.at(source, delimiter),
            Some(10),
            "{source:?}: {reply:?}"
        );
        assert_eq!(reply.at(source, "end"), Some(1), "{source:?}: {reply:?}");
    }
}

/// Only references defined in the current Markdown document use link colors.
#[test]
fn markdown_resolves_reference_links_and_images() {
    let source = concat!(
        "[unresolved] [other][missing] [collapsed][] ![missing-image] [*inline emphasis*] [text][un\\*resolved].\n\n",
        "[visible][straße] [same  label][] [shortcut] ![icon] ![Alt][straße] ![Inline]()\n\n",
        "> [Wrapped\n> label]\n\n",
        "[STRASSE]: /destination\n[Same label]: /destination\n[Shortcut]: /destination\n",
        "[Icon]: /destination\n[WRAPPED label]: /destination\n\n",
        "```markdown\n[Only outside][shortcut]\n\n[here][inside]\n\n[inside]: /destination\n```\n\n",
        "[Only inside][inside]\n",
    );
    let reply = Reply::parse(run_worker(request(1, source, &[])));
    for token in [
        "[unresolved]",
        "[other][missing]",
        "[collapsed][]",
        "![missing-image]",
        "[*inline emphasis*]",
        "[text][un",
        "Only outside",
        "Only inside",
    ] {
        assert_eq!(reply.at(source, token), None, "{token:?}: {reply:?}");
    }
    for token in [
        "visible",
        "same  label",
        "shortcut",
        "icon",
        "Alt",
        "Inline",
        "Wrapped",
        "here",
    ] {
        assert_eq!(reply.at(source, token), Some(LINK), "{token:?}: {reply:?}");
    }
    assert_eq!(reply.at(source, "*inline emphasis*"), Some(EMPHASIS));
    assert_eq!(reply.at(source, "\\*resolved"), Some(1));
    assert_eq!(reply.at(source, "> label"), Some(QUOTE_MARKER));
}

/// Adjacent labels associate with their matching definitions regardless of grammar grouping.
#[test]
fn markdown_resolves_adjacent_references_left_to_right() {
    for punctuation in ["", "."] {
        for (definitions, styles) in [
            ("[bar]: /u\n[baz]: /u\n", [Some(LINK); 3]),
            ("[foo]: /u\n[baz]: /u\n", [None, Some(LINK), Some(LINK)]),
            ("[bar]: /u\n", [Some(LINK), Some(LINK), None]),
        ] {
            let source = format!("[foo][bar][baz]{punctuation}\n\n{definitions}");
            let reply = Reply::parse(run_worker(request(1, &source, &[])));
            for (token, expected) in ["foo", "bar", "baz"].into_iter().zip(styles) {
                assert_eq!(reply.at(&source, token), expected, "{source:?}: {reply:?}");
            }
        }
    }
    let source = "[label][next](/u)\n\n[label]: /u\n";
    let reply = Reply::parse(run_worker(request(1, source, &[])));
    assert_eq!(reply.at(source, "label"), None);
    assert_eq!(reply.at(source, "next"), Some(LINK));

    for source in [
        "[foo][bar](literal)\n\n[bar]: /ref\n",
        "![foo][bar](literal)\n\n[bar]: /ref\n",
        "[neutral][foo][bar](literal)\n\n[bar]: /ref\n",
    ] {
        let reply = Reply::parse(run_worker(request(1, source, &[])));
        assert_eq!(reply.at(source, "foo"), Some(LINK), "{source:?}: {reply:?}");
        assert_eq!(reply.at(source, "(literal"), None, "{source:?}: {reply:?}");
        assert_eq!(reply.at(source, "literal"), None, "{source:?}: {reply:?}");
    }
}

/// An unfinished literal HTML comment keeps its comment color and quote margin.
#[test]
fn markdown_highlights_unclosed_html_comment() {
    let source = "> <!-- unfinished\n> comment text\n";
    let reply = Reply::parse(run_worker(request(1, source, &[])));
    assert_eq!(reply.at(source, "<!-- unfinished"), Some(0));
    assert_eq!(reply.at(source, "comment text"), Some(0));
    assert_eq!(reply.at(source, "> comment"), Some(QUOTE_MARKER));
}

/// A closed raw HTML comment cannot take the colors of following HTML or prose.
#[test]
fn markdown_closed_html_comment_does_not_color_following_text() {
    let source = "> <!-- end --> <kbd class=\"key\">Word</kbd> plain\n";
    let reply = Reply::parse(run_worker(request(1, source, &[])));
    assert_eq!(reply.at(source, "<!-- end"), Some(0));
    assert_eq!(reply.at(source, "kbd"), Some(12));
    assert_eq!(reply.at(source, "class"), Some(13));
    assert_eq!(reply.at(source, "Word"), None);
    assert_eq!(reply.at(source, "plain"), None);
}

/// Recover raw HTML when the Markdown grammar fails to recognize the block inside a list.
#[test]
fn markdown_highlights_raw_html_inside_a_list() {
    for source in [
        "1. <div\n   class='foo'>\n   text\n   </div>\n\n   rest\n",
        "1. <div data='>x'\n   class='foo'>\n   text\n   </div>\n\n   rest\n",
        "> 1. <div\n>    class='foo'>\n>    text\n>    </div>\n>\n>    - rest\n",
        "1. <div class='foo'>text</div>\n\n   rest\n",
        "1. <div class='foo'>\n   text\n   </div>\n\n   rest\n",
    ] {
        let reply = Reply::parse(run_worker(request(1, source, &[])));
        for (token, style) in [
            ("<div", Some(10)),
            ("div", Some(12)),
            ("class", Some(13)),
            ("foo", Some(1)),
            ("text", None),
            ("rest", None),
        ] {
            assert_eq!(reply.at(source, token), style, "{source:?}: {reply:?}");
        }
    }
}

/// A Markdown grammar behaves the same when its fenced offsets have quote-prefix gaps.
#[test]
fn quoted_markdown_fence_has_logical_frontmatter() {
    let source = "> ~~~markdown\n> ---\n> title: nested\n> ---\n> # Done\n> ~~~\n";
    let reply = Reply::parse(run_worker(request(1, source, &[])));
    assert_eq!(reply.at(source, "title"), Some(5));
    assert_eq!(reply.at(source, "> title"), Some(QUOTE_MARKER));
    assert_eq!(reply.at(source, "Done"), Some(HEADING_1));
}

/// Recovery still highlights unambiguous properties, values and punctuation around invalid text.
#[test]
fn incomplete_json_and_css_keep_distinct_styles() {
    let json = r#"{"key":42,"broken": ]"#;
    let reply = Reply::parse(run_worker(request(4, json, &[])));
    for (token, category) in [("{", 10), ("\"key\"", 5), (":", 10), ("42", 2), (",", 10)] {
        assert_eq!(
            reply.at(json, token),
            Some(category),
            "{token:?}: {reply:?}"
        );
    }
    let css = "p { display: grid; color: red; }\n.broken {";
    let reply = Reply::parse(run_worker(request(12, css, &[])));
    for (token, category) in [("display", 5), ("grid", 8), ("red", 8)] {
        assert_eq!(reply.at(css, token), Some(category), "{token:?}: {reply:?}");
    }
}

/// Configured fence aliases reach the worker: a custom alias highlights its
/// fence as the target language in any letter case, an alias to plain
/// text keeps neutral a word that would otherwise select a language, the
/// reserved `text` fence stays neutral, and an unknown fence word is not
/// highlighted.
#[test]
fn configured_fence_aliases_select_the_fence_language() {
    const RUST: u8 = 8;
    let source = concat!(
        "```rs-example\nfn first() {}\n```\n\n",
        "```RS-Example\nfn second() {}\n```\n\n",
        "```rs\nfn third() {}\n```\n\n",
        "```text\nfn fourth() {}\n```\n\n",
        "```unknown-word\nfn fifth() {}\n```\n",
    );
    // `rs` would select Rust by its extension; the plain alias overrides it.
    let aliases = &[("rs-example", RUST), ("rs", 0)];
    let reply = Reply::parse(run_worker(request_with_aliases(1, source, aliases, &[])));
    let keyword = |token: &str| {
        let at = source.find(token).unwrap() - 3;
        reply.ranges.iter().any(|&(start, end, category)| {
            start as usize <= at && at < end as usize && category == KEYWORD
        })
    };
    assert!(keyword("first"), "{reply:?}");
    assert!(keyword("second"), "{reply:?}");
    assert!(!keyword("third"), "{reply:?}");
    assert!(!keyword("fourth"), "{reply:?}");
    assert!(!keyword("fifth"), "{reply:?}");
    // Without the aliases the first fence is an unknown word, and `rs`
    // selects Rust.
    let reply = Reply::parse(run_worker(request(1, source, &[])));
    let keyword = |token: &str| {
        let at = source.find(token).unwrap() - 3;
        reply.ranges.iter().any(|&(start, end, category)| {
            start as usize <= at && at < end as usize && category == KEYWORD
        })
    };
    assert!(!keyword("first"), "{reply:?}");
    assert!(keyword("third"), "{reply:?}");
}
