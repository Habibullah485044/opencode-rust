//! Bracket balance for code files, without a parser: comments, strings,
//! char literals, raw strings and (in JavaScript) regex literals are
//! skipped, so a `{` inside them does not count. Std only, so it can be
//! tried on its own against a whole folder of real files.
//!
//! This is a heuristic. It is right on ordinary code, but some constructs
//! fool it (an apostrophe in JSX text, a URL in SCSS without quotes), so
//! the caller only trusts it when an edit itself changed the balance.

/// How a language writes comments and strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// Nested block comments, raw strings `r#"…"#`, lifetimes `'a`.
    Rust,
    /// C, C++, Java, C#, Kotlin, Swift, Scala, Dart: `'x'` is a char,
    /// `"""…"""` and C#'s `@"…"` span lines.
    CLike,
    /// Like C, plus raw strings in backticks.
    Go,
    /// JavaScript and TypeScript (with JSX): `'…'` is a string, backtick
    /// templates span lines, `/…/` can be a regex.
    Js,
    /// CSS, SCSS, Less: only `{}` is checked, and `//` is not a comment
    /// (`url(//cdn…)`).
    Css,
}

/// The family for a file extension (lowercase, no dot).
pub fn family(ext: &str) -> Option<Family> {
    Some(match ext {
        "rs" => Family::Rust,
        "c" | "h" | "cc" | "cpp" | "cxx" | "hpp" | "hh" | "java" | "cs" | "kt" | "kts" | "swift" | "scala" | "dart" => {
            Family::CLike
        }
        "go" => Family::Go,
        "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx" => Family::Js,
        "css" | "scss" | "less" => Family::Css,
        _ => return None,
    })
}

/// The first bracket that does not pair up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// 1-based line of the bracket at fault.
    pub line: usize,
    pub text: String,
}

/// Opens minus closes for `()`, `[]` and `{}`, in that order. Used to tell
/// whether an edit's new text changes the balance its old text had.
pub fn net(src: &str, fam: Family) -> [i64; 3] {
    let mut n = [0i64; 3];
    scan(src, fam, |ch, _| match ch {
        '(' => n[0] += 1,
        ')' => n[0] -= 1,
        '[' => n[1] += 1,
        ']' => n[1] -= 1,
        '{' => n[2] += 1,
        '}' => n[2] -= 1,
        _ => {}
    });
    n
}

/// The first bracket in a whole file that does not pair up, if any.
pub fn check(src: &str, fam: Family) -> Option<Problem> {
    let mut stack: Vec<(char, usize)> = Vec::new();
    let mut problem: Option<Problem> = None;
    scan(src, fam, |ch, line| {
        if problem.is_some() {
            return;
        }
        match ch {
            '(' | '[' | '{' => stack.push((ch, line)),
            _ => {
                let want = match ch {
                    ')' => '(',
                    ']' => '[',
                    _ => '{',
                };
                match stack.pop() {
                    Some((open, _)) if open == want => {}
                    Some((open, at)) => {
                        problem =
                            Some(Problem { line, text: format!("`{ch}` here closes the `{open}` opened at line {at}") })
                    }
                    None => problem = Some(Problem { line, text: format!("`{ch}` here has nothing open to close") }),
                }
            }
        }
    });
    problem.or_else(|| {
        stack.first().map(|&(open, line)| Problem {
            line,
            text: format!(
                "`{open}` opened here is never closed (the file may be cut short, or a closing bracket was dropped)"
            ),
        })
    })
}

fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Call `f(bracket, line)` for every bracket that is code.
fn scan(src: &str, fam: Family, mut f: impl FnMut(char, usize)) {
    let c: Vec<char> = src.chars().collect();
    let n = c.len();
    let at = |i: usize| c.get(i).copied();
    let mut i = 0;
    let mut line = 1;
    // Last character that was code (not space, comment or string), and the
    // last word: a `/` after `=` or `return` starts a regex, after `x` it divides.
    let mut prev: Option<char> = None;
    let mut word = String::new();
    // JavaScript: `{` depth of code, and the depth at which each open
    // template `${` started (its `}` ends the expression, not a block).
    let mut depth: i64 = 0;
    let mut tmpl: Vec<i64> = Vec::new();

    // Skip to the end of a quoted run starting after the opening quote at
    // `i`; returns the index after the closing quote. `multiline` = a
    // newline does not end it; `escapes` = backslash escapes the next char.
    let skip_quoted = |mut i: usize, q: char, multiline: bool, escapes: bool, line: &mut usize| -> usize {
        while i < n {
            let ch = c[i];
            if ch == '\\' && escapes {
                if c.get(i + 1) == Some(&'\n') {
                    *line += 1;
                }
                i += 2;
                continue;
            }
            if ch == '\n' {
                if !multiline {
                    return i; // unterminated on this line: stop, the newline is counted by the caller
                }
                *line += 1;
            }
            if ch == q {
                return i + 1;
            }
            i += 1;
        }
        n
    };

    while i < n {
        let ch = c[i];
        let next = at(i + 1);
        if ch == '\n' {
            line += 1;
            i += 1;
            continue;
        }
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        // Line comment.
        if ch == '/' && next == Some('/') && fam != Family::Css {
            while i < n && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        // Block comment (nested in Rust).
        if ch == '/' && next == Some('*') {
            let mut depth = 1;
            i += 2;
            while i < n && depth > 0 {
                if c[i] == '\n' {
                    line += 1;
                } else if c[i] == '*' && at(i + 1) == Some('/') {
                    depth -= 1;
                    i += 1;
                } else if fam == Family::Rust && c[i] == '/' && at(i + 1) == Some('*') {
                    depth += 1;
                    i += 1;
                }
                i += 1;
            }
            continue;
        }
        // Rust raw strings: r"…", r#"…"#, br#"…"#.
        if fam == Family::Rust && ch == 'r' && !i.checked_sub(1).and_then(at).is_some_and(|p| is_ident(p) && p != 'b') {
            let mut j = i + 1;
            while at(j) == Some('#') {
                j += 1;
            }
            if at(j) == Some('"') {
                let hashes = j - i - 1;
                j += 1;
                while j < n {
                    if c[j] == '\n' {
                        line += 1;
                    }
                    if c[j] == '"' && (1..=hashes).all(|k| at(j + k) == Some('#')) {
                        j += 1 + hashes;
                        break;
                    }
                    j += 1;
                }
                i = j;
                prev = Some('"');
                word.clear();
                continue;
            }
        }
        if ch == '"' {
            // Triple-quoted text blocks (Java, Kotlin, Swift, Scala, Dart, C# 11).
            if fam == Family::CLike && next == Some('"') && at(i + 2) == Some('"') {
                let mut j = i + 3;
                while j < n && !(c[j] == '"' && at(j + 1) == Some('"') && at(j + 2) == Some('"')) {
                    if c[j] == '\n' {
                        line += 1;
                    }
                    j += 1;
                }
                i = (j + 3).min(n);
            } else if fam == Family::CLike && i > 0 && c[i - 1] == '@' {
                // C# verbatim string: no escapes, `""` is a quote, spans lines.
                let mut j = i + 1;
                while j < n {
                    if c[j] == '\n' {
                        line += 1;
                    }
                    if c[j] == '"' {
                        if at(j + 1) == Some('"') {
                            j += 2;
                            continue;
                        }
                        j += 1;
                        break;
                    }
                    j += 1;
                }
                i = j;
            } else {
                let multiline = matches!(fam, Family::Rust | Family::Css);
                i = skip_quoted(i + 1, '"', multiline, true, &mut line);
            }
            prev = Some('"');
            word.clear();
            continue;
        }
        if ch == '\'' {
            match fam {
                Family::Js | Family::Css => {
                    i = skip_quoted(i + 1, '\'', fam == Family::Css, true, &mut line);
                }
                Family::Rust => {
                    // A char literal ('x', '\n', '\u{1F600}', '\'') or a lifetime/label ('a).
                    if next == Some('\\') {
                        let mut j = i + 1;
                        let end = (i + 14).min(n);
                        while j < end && c[j] != '\'' && c[j] != '\n' {
                            j += if c[j] == '\\' { 2 } else { 1 };
                        }
                        i = if at(j) == Some('\'') { j + 1 } else { i + 1 };
                    } else if at(i + 2) == Some('\'') {
                        i += 3;
                    } else {
                        i += 1; // lifetime
                    }
                }
                Family::CLike | Family::Go => {
                    // A char literal closes within a few characters on the
                    // same line; otherwise it is not one (C++ 1'000'000).
                    let mut j = i + 1;
                    let end = (i + 12).min(n);
                    while j < end && c[j] != '\'' && c[j] != '\n' {
                        j += if c[j] == '\\' { 2 } else { 1 };
                    }
                    i = if at(j) == Some('\'') { j + 1 } else { i + 1 };
                }
            }
            prev = Some('"');
            word.clear();
            continue;
        }
        if ch == '`' && fam == Family::Go {
            i = skip_quoted(i + 1, '`', true, false, &mut line);
            prev = Some('"');
            word.clear();
            continue;
        }
        // JavaScript template: text up to the closing backtick or a `${`,
        // whose code runs to its matching `}` and may hold templates itself.
        let in_expr_end = ch == '}' && fam == Family::Js && tmpl.last() == Some(&depth);
        if (ch == '`' && fam == Family::Js) || in_expr_end {
            if in_expr_end {
                tmpl.pop();
            }
            let mut j = i + 1;
            loop {
                match at(j) {
                    None => break,
                    Some('\\') => j += 2,
                    Some('\n') => {
                        line += 1;
                        j += 1;
                    }
                    Some('`') => {
                        j += 1;
                        break;
                    }
                    Some('$') if at(j + 1) == Some('{') => {
                        tmpl.push(depth);
                        j += 2;
                        break;
                    }
                    Some(_) => j += 1,
                }
            }
            i = j;
            prev = Some('"');
            word.clear();
            continue;
        }
        // JavaScript regex literal: a `/` where a value is expected.
        if ch == '/' && fam == Family::Js {
            const AFTER: &str = "(,=:[!&|?{};+-*%~^";
            const WORDS: [&str; 12] = [
                "return",
                "typeof",
                "case",
                "do",
                "else",
                "in",
                "of",
                "void",
                "yield",
                "await",
                "delete",
                "instanceof",
            ];
            let regex_here = match prev {
                None => true,
                Some(p) if AFTER.contains(p) => true,
                Some(p) if is_ident(p) => WORDS.contains(&word.as_str()),
                _ => false,
            };
            if regex_here {
                let mut j = i + 1;
                let mut class = false;
                while j < n && c[j] != '\n' {
                    match c[j] {
                        '\\' => j += 1,
                        '[' => class = true,
                        ']' => class = false,
                        '/' if !class => break,
                        _ => {}
                    }
                    j += 1;
                }
                if at(j) == Some('/') {
                    i = j + 1;
                    prev = Some('"');
                    word.clear();
                    continue;
                }
                // No closing `/` on the line: it was a division after all.
            }
        }
        match ch {
            '(' | ')' | '[' | ']' if fam != Family::Css => f(ch, line),
            '{' | '}' => {
                depth += if ch == '{' { 1 } else { -1 };
                f(ch, line)
            }
            _ => {}
        }
        if is_ident(ch) {
            if !prev.is_some_and(is_ident) {
                word.clear();
            }
            word.push(ch);
        } else {
            word.clear();
        }
        prev = Some(ch);
        i += 1;
    }
}
