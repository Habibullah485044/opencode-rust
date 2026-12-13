//! Post-edit check: right after each `write` and `edit`, the file just
//! changed is checked, and a problem goes back to the model in that same
//! tool result. A broken file is caught at the step that broke it, not ten
//! steps later (the project's own check, `agent.verify_command` /
//! `agent.auto_verify`, runs only when the run ends).
//!
//! Fast and local only. Nothing of the project runs:
//! - JSON and TOML are parsed here. JSON with comments and trailing commas
//!   (tsconfig.json, VS Code settings) passes.
//! - Python: `ast.parse` in an isolated interpreter (`python -I`, so a
//!   project file named `ast.py` cannot stand in for the standard library).
//! - `.js` / `.mjs` / `.cjs`: `node --check`, which parses and runs nothing.
//! - Rust, TypeScript, JSX, Go, the C family, CSS: bracket balance
//!   ([`brackets`]). That is a heuristic, so after an `edit` it speaks only
//!   when the edit's new text changes the balance its old text had.
//!
//! A checker that is missing, slow or confused says nothing. Silence means
//! "no problem found", not "the file is correct".

use serde_json::Value;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub mod brackets;

/// Bigger files are not checked (generated or data files).
const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Longest wait for `python` or `node`.
const TOOL_TIMEOUT: Duration = Duration::from_secs(5);

/// The problem in the file a successful `write` or `edit` just changed,
/// as a note for the model, or `None`.
pub fn after_write(workspace: &Path, tool: &str, input: &Value) -> Option<String> {
    if tool != "write" && tool != "edit" {
        return None;
    }
    let rel = input.get("path").and_then(Value::as_str)?;
    let abs = crate::tools::confine_path(workspace, rel).ok()?;
    let meta = std::fs::metadata(&abs).ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let text = std::fs::read_to_string(&abs).ok()?;
    let ext = abs.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let problem = match ext.as_str() {
        "json" => json_problem(&text),
        "toml" => toml_problem(&text),
        "py" | "pyw" => python_problem(&abs).flatten(),
        e => {
            let fam = brackets::family(e)?;
            let by_node = if matches!(e, "js" | "mjs" | "cjs") { node_problem(&abs) } else { None };
            match by_node {
                Some(found) => found,
                None => bracket_problem(&text, fam, tool, input),
            }
        }
    }?;
    Some(format!("check: {rel} {problem}. Fix this before going on."))
}

/// Brackets that do not pair up. After an `edit`, only when the edit's new
/// text opens or closes a different number of brackets than its old text:
/// a file the scanner misreads stays quiet unless the edit touched the balance.
fn bracket_problem(text: &str, fam: brackets::Family, tool: &str, input: &Value) -> Option<String> {
    if tool == "edit" {
        let mut delta = [0i64; 3];
        for (old, new) in edit_pairs(input) {
            let (a, b) = (brackets::net(old, fam), brackets::net(new, fam));
            for ((d, a), b) in delta.iter_mut().zip(a).zip(b) {
                *d += b - a;
            }
        }
        if delta == [0; 3] {
            return None;
        }
    }
    let p = brackets::check(text, fam)?;
    Some(format!("line {}: {}", p.line, p.text))
}

/// The (old, new) texts of an `edit` call: its `edits` list, or the single
/// `old_str` / `new_str`.
fn edit_pairs(input: &Value) -> Vec<(&str, &str)> {
    fn pair(v: &Value) -> Option<(&str, &str)> {
        Some((v.get("old_str")?.as_str()?, v.get("new_str")?.as_str()?))
    }
    match input.get("edits").and_then(Value::as_array).filter(|a| !a.is_empty()) {
        Some(list) => list.iter().filter_map(pair).collect(),
        None => pair(input).into_iter().collect(),
    }
}

fn json_problem(text: &str) -> Option<String> {
    let e = serde_json::from_str::<Value>(text).err()?;
    // tsconfig.json, .vscode/settings.json…: comments and trailing commas are fine there.
    if serde_json::from_str::<Value>(&strip_jsonc(text)).is_ok() {
        return None;
    }
    Some(format!("line {}: not valid JSON: {e}", e.line()))
}

/// JSON with comments made plain: comments are dropped (their newlines
/// kept), then commas with only space before a closing `}` or `]`.
fn strip_jsonc(text: &str) -> String {
    let c: Vec<char> = text.chars().collect();
    let mut plain = String::with_capacity(text.len());
    let (mut i, mut in_str) = (0, false);
    while i < c.len() {
        let (ch, next) = (c[i], c.get(i + 1).copied());
        if in_str {
            plain.push(ch);
            if ch == '\\' {
                plain.extend(next);
                i += 2;
                continue;
            }
            in_str = ch != '"';
            i += 1;
        } else if ch == '/' && next == Some('/') {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
        } else if ch == '/' && next == Some('*') {
            i += 2;
            while i < c.len() && !(c[i] == '*' && c.get(i + 1) == Some(&'/')) {
                if c[i] == '\n' {
                    plain.push('\n');
                }
                i += 1;
            }
            i += 2;
        } else {
            in_str = ch == '"';
            plain.push(ch);
            i += 1;
        }
    }
    let c: Vec<char> = plain.chars().collect();
    let mut out = String::with_capacity(plain.len());
    let (mut i, mut in_str) = (0, false);
    while i < c.len() {
        let ch = c[i];
        if in_str {
            out.push(ch);
            if ch == '\\' {
                out.extend(c.get(i + 1));
                i += 2;
                continue;
            }
            in_str = ch != '"';
        } else if ch == ',' && matches!(c[i + 1..].iter().copied().find(|x| !x.is_whitespace()), Some('}' | ']')) {
            // A trailing comma: dropped.
        } else {
            in_str = ch == '"';
            out.push(ch);
        }
        i += 1;
    }
    out
}

fn toml_problem(text: &str) -> Option<String> {
    let e = toml::from_str::<toml::Table>(text).err()?;
    let msg = e.message().trim().replace('\n', " ");
    Some(match e.span() {
        Some(span) => {
            let upto = span.start.min(text.len());
            let line = text.as_bytes()[..upto].iter().filter(|&&b| b == b'\n').count() + 1;
            format!("line {line}: not valid TOML: {msg}")
        }
        None => format!("not valid TOML: {msg}"),
    })
}

/// The script `python -I -c` runs: parse the file named by `argv[1]`,
/// print a marker line. Any other output (a store stub, an old Python)
/// means "could not check".
const PY_CHECK: &str = "import ast, sys\n\
try:\n    ast.parse(open(sys.argv[1], 'rb').read(), sys.argv[1])\n    print('HABI-OK')\n\
except SyntaxError as e:\n    print('HABI-ERR', e.lineno or 0, str(e.msg).replace('\\n', ' '))\n";

/// `None` = no Python to ask; `Some(None)` = it parses; `Some(Some(problem))`.
fn python_problem(abs: &Path) -> Option<Option<String>> {
    let interpreters: &[&str] = if cfg!(windows) { &["python", "python3"] } else { &["python3", "python"] };
    let path = plain_path(abs);
    for exe in interpreters {
        let Some((stdout, _, _)) = run(exe, &["-I", "-c", PY_CHECK, &path], abs.parent()) else { continue };
        let Some(line) = stdout.lines().map(str::trim).find(|l| l.starts_with("HABI-")) else { continue };
        if line == "HABI-OK" {
            return Some(None);
        }
        let rest = line.strip_prefix("HABI-ERR ")?;
        let (num, msg) = rest.split_once(' ').unwrap_or((rest, ""));
        return Some(Some(format!("line {num}: Python syntax error: {}", msg.trim())));
    }
    None
}

/// `node --check`: `None` = no Node to ask (or it failed for another
/// reason); `Some(None)` = it parses; `Some(Some(problem))`.
fn node_problem(abs: &Path) -> Option<Option<String>> {
    let path = plain_path(abs);
    let (_, stderr, code) = run("node", &["--check", &path], abs.parent())?;
    if code == Some(0) {
        return Some(None);
    }
    let msg = stderr.lines().find(|l| l.contains("SyntaxError"))?.trim().to_string();
    // The first line names the place: `C:\…\app.js:12`.
    let line =
        stderr.lines().next().and_then(|l| l.trim().rsplit_once(':')).and_then(|(_, n)| n.trim().parse::<usize>().ok());
    Some(Some(match line {
        Some(n) => format!("line {n}: {msg}"),
        None => msg,
    }))
}

/// A path the way a command line expects it (no `\\?\` prefix).
fn plain_path(p: &Path) -> String {
    let s = p.to_string_lossy();
    s.strip_prefix(r"\\?\").map(str::to_string).unwrap_or_else(|| s.into_owned())
}

/// Run a checker in `dir` (the checked file's folder): (stdout, stderr,
/// exit code). `None` when it cannot start or takes longer than
/// [`TOOL_TIMEOUT`] (then it is killed).
fn run(exe: &str, args: &[&str], dir: Option<&Path>) -> Option<(String, String, Option<i32>)> {
    let mut cmd = Command::new(exe);
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    cmd.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashing up in the desktop app
    }
    let mut child = cmd.spawn().ok()?;
    let pipe = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(mut r) = r {
                let _ = r.read_to_string(&mut s);
            }
            s
        })
    };
    let out = pipe(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let err = pipe(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() < TOOL_TIMEOUT => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    Some((out.join().unwrap_or_default(), err.join().unwrap_or_default(), status.code()))
}

#[cfg(test)]
mod tests {
    use super::brackets::{check, family, net, Family};
    use super::*;
    use serde_json::json;

    fn ws(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let p = std::env::temp_dir().join(format!("ocrs-editcheck-{tag}-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn line_of(src: &str, fam: Family) -> Option<usize> {
        check(src, fam).map(|p| p.line)
    }

    #[test]
    fn rust_strings_chars_lifetimes_and_comments_do_not_count() {
        let src = r####"
/* outer /* nested { */ still a comment ( */
fn f<'a>(x: &'a str) -> char {
    let _ = "a { string ( with \" quote";
    let _ = r#"raw { "string" ("#;
    let _ = br##"bytes ( "# [ "##;
    let _ = b'{';
    let _ = '\\';
    let _ = '\'';
    let _ = '\u{1F600}';
    'outer: loop { break 'outer; }
    // a line comment {
    '}'
}
"####;
        assert_eq!(check(src, Family::Rust), None);
        assert_eq!(
            line_of("fn f() {\n    if x {\n        y();\n}\n", Family::Rust),
            Some(1),
            "the unclosed `{{` of fn"
        );
        assert_eq!(line_of("fn f() {\n    g(1, 2];\n}\n", Family::Rust), Some(2));
        assert_eq!(line_of("fn f() {}\n}\n", Family::Rust), Some(2), "a `}}` with nothing open");
    }

    #[test]
    fn javascript_regexes_templates_and_jsx() {
        let src = r#"
const re = /[{(]/g, other = x.replace(/\}/, '}');
const ratio = a / b / (c);
const t = `outer ${items.map((i) => `${i + 1}) {`).join(", ")} done {`;
function Card({ name }) {
  return (
    <div className="card">
      {items.map((i) => <li key={i}>{i}</li>)}
      <br/>
      <Foo a={1} />
    </div>
  );
}
"#;
        assert_eq!(check(src, Family::Js), None);
        assert_eq!(line_of("function f() {\n  if (x) {\n    y();\n}\n", Family::Js), Some(1));
    }

    #[test]
    fn c_family_go_and_css() {
        let java =
            "class A {\n  String s = \"\"\"\n    a text block { (\n    \"\"\";\n  char c = '{';\n  int n = 1'000;\n}\n";
        assert_eq!(check(java, Family::CLike), None);
        let cs = "class A { string p = @\"C:\\dir\\ \"\"{\"\" \nmore\"; }";
        assert_eq!(check(cs, Family::CLike), None);
        let go = "func f() {\n\ts := `raw { ( C:\\`\n\tr := '{'\n}\n";
        assert_eq!(check(go, Family::Go), None);
        let css = "a { background: url(//cdn.example.com/x.png); }\n/* { */ b::after { content: \"}\"; }\n";
        assert_eq!(check(css, Family::Css), None);
        assert_eq!(line_of(".a { color: red;\n.b { color: blue; }\n", Family::Css), Some(1));
        assert_eq!(family("tsx"), Some(Family::Js));
        assert_eq!(family("py"), None);
    }

    #[test]
    fn net_counts_what_a_snippet_opens() {
        assert_eq!(net("if x { y(", Family::Rust), [1, 0, 1]);
        assert_eq!(net("\"{\" }", Family::Rust), [0, 0, -1]);
    }

    #[test]
    fn json_and_jsonc() {
        assert_eq!(json_problem("{\"a\": [1, 2]}"), None);
        let jsonc = "{\n  // compiler options\n  \"compilerOptions\": { \"strict\": true, /* why */ },\n  \"x\": \"http://not/a/comment\",\n}\n";
        assert_eq!(json_problem(jsonc), None, "tsconfig-style JSON passes");
        let bad = json_problem("{\n  \"a\": 1\n  \"b\": 2\n}").expect("missing comma");
        assert!(bad.starts_with("line 3: not valid JSON"), "{bad}");
    }

    #[test]
    fn toml_errors_name_the_line() {
        assert_eq!(toml_problem("[package]\nname = \"x\"\n"), None);
        let bad = toml_problem("[package]\nname = \"x\"\nversion = 1.2.3\nedition = \"2021\"\n").expect("bad number");
        assert!(bad.starts_with("line 3: not valid TOML"), "{bad}");
    }

    #[test]
    fn an_edit_is_only_flagged_when_it_changes_the_balance() {
        let dir = ws("edit");
        // The scanner misreads this file (a `'` in JSX text eats the `{` on its line)…
        std::fs::write(dir.join("a.tsx"), "function A() {\n  return <p>Don't {\n  name}</p>;\n}\n").unwrap();
        assert!(after_write(&dir, "write", &json!({ "path": "a.tsx" })).is_some(), "misread in full");
        // …but an edit that keeps its own brackets balanced says nothing.
        let edit = json!({ "path": "a.tsx", "old_str": "name", "new_str": "user.name" });
        assert_eq!(after_write(&dir, "edit", &edit), None);
        // An edit that drops a `}` is caught.
        std::fs::write(dir.join("b.rs"), "fn f() {\n    if x {\n        y();\n\n}\n").unwrap();
        let edit = json!({ "path": "b.rs", "old_str": "        y();\n    }\n", "new_str": "        y();\n\n" });
        let note = after_write(&dir, "edit", &edit).expect("dropped brace");
        assert!(note.starts_with("check: b.rs line 1: `{` opened here is never closed"), "{note}");
        // The same file after a `write` is checked in full.
        let note = after_write(&dir, "write", &json!({ "path": "b.rs", "content": "" })).expect("write");
        assert!(note.contains("line 1"), "{note}");
        // A multi-edit call sums its edits: one opens, the next closes.
        std::fs::write(dir.join("c.rs"), "fn f() {\n    g();\n}\n").unwrap();
        let edits = json!({ "path": "c.rs", "edits": [
            { "old_str": "fn f() {", "new_str": "fn f() {\n    if x {" },
            { "old_str": "    g();", "new_str": "    g();\n    }" }
        ]});
        assert_eq!(after_write(&dir, "edit", &edits), None);
        // Files it does not know, other tools and missing files: nothing.
        std::fs::write(dir.join("notes.md"), "unclosed {").unwrap();
        assert_eq!(after_write(&dir, "write", &json!({ "path": "notes.md" })), None);
        assert_eq!(after_write(&dir, "read", &json!({ "path": "b.rs" })), None);
        assert_eq!(after_write(&dir, "write", &json!({ "path": "gone.rs" })), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn json_toml_and_outside_paths_through_after_write() {
        let dir = ws("cfg");
        std::fs::write(dir.join("package.json"), "{ \"name\": \"x\", }x").unwrap();
        let note = after_write(&dir, "write", &json!({ "path": "package.json" })).expect("bad json");
        assert!(note.starts_with("check: package.json line 1: not valid JSON"), "{note}");
        std::fs::write(dir.join("Cargo.toml"), "[package]\nname = \"x\"\n").unwrap();
        assert_eq!(after_write(&dir, "edit", &json!({ "path": "Cargo.toml", "old_str": "a", "new_str": "b" })), None);
        assert_eq!(after_write(&dir, "write", &json!({ "path": "../elsewhere.json" })), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Needs Node on PATH; says so and passes when there is none.
    #[test]
    fn node_check_reports_the_line() {
        let dir = ws("node");
        std::fs::write(dir.join("ok.js"), "const a = { b: [1, 2] };\n").unwrap();
        std::fs::write(dir.join("bad.js"), "const a = 1;\nconst b = ;\n").unwrap();
        match node_problem(&dir.join("ok.js")) {
            None => eprintln!("node not found: skipped"),
            Some(found) => {
                assert_eq!(found, None);
                let bad = node_problem(&dir.join("bad.js")).flatten().expect("syntax error");
                assert!(bad.starts_with("line 2: SyntaxError"), "{bad}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Needs Python on PATH; says so and passes when there is none.
    #[test]
    fn python_check_reports_the_line_and_ignores_project_modules() {
        let dir = ws("py");
        // A planted `ast.py` next to the file (the checker runs in that
        // folder) must not be imported instead of the real one.
        std::fs::write(dir.join("ast.py"), "print('HABI-ERR 99 planted module ran')\nraise SystemExit\n").unwrap();
        std::fs::write(dir.join("ok.py"), "def f(x):\n    return x\n").unwrap();
        std::fs::write(dir.join("bad.py"), "def f(x):\n    return x\n  y = 1\n").unwrap();
        match python_problem(&dir.join("ok.py")) {
            None => eprintln!("python not found: skipped"),
            Some(found) => {
                assert_eq!(found, None);
                let bad = python_problem(&dir.join("bad.py")).flatten().expect("indentation error");
                assert!(bad.starts_with("line 3: Python syntax error"), "{bad}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
