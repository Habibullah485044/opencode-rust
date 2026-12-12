use crate::config::{PermissionsCfg, RuleCfg};
use serde::{Deserialize, Serialize};

/// Decision for a prospective tool call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Allow,
    Ask,
    Deny,
}

impl Action {
    /// "allow" | "ask" | "deny" — letter case and surrounding spaces do not
    /// matter. Anything else is `None`.
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "allow" => Some(Action::Allow),
            "ask" => Some(Action::Ask),
            "deny" => Some(Action::Deny),
            _ => None,
        }
    }

    /// The canonical config word for this action.
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Allow => "allow",
            Action::Ask => "ask",
            Action::Deny => "deny",
        }
    }
}

/// What the engine decided + which rule produced it (rule pattern becomes the
/// approval key, like OpenCode's "always allow matching pattern").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub action: Action,
    pub key: String,
}

pub struct Engine {
    defaults: Vec<(String, Action)>,
    rules: Vec<RuleCfg>,
}

/// Sort key for default entries: (exact name?, number of literal characters).
fn default_specificity(pattern: &str) -> (bool, usize) {
    let literal = pattern.chars().filter(|c| *c != '*' && *c != '?').count();
    (literal == pattern.chars().count(), literal)
}

impl Engine {
    pub fn new(cfg: &PermissionsCfg) -> Self {
        // An unknown action word never drops a default or a rule silently:
        // it becomes "ask". (`Config::load` already rejects such configs.)
        let mut defaults: Vec<(String, Action)> = cfg
            .defaults
            .iter()
            .map(|(tool, action)| (tool.clone(), Action::parse(action).unwrap_or(Action::Ask)))
            .collect();
        // `cfg.defaults` is a HashMap, whose order changes from run to run.
        // Sort so the most specific entry is found first: exact tool names,
        // then patterns with more literal characters, then by name.
        defaults.sort_by(|(a, _), (b, _)| default_specificity(b).cmp(&default_specificity(a)).then_with(|| a.cmp(b)));
        let rules = cfg
            .rules
            .iter()
            .map(|r| RuleCfg {
                tool: r.tool.clone(),
                pattern: r.pattern.clone(),
                action: Action::parse(&r.action).unwrap_or(Action::Ask).as_str().to_string(),
            })
            .collect();
        Self { defaults, rules }
    }

    /// Evaluate for (tool, detail) where detail is the command for bash,
    /// the (workspace-relative) path for file tools, the url for webfetch.
    /// `remembered` = "always allow" approvals from the DB.
    ///
    /// For `bash`, a chained command (`a && b | c`) is split into its parts
    /// and every part must pass: a denied part denies the whole command, a
    /// part that is not allowed makes it ask. Syntax the splitter cannot
    /// follow, and output redirected into a file, also ask unless the user
    /// approved this exact command before.
    pub fn evaluate(&self, tool: &str, detail: &str, remembered: impl Fn(&str, &str) -> bool) -> Decision {
        if tool != "bash" {
            return self.evaluate_single(tool, detail, &remembered);
        }
        let ask_whole = Decision { action: Action::Ask, key: format!("{tool}:{detail}") };
        let allow_whole = Decision { action: Action::Allow, key: format!("{tool}:{detail}") };
        let Some(parts) = split_command(detail, Shell::current()) else {
            // We cannot see every command inside: a deny rule on the whole
            // line still wins; otherwise ask (an exact earlier approval allows).
            let whole = self.evaluate_single(tool, detail, &remembered);
            if whole.action == Action::Deny {
                return whole;
            }
            return if remembered(tool, detail) { allow_whole } else { ask_whole };
        };
        if parts.len() <= 1 {
            let d = self.evaluate_single(tool, detail, &remembered);
            let writes = parts.first().is_some_and(|p| p.writes_file);
            if d.action == Action::Allow && writes && !remembered(tool, detail) {
                return ask_whole;
            }
            return d;
        }
        let mut all_allowed = true;
        for p in &parts {
            let d = self.evaluate_single(tool, &p.text, &remembered);
            match d.action {
                Action::Deny => return d,
                Action::Allow if !p.writes_file => {}
                _ => all_allowed = false,
            }
        }
        if all_allowed || remembered(tool, detail) {
            allow_whole
        } else {
            ask_whole
        }
    }

    /// One detail against the rules, then the defaults (the old `evaluate`).
    fn evaluate_single(&self, tool: &str, detail: &str, remembered: impl Fn(&str, &str) -> bool) -> Decision {
        // 1. Ordered rules; first match wins.
        // Windows file paths ignore letter case, so file rules do too (S-04).
        let fold_case = cfg!(windows) && is_path_tool(tool);
        for rule in &self.rules {
            if glob_match(&rule.tool, tool) && detail_matches(&rule.pattern, detail, fold_case) {
                if let Some(a) = Action::parse(&rule.action) {
                    // A rule that says "ask" can be pre-satisfied by a remembered approval.
                    let action =
                        if a == Action::Ask && remembered(&rule.tool, &rule.pattern) { Action::Allow } else { a };
                    // `git *` is meant for git, not for `git -c core.pager=sh…`:
                    // a wildcard allow does not cover arguments that run code.
                    // Only an approval of this exact command does.
                    if action == Action::Allow
                        && tool == "bash"
                        && rule.pattern.contains(['*', '?'])
                        && runs_code(detail)
                        && !remembered(tool, detail)
                    {
                        return Decision { action: Action::Ask, key: format!("{tool}:{detail}") };
                    }
                    return Decision { action, key: format!("{}:{}", rule.tool, rule.pattern) };
                }
            }
        }
        // 2. Defaults per tool.
        let mut default =
            self.defaults.iter().find(|(t, _)| glob_match(t, tool)).map(|(_, a)| *a).unwrap_or(Action::Ask); // unknown tool → ask, never silently allow
                                                                                                             // A web read is allowed by default, but not one that SENDS data out
                                                                                                             // in its URL: an injected prompt could leak a secret that way.
                                                                                                             // An explicit rule (step 1) still decides for itself.
        if default == Action::Allow && carries_data(tool, detail) {
            default = Action::Ask;
        }
        // 3. A remembered session approval downgrades ask → allow.
        let action = if default == Action::Ask && remembered(tool, detail) { Action::Allow } else { default };
        Decision { action, key: format!("{tool}:{detail}") }
    }

    /// The rules that hide files from `grep` and `glob` (`tool`), which
    /// search a whole folder under one approval: a file whose first
    /// matching `read` (or `tool`) rule is `deny` is skipped, so
    /// `grep . .` cannot show what `read secrets/*` denies.
    pub fn read_filter(&self, tool: &str) -> ReadFilter {
        ReadFilter {
            rules: self
                .rules
                .iter()
                .filter(|r| glob_match(&r.tool, "read") || glob_match(&r.tool, tool))
                .map(|r| (r.pattern.clone(), Action::parse(&r.action).unwrap_or(Action::Ask)))
                .collect(),
            fold_case: cfg!(windows),
        }
    }
}

/// Does this `webfetch` / `browser_navigate` call carry data to another
/// machine in its URL — a query string or a user:password part, to a host
/// that is not this computer? (Data hidden in a URL path is not caught; a
/// per-domain rule is the way to lock web access down fully.)
fn carries_data(tool: &str, detail: &str) -> bool {
    if !matches!(tool, "webfetch" | "browser_navigate") {
        return false;
    }
    let detail = detail.trim();
    let url = reqwest::Url::parse(detail)
        .ok()
        .filter(|u| u.has_host())
        .or_else(|| reqwest::Url::parse(&format!("https://{detail}")).ok());
    let Some(url) = url.filter(|u| matches!(u.scheme(), "http" | "https")) else { return false };
    let host = url.host_str().unwrap_or("").trim_start_matches('[').trim_end_matches(']');
    let local = match host.parse::<std::net::IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => {
            let d = host.trim_end_matches('.').to_ascii_lowercase();
            d.is_empty() || d == "localhost" || d.ends_with(".localhost")
        }
    };
    !local && (url.query().is_some_and(|q| !q.is_empty()) || !url.username().is_empty() || url.password().is_some())
}

/// See [`Engine::read_filter`]. The default hides nothing.
#[derive(Debug, Clone, Default)]
pub struct ReadFilter {
    rules: Vec<(String, Action)>,
    fold_case: bool,
}

impl ReadFilter {
    /// Is `path` (a file found under `workspace`) denied for reading?
    pub fn hides(&self, workspace: &std::path::Path, path: &std::path::Path) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        // The same detail `normalize_path_detail` gives (the walk already
        // stays in the workspace and skips symlinks, so no disk lookups).
        let detail = match path.strip_prefix(workspace) {
            Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
            Err(_) => format!("{OUTSIDE_PREFIX}{}", display_abs(path)),
        };
        let detail = if self.fold_case { detail.to_lowercase() } else { detail };
        self.rules
            .iter()
            .find(|(pattern, _)| detail_matches(pattern, &detail, self.fold_case))
            .is_some_and(|(_, a)| *a == Action::Deny)
    }
}

/// Arguments that make an otherwise harmless command run other code or
/// delete files. A command with one of them is not covered by a wildcard
/// allow rule (`git *`, `find *`): it asks. A small list on purpose:
/// - git: `-c`/`--config-env` (`core.pager`, `alias.x=!sh`), `--exec-path`
///   (these three only before the subcommand),
///   `--upload-pack`/`--receive-pack`, `rebase --exec`/`-x`;
/// - find: `-exec`, `-execdir`, `-ok`, `-okdir`, `-delete`;
/// - any command: `--exec`.
pub fn runs_code(command: &str) -> bool {
    let words: Vec<&str> = command.split_whitespace().map(|w| w.trim_matches(|c| c == '\'' || c == '"')).collect();
    let first = words.first().map(|w| w.rsplit(['/', '\\']).next().unwrap_or(w)).unwrap_or("");
    let first = first.strip_suffix(".exe").unwrap_or(first);
    let flag = |w: &str, f: &str| w == f || w.starts_with(&format!("{f}="));
    // git's `-c`/`--config-env`/`--exec-path` are global options: they count
    // only before the subcommand. After it `-c` is harmless (`commit -c
    // <rev>`, `log -c`). The subcommand is the first word that is neither an
    // option nor the separate value of one (`-C sub`, `--git-dir x`).
    let git_sub = if first == "git" {
        let takes_value =
            ["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--config-env", "--super-prefix", "--attr-source"];
        let mut i = 1;
        while i < words.len() && words[i].starts_with('-') {
            i += if takes_value.contains(&words[i]) { 2 } else { 1 };
        }
        i
    } else {
        0
    };
    words.iter().enumerate().skip(1).any(|(i, w)| {
        flag(w, "--exec")
            || match first {
                "git" => {
                    (i < git_sub
                        && ((w.starts_with("-c") && !w.starts_with("--"))
                            || ["--config-env", "--exec-path"].iter().any(|f| flag(w, f))))
                        || ["--upload-pack", "--receive-pack"].iter().any(|f| flag(w, f))
                        || (*w == "-x" && words.contains(&"rebase"))
                }
                "find" => ["-exec", "-execdir", "-ok", "-okdir", "-delete"].contains(w),
                _ => false,
            }
    })
}

/// Anchored wildcard match, the one matcher for permission rules and the
/// glob tool. `*` matches any run of characters; `?` one character.
/// With `paths`, `*` and `?` stop at `/`, `**` crosses it and `**/` matches
/// any number of whole folders (also none). Dynamic programming over
/// (pattern, text) positions: no backtracking, so a hostile pattern like
/// `*a*a*a*a*b` costs pattern × text steps, not exponential time.
pub fn wildcard_match(pattern: &str, text: &str, paths: bool) -> bool {
    #[derive(Clone, Copy)]
    enum Tok {
        Lit(char),
        One,
        Star,
        AnyStar,
        Folders,
    }
    let p: Vec<char> = pattern.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            '*' => {
                let mut n = 1;
                while p.get(i + n) == Some(&'*') {
                    n += 1;
                }
                i += n;
                if !paths {
                    toks.push(Tok::AnyStar);
                } else if n == 1 {
                    toks.push(Tok::Star);
                } else if p.get(i) == Some(&'/') {
                    i += 1;
                    toks.push(Tok::Folders);
                } else {
                    toks.push(Tok::AnyStar);
                }
                continue;
            }
            '?' => toks.push(Tok::One),
            c => toks.push(Tok::Lit(c)),
        }
        i += 1;
    }
    let t: Vec<char> = text.chars().collect();
    let m = t.len();
    // `next[j]`: do the tokens after the current one match `t[j..]`?
    let mut next = vec![false; m + 1];
    next[m] = true;
    let mut cur = vec![false; m + 1];
    for tok in toks.iter().rev() {
        let sep = |j: usize| paths && t[j] == '/';
        // Folders: some `k >= j` with `t[k] == '/'` and `next[k + 1]`.
        let mut later_slash = false;
        for j in (0..=m).rev() {
            cur[j] = match *tok {
                Tok::Lit(c) => j < m && t[j] == c && next[j + 1],
                Tok::One => j < m && !sep(j) && next[j + 1],
                Tok::Star => next[j] || (j < m && !sep(j) && cur[j + 1]),
                Tok::AnyStar => next[j] || (j < m && cur[j + 1]),
                Tok::Folders => {
                    later_slash = j < m && ((t[j] == '/' && next[j + 1]) || later_slash);
                    next[j] || later_slash
                }
            };
        }
        std::mem::swap(&mut next, &mut cur);
    }
    next[0]
}

/// Permission-rule glob: `*` matches any run of chars (incl. `/` for
/// simplicity), `?` one char. Anchored full-string match; not a regex.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    wildcard_match(pattern, text, false)
}

/// The shell that runs `bash` tool commands: `sh -c` on Unix, Git Bash or
/// `cmd /C` on Windows (see `tools::shell_command`). They split command lines differently.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    Posix,
    Cmd,
}

impl Shell {
    /// The shell the `bash` tool uses on this machine (Git Bash counts as
    /// POSIX on Windows).
    pub fn current() -> Self {
        crate::tools::shell_kind()
    }
}

/// One simple command cut out of a command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandPart {
    /// The command as typed (trimmed, quotes kept).
    pub text: String,
    /// It sends output into a file (`> f`, `>> f`, `&> f`).
    pub writes_file: bool,
}

/// Words that start compound commands (loops, `if`, negation): their parts
/// cannot be judged one by one, so the whole line asks.
const POSIX_KEYWORDS: &[&str] = &[
    "if", "then", "elif", "else", "fi", "case", "esac", "for", "select", "while", "until", "do", "done", "function",
    "time", "coproc", "!",
];
const CMD_KEYWORDS: &[&str] = &["if", "for"];

/// Split a command line at the shell's control operators, ignoring
/// operators inside quotes. `None` means the line uses syntax this splitter
/// does not follow (command substitution, groups, here-documents, loops,
/// `cmd` variables, unbalanced quotes): the caller must ask.
pub fn split_command(line: &str, shell: Shell) -> Option<Vec<CommandPart>> {
    let chars: Vec<char> = line.chars().collect();
    let mut s = Splitter { shell, parts: Vec::new(), cur: String::new(), writes: false, quote: None };
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        // Each step returns how many characters after `c` it also took.
        i += 1 + match s.quote {
            Some(q) => s.quoted(q, c, next)?,
            None => s.unquoted(&chars, i, c, next)?,
        };
    }
    if s.quote.is_some() {
        return None;
    }
    s.end_part();
    if starts_compound(&s.parts, shell) {
        return None;
    }
    Some(s.parts)
}

/// The state of [`split_command`] while it walks a line.
struct Splitter {
    shell: Shell,
    parts: Vec<CommandPart>,
    /// The part being read.
    cur: String,
    /// The part being read sends output into a file.
    writes: bool,
    /// The quote character while inside quotes.
    quote: Option<char>,
}

impl Splitter {
    fn end_part(&mut self) {
        end_part(&mut self.parts, &mut self.cur, &mut self.writes);
    }

    /// `c` inside quotes `q`. `None`: syntax the splitter does not follow.
    fn quoted(&mut self, q: char, c: char, next: Option<char>) -> Option<usize> {
        self.cur.push(c);
        if c == q {
            self.quote = None;
        } else if q == '"' && self.shell == Shell::Posix {
            match c {
                '\\' => {
                    if let Some(n) = next {
                        self.cur.push(n);
                        return Some(1);
                    }
                }
                '`' => return None,
                '$' if next == Some('(') => return None,
                _ => {}
            }
        }
        Some(0)
    }

    /// `c` (at `chars[i]`) outside quotes. `None`: syntax the splitter does
    /// not follow.
    fn unquoted(&mut self, chars: &[char], i: usize, c: char, next: Option<char>) -> Option<usize> {
        let shell = self.shell;
        match (shell, c) {
            (_, '"') | (Shell::Posix, '\'') => {
                self.quote = Some(c);
                self.cur.push(c);
            }
            (Shell::Posix, '\\') | (Shell::Cmd, '^') => {
                // Escape: the next character is literal. A trailing escape
                // continues the line, which we do not follow.
                let n = next?;
                self.cur.push(c);
                self.cur.push(n);
                return Some(1);
            }
            (_, '(') | (_, ')') => return None,
            (Shell::Posix, '`') | (Shell::Posix, '{') | (Shell::Posix, '}') => return None,
            (Shell::Cmd, '%') => return None,
            (Shell::Posix, '$') if matches!(next, Some('(') | Some('\'')) => return None,
            (_, '<') if next == Some('<') => return None,
            (Shell::Posix, ';') | (_, '\n') | (_, '\r') => self.end_part(),
            (_, '&') => return Some(self.ampersand(c, next)),
            (_, '|') => return Some(self.pipe(next)),
            (_, '>') => return self.redirect(chars, i, c, next),
            _ => self.cur.push(c),
        }
        Some(0)
    }

    /// `&`: `&&`, part of a redirection, or the end of a background part.
    fn ampersand(&mut self, c: char, next: Option<char>) -> usize {
        let prev = self.cur.chars().last();
        if next == Some('&') {
            self.end_part();
            return 1;
        }
        if matches!(prev, Some('>') | Some('<')) || next == Some('>') {
            self.cur.push(c); // part of a redirection: `2>&1`, `<&3`, `&> file`
        } else {
            self.end_part(); // background, or cmd's `&`
        }
        0
    }

    /// `|`, `||` or (POSIX) `|&`.
    fn pipe(&mut self, next: Option<char>) -> usize {
        self.end_part();
        usize::from(next == Some('|') || (self.shell == Shell::Posix && next == Some('&')))
    }

    /// `>` or `>>` at `chars[i]`: marks the part as writing a file unless
    /// the output goes nowhere on disk.
    fn redirect(&mut self, chars: &[char], i: usize, c: char, next: Option<char>) -> Option<usize> {
        if self.shell == Shell::Posix && next == Some('|') {
            return None; // `>|` (force overwrite) is rare: ask
        }
        self.cur.push(c);
        let mut took = 0;
        if next == Some('>') {
            self.cur.push('>');
            took = 1;
        }
        if !redirect_is_harmless(chars, i + took + 1, self.shell) {
            self.writes = true;
        }
        Some(took)
    }
}

/// Does a part start with a compound-command keyword (see `POSIX_KEYWORDS`)?
fn starts_compound(parts: &[CommandPart], shell: Shell) -> bool {
    let keywords = match shell {
        Shell::Posix => POSIX_KEYWORDS,
        Shell::Cmd => CMD_KEYWORDS,
    };
    parts.iter().any(|p| {
        let first = p.text.split_whitespace().next().unwrap_or("").to_ascii_lowercase();
        keywords.contains(&first.as_str())
    })
}

/// Finish the current part (empty parts are dropped).
fn end_part(parts: &mut Vec<CommandPart>, cur: &mut String, writes: &mut bool) {
    let text = cur.trim();
    if !text.is_empty() {
        parts.push(CommandPart { text: text.to_string(), writes_file: *writes });
    }
    cur.clear();
    *writes = false;
}

/// Called right after `>` or `>>`: true when nothing on disk is written,
/// i.e. the output goes to a descriptor (`>&2`) or to the null device.
fn redirect_is_harmless(chars: &[char], mut j: usize, shell: Shell) -> bool {
    if chars.get(j) == Some(&'&') {
        return matches!(chars.get(j + 1), Some(d) if d.is_ascii_digit() || *d == '-');
    }
    while chars.get(j).is_some_and(|c| *c == ' ' || *c == '\t') {
        j += 1;
    }
    let target: String = chars[j.min(chars.len())..]
        .iter()
        .take_while(|c| !c.is_whitespace() && !matches!(c, ';' | '&' | '|' | '<' | '>'))
        .collect();
    match shell {
        Shell::Posix => target == "/dev/null",
        Shell::Cmd => target.eq_ignore_ascii_case("nul"),
    }
}

/// Tools whose permission detail is a file path (see `tool_detail` in server.rs).
pub fn is_path_tool(tool: &str) -> bool {
    matches!(tool, "read" | "write" | "edit" | "list" | "glob" | "grep")
}

/// Rule pattern vs. detail. `fold_case` compares without letter case
/// (Windows file paths: `Secrets\a.txt` and `secrets\a.txt` are one file).
fn detail_matches(pattern: &str, detail: &str, fold_case: bool) -> bool {
    if fold_case {
        glob_match(&pattern.to_lowercase(), &detail.to_lowercase())
    } else {
        glob_match(pattern, detail)
    }
}

/// Start of a path detail that lies OUTSIDE the workspace, for example
/// `outside:/etc/hosts`. Workspace rules (`src/*`, `.env`) never match it;
/// a rule must name it on purpose (`outside:/tmp/*`).
pub const OUTSIDE_PREFIX: &str = "outside:";

/// The path detail used for rule matching and for "always allow":
/// - `.` and `..` are resolved, so `src/../.env` becomes `.env`;
/// - symlinks are followed for the part of the path that exists, so a link
///   inside the workspace that points elsewhere counts as outside;
/// - inside the workspace: relative with `/` (`src/main.rs`; `.` is the
///   workspace itself);
/// - outside the workspace: [`OUTSIDE_PREFIX`] + the absolute path;
/// - on Windows the result is lower-case (paths there ignore case).
pub fn normalize_path_detail(workspace: &std::path::Path, path: &str) -> String {
    normalize_path_detail_with(workspace, path, cfg!(windows))
}

/// [`normalize_path_detail`] with explicit case folding, so tests can check
/// the Windows behaviour on every platform.
pub fn normalize_path_detail_with(workspace: &std::path::Path, path: &str, fold_case: bool) -> String {
    // One resolver: inside the workspace the detail is the very file the
    // tool opens (`confine_path` applies `..` before following links), so
    // `link/../.env` is judged as `.env`, the file that is read.
    if let Ok(abs) = crate::tools::confine_path(workspace, path.trim()) {
        if let Ok(rel) = abs.strip_prefix(workspace) {
            let rel = rel.to_string_lossy().replace('\\', "/");
            let out = if rel.is_empty() { ".".to_string() } else { rel };
            return if fold_case { out.to_lowercase() } else { out };
        }
    }
    // Refused by the tools anyway (outside, broken link): say where it points.
    let p = std::path::Path::new(path.trim());
    let joined = if p.is_absolute() { p.to_path_buf() } else { workspace.join(p) };
    let ws = resolve_for_rules(workspace);
    let abs = resolve_for_rules(&joined);
    let out = match abs.strip_prefix(&ws) {
        Ok(rel) => {
            let rel = rel.to_string_lossy().replace('\\', "/");
            if rel.is_empty() {
                ".".to_string()
            } else {
                rel
            }
        }
        Err(_) => format!("{OUTSIDE_PREFIX}{}", display_abs(&abs)),
    };
    if fold_case {
        out.to_lowercase()
    } else {
        out
    }
}

/// Resolve a path the way the file system will: canonical when it exists;
/// otherwise `.`/`..` are removed by hand, the longest existing parent is
/// canonicalized, and the missing tail is appended as written.
fn resolve_for_rules(p: &std::path::Path) -> std::path::PathBuf {
    if let Ok(c) = std::fs::canonicalize(p) {
        return c;
    }
    let clean = lexical_normalize(p);
    let mut existing = clean.as_path();
    let mut tail: Vec<&std::ffi::OsStr> = Vec::new();
    loop {
        if let Ok(mut c) = std::fs::canonicalize(existing) {
            for part in tail.iter().rev() {
                c.push(part);
            }
            return c;
        }
        match (existing.parent(), existing.file_name()) {
            (Some(parent), Some(name)) => {
                tail.push(name);
                existing = parent;
            }
            _ => return clean,
        }
    }
}

/// Remove `.` and `..` without touching the disk. `..` never climbs above
/// the root of an absolute path.
fn lexical_normalize(p: &std::path::Path) -> std::path::PathBuf {
    use std::path::Component;
    let mut out = std::path::PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// An absolute path for display: `/` separators, no Windows `\\?\` prefix.
fn display_abs(p: &std::path::Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("//?/UNC/") {
        format!("//{rest}")
    } else if let Some(rest) = s.strip_prefix("//?/") {
        rest.to_string()
    } else {
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::PermissionsCfg;

    fn deny_all() -> impl Fn(&str, &str) -> bool {
        |_, _| false
    }

    #[test]
    fn defaults_allow_read_ask_bash() {
        let e = Engine::new(&PermissionsCfg::default());
        assert_eq!(e.evaluate("read", "src/main.rs", deny_all()).action, Action::Allow);
        assert_eq!(e.evaluate("bash", "ls -la", deny_all()).action, Action::Ask);
    }

    #[test]
    fn rule_allow_exact_command() {
        let cfg = PermissionsCfg {
            rules: vec![RuleCfg { tool: "bash".into(), pattern: "git status".into(), action: "allow".into() }],
            ..Default::default()
        };
        let e = Engine::new(&cfg);
        assert_eq!(e.evaluate("bash", "git status", deny_all()).action, Action::Allow);
        assert_eq!(e.evaluate("bash", "git push", deny_all()).action, Action::Ask);
    }

    #[test]
    fn rule_deny_wildcard() {
        let cfg = PermissionsCfg {
            rules: vec![RuleCfg { tool: "bash".into(), pattern: "rm *".into(), action: "deny".into() }],
            ..Default::default()
        };
        let e = Engine::new(&cfg);
        assert_eq!(e.evaluate("bash", "rm -rf build", deny_all()).action, Action::Deny);
    }

    #[test]
    fn remembered_ask_becomes_allow() {
        let e = Engine::new(&PermissionsCfg::default());
        let yes = |_: &str, d: &str| d == "cargo build";
        assert_eq!(e.evaluate("bash", "cargo build", yes).action, Action::Allow);
        assert_eq!(e.evaluate("bash", "cargo test", yes).action, Action::Ask);
    }

    #[test]
    fn unknown_tool_asks() {
        let e = Engine::new(&PermissionsCfg::default());
        assert_eq!(e.evaluate("nuclear_launch", "x", deny_all()).action, Action::Ask);
    }

    #[test]
    fn glob_basics() {
        assert!(glob_match("*", "anything"));
        assert!(glob_match("*.rs", "main.rs"));
        assert!(!glob_match("*.rs", "main.py"));
        assert!(glob_match("src/*.rs", "src/lib.rs"));
        assert!(glob_match("c?t", "cat"));
        assert!(!glob_match("c?t", "cart"));
    }

    fn tmp_ws(tag: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!(
            "ocrs-perm-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
        ));
        std::fs::create_dir_all(d.join("src")).unwrap();
        d
    }

    #[test]
    fn path_detail_removes_dot_segments() {
        let ws = tmp_ws("dots");
        assert_eq!(normalize_path_detail_with(&ws, "src/../.env", false), ".env");
        assert_eq!(normalize_path_detail_with(&ws, "./.env", false), ".env");
        assert_eq!(normalize_path_detail_with(&ws, "src/./new.rs", false), "src/new.rs");
        assert_eq!(normalize_path_detail_with(&ws, "", false), ".");
        let inside = ws.join("src").join("lib.rs");
        assert_eq!(normalize_path_detail_with(&ws, &inside.to_string_lossy(), false), "src/lib.rs");
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn deny_rule_sees_through_dot_segments() {
        let ws = tmp_ws("deny");
        let cfg = PermissionsCfg {
            rules: vec![RuleCfg { tool: "read".into(), pattern: ".env".into(), action: "deny".into() }],
            ..Default::default()
        };
        let e = Engine::new(&cfg);
        for raw in [".env", "./.env", "src/../.env"] {
            let d = normalize_path_detail_with(&ws, raw, false);
            assert_eq!(e.evaluate("read", &d, deny_all()).action, Action::Deny, "{raw} -> {d}");
        }
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn workspace_rules_do_not_match_outside_paths() {
        let ws = tmp_ws("outside");
        let d = normalize_path_detail_with(&ws, "../notes.txt", false);
        assert!(d.starts_with(OUTSIDE_PREFIX), "{d}");
        assert!(!d.contains(".."), "{d}");
        let cfg = PermissionsCfg {
            rules: vec![RuleCfg { tool: "write".into(), pattern: "notes.txt".into(), action: "allow".into() }],
            ..Default::default()
        };
        let e = Engine::new(&cfg);
        let inside = normalize_path_detail_with(&ws, "src/../notes.txt", false);
        assert_eq!(e.evaluate("write", &inside, deny_all()).action, Action::Allow);
        assert_eq!(e.evaluate("write", &d, deny_all()).action, Action::Ask);
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_out_of_the_workspace_counts_as_outside() {
        let ws = tmp_ws("link");
        let target = tmp_ws("link-target");
        std::os::unix::fs::symlink(&target, ws.join("link")).unwrap();
        let d = normalize_path_detail_with(&ws, "link/secret.txt", false);
        assert!(d.starts_with(OUTSIDE_PREFIX), "{d}");
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn windows_case_folding() {
        let ws = tmp_ws("case");
        assert_eq!(normalize_path_detail_with(&ws, "Src/Key.PEM", true), "src/key.pem");
        assert!(detail_matches("Src/*.pem", "src/key.pem", true));
        assert!(!detail_matches("Src/*.pem", "src/key.pem", false));
        let _ = std::fs::remove_dir_all(&ws);
    }

    /// A web read is free; a web read that sends data out in its URL asks.
    #[test]
    fn urls_that_carry_data_ask_first() {
        let e = Engine::new(&PermissionsCfg::default());
        let act = |tool: &str, url: &str| e.evaluate(tool, url, deny_all()).action;
        assert_eq!(act("webfetch", "https://docs.rs/tokio/latest/tokio/"), Action::Allow);
        assert_eq!(act("webfetch", "search: rust async book"), Action::Allow, "a search is not a URL");
        assert_eq!(act("webfetch", "https://attacker.example/?k=sk-secret"), Action::Ask);
        assert_eq!(act("webfetch", "https://me:pw@attacker.example/"), Action::Ask);
        assert_eq!(act("browser_navigate", "attacker.example/?q=1"), Action::Ask, "no scheme");
        assert_eq!(act("browser_navigate", "https://example.com/docs"), Action::Allow);
        for local in ["http://localhost:3000/?page=2", "http://127.0.0.1:8080/x?a=1", "http://[::1]:5173/?a=1"] {
            assert_eq!(act("browser_navigate", local), Action::Allow, "{local}: a dev server is this machine");
        }
        assert_eq!(act("browser_navigate", "localhost:3000/?page=2"), Action::Allow);
        // The user's exact "always allow" still counts…
        let url = "https://api.example.com/v1?id=7";
        assert_eq!(e.evaluate("webfetch", url, |t: &str, d: &str| t == "webfetch" && d == url).action, Action::Allow);
        // …and so does an explicit rule for the site.
        let cfg = PermissionsCfg {
            rules: vec![RuleCfg {
                tool: "webfetch".into(),
                pattern: "https://api.github.com/*".into(),
                action: "allow".into(),
            }],
            ..Default::default()
        };
        let e = Engine::new(&cfg);
        assert_eq!(e.evaluate("webfetch", "https://api.github.com/search?q=x", deny_all()).action, Action::Allow);
    }

    fn bash_rules(rules: &[(&str, &str)]) -> Engine {
        let cfg = PermissionsCfg {
            rules: rules
                .iter()
                .map(|(pattern, action)| RuleCfg {
                    tool: "bash".into(),
                    pattern: (*pattern).into(),
                    action: (*action).into(),
                })
                .collect(),
            ..Default::default()
        };
        Engine::new(&cfg)
    }

    fn texts(line: &str, shell: Shell) -> Option<Vec<String>> {
        split_command(line, shell).map(|v| v.into_iter().map(|p| p.text).collect())
    }

    #[test]
    fn chained_command_needs_every_part_allowed() {
        let e = bash_rules(&[("git *", "allow")]);
        assert_eq!(e.evaluate("bash", "git status", deny_all()).action, Action::Allow);
        assert_eq!(e.evaluate("bash", "git status && git log", deny_all()).action, Action::Allow);
        assert_eq!(e.evaluate("bash", "git status && rm -rf build", deny_all()).action, Action::Ask);
        assert_eq!(e.evaluate("bash", "git log | sh", deny_all()).action, Action::Ask);
    }

    #[test]
    fn any_denied_part_denies_the_whole_command() {
        let e = bash_rules(&[("git *", "allow"), ("rm *", "deny")]);
        assert_eq!(e.evaluate("bash", "git status && rm -rf build", deny_all()).action, Action::Deny);
    }

    #[test]
    fn unparseable_commands_ask() {
        let e = bash_rules(&[("*rm -rf*", "deny"), ("*", "allow")]);
        for cmd in ["echo $(whoami)", "(cd x && ls)", "for f in *; do echo $f; done", "echo \"open"] {
            assert_eq!(e.evaluate("bash", cmd, deny_all()).action, Action::Ask, "{cmd}");
        }
        assert_eq!(e.evaluate("bash", "(rm -rf x)", deny_all()).action, Action::Deny);
        // An earlier "always allow" for exactly this command still counts.
        let yes = |_: &str, d: &str| d == "echo $(whoami)";
        assert_eq!(e.evaluate("bash", "echo $(whoami)", yes).action, Action::Allow);
    }

    #[test]
    fn allowed_command_that_writes_a_file_asks() {
        let e = bash_rules(&[("git *", "allow")]);
        assert_eq!(e.evaluate("bash", "git log > notes.txt", deny_all()).action, Action::Ask);
        assert_eq!(e.evaluate("bash", "git log 2>&1", deny_all()).action, Action::Allow);
    }

    #[test]
    fn posix_split_respects_quotes_and_escapes() {
        assert_eq!(texts("a && b || c; d | e & f", Shell::Posix).unwrap(), ["a", "b", "c", "d", "e", "f"]);
        assert_eq!(texts("echo 'a && b' \"c; d\"", Shell::Posix).unwrap(), ["echo 'a && b' \"c; d\""]);
        assert_eq!(texts("echo a\\;b", Shell::Posix).unwrap(), ["echo a\\;b"]);
        assert_eq!(texts("cargo test 2>&1 | tail -5", Shell::Posix).unwrap(), ["cargo test 2>&1", "tail -5"]);
        assert!(texts("echo `id`", Shell::Posix).is_none());
        assert!(texts("echo \"$(id)\"", Shell::Posix).is_none());
        assert!(texts("cat <<EOF", Shell::Posix).is_none());
        assert!(texts("{ ls; }", Shell::Posix).is_none());
    }

    #[test]
    fn cmd_split_uses_cmd_rules() {
        // cmd has no single quotes and no `;` separator; `^` escapes.
        assert_eq!(texts("echo 'a & b'", Shell::Cmd).unwrap(), ["echo 'a", "b'"]);
        assert_eq!(texts("echo \"a & b\"", Shell::Cmd).unwrap(), ["echo \"a & b\""]);
        assert_eq!(texts("echo a ^& b", Shell::Cmd).unwrap(), ["echo a ^& b"]);
        assert_eq!(texts("dir; del x", Shell::Cmd).unwrap(), ["dir; del x"]);
        assert!(texts("echo %PATH%", Shell::Cmd).is_none());
        assert!(texts("if exist a del b", Shell::Cmd).is_none());
    }

    #[test]
    fn redirect_into_a_file_is_noticed() {
        let w = |line: &str, shell: Shell| split_command(line, shell).unwrap()[0].writes_file;
        assert!(w("git log > notes.txt", Shell::Posix));
        assert!(w("git log >> notes.txt", Shell::Posix));
        assert!(w("git log &> out.txt", Shell::Posix));
        assert!(!w("git log > /dev/null 2>&1", Shell::Posix));
        assert!(!w("git log 2>&1", Shell::Posix));
        assert!(!w("dir > NUL", Shell::Cmd));
        assert!(w("dir > out.txt", Shell::Cmd));
    }

    #[test]
    fn wildcard_default_never_beats_an_exact_name() {
        // Every new HashMap has a new order; the answer must not change.
        for _ in 0..20 {
            let mut cfg = PermissionsCfg::default();
            cfg.defaults.insert("*".into(), "allow".into());
            cfg.defaults.insert("bash".into(), "ask".into());
            let e = Engine::new(&cfg);
            assert_eq!(e.evaluate("bash", "ls", deny_all()).action, Action::Ask);
            assert_eq!(e.evaluate("some_mcp_tool", "x", deny_all()).action, Action::Allow);
        }
    }

    /// `git *` allows git, not code run through git's or find's arguments.
    #[test]
    fn wildcard_allow_does_not_cover_code_running_arguments() {
        let e = bash_rules(&[("git -c color.ui=always log", "allow"), ("git *", "allow"), ("find *", "allow")]);
        for cmd in [
            "git -c core.pager=sh log",
            "git -c alias.x=!id x",
            "git -calias.x=!id x",
            "git --config-env=core.pager=X log",
            "git fetch --upload-pack=evil origin",
            "git rebase -x 'make' main",
            "git rebase --exec=make main",
            "find . -exec rm {} ;",
            "find . -name x -delete",
            "find . -execdir sh -c id ;",
        ] {
            assert_eq!(e.evaluate("bash", cmd, deny_all()).action, Action::Ask, "{cmd}");
        }
        for cmd in [
            "git status",
            "git log --color",
            "git commit -m 'x'",
            "git -C sub log",
            "find . -name '*.rs'",
            // `-c` after the subcommand is the subcommand's own option.
            "git commit -c HEAD",
            "git log -c",
            "git -C sub log -c",
        ] {
            assert_eq!(e.evaluate("bash", cmd, deny_all()).action, Action::Allow, "{cmd}");
        }
        // An exact rule, or an exact earlier approval, still allows it.
        assert_eq!(e.evaluate("bash", "git -c color.ui=always log", deny_all()).action, Action::Allow);
        let yes = |_: &str, d: &str| d == "git -c core.pager=cat log";
        assert_eq!(e.evaluate("bash", "git -c core.pager=cat log", yes).action, Action::Allow);
    }

    /// The function itself, not through the rule engine.
    #[test]
    fn runs_code_table() {
        for (cmd, want) in [
            ("git.exe -c core.pager=sh log", true),
            ("/usr/bin/git -c core.pager=sh log", true),
            ("C:\\Git\\bin\\git.exe -c x=y log", true),
            ("git '-c' core.pager=sh log", true),
            ("git \"-c\" core.pager=sh log", true),
            ("git -C sub -c core.pager=sh log", true),
            ("git --git-dir x --exec-path=/tmp log", true),
            ("git --config-env core.pager=X log", true),
            ("make --exec=x", true),
            ("npm run --exec x", true),
            ("find . -okdir rm {} ;", true),
            ("find . -ok rm {} ;", true),
            ("git clone --upload-pack=evil url", true),
            ("git rebase -x make main", true),
            // `-c` is a git global option only before the subcommand.
            ("git commit -c HEAD", false),
            ("git log -c", false),
            ("git -C sub log -c", false),
            // Not git: this function leaves other commands' `-c` alone.
            ("bash -c id", false),
            ("sh -c 'rm -rf x'", false),
            ("python -c 'print(1)'", false),
            ("find . -name x", false),
            ("ls -x", false),
            ("", false),
        ] {
            assert_eq!(runs_code(cmd), want, "{cmd}");
        }
    }

    /// One resolver: the detail names the file the tool opens.
    /// `link/../.env` is `.env` (applied as text, like `confine_path`), not
    /// the `.env` next to where the link points.
    #[cfg(unix)]
    #[test]
    fn detail_resolves_dot_dot_before_links_like_the_tools() {
        let ws = tmp_ws("one-resolver");
        let target = tmp_ws("one-resolver-target");
        std::os::unix::fs::symlink(target.join("src"), ws.join("link")).unwrap();
        std::fs::write(ws.join(".env"), "K=1").unwrap();
        assert_eq!(normalize_path_detail_with(&ws, "link/../.env", false), ".env");
        let opened = crate::tools::confine_path(&ws, "link/../.env").unwrap();
        assert_eq!(opened, ws.join(".env"));
        let _ = std::fs::remove_dir_all(&ws);
        let _ = std::fs::remove_dir_all(&target);
    }

    #[test]
    fn read_filter_follows_rule_order() {
        let cfg = PermissionsCfg {
            rules: vec![
                RuleCfg { tool: "read".into(), pattern: "secrets/public.txt".into(), action: "allow".into() },
                RuleCfg { tool: "*".into(), pattern: "secrets/*".into(), action: "deny".into() },
                RuleCfg { tool: "bash".into(), pattern: "*".into(), action: "deny".into() },
            ],
            ..Default::default()
        };
        let f = Engine::new(&cfg).read_filter("grep");
        let ws = std::path::Path::new("/ws");
        assert!(f.hides(ws, &ws.join("secrets").join("key.pem")));
        assert!(!f.hides(ws, &ws.join("secrets").join("public.txt")));
        assert!(!f.hides(ws, &ws.join("src").join("main.rs")));
        assert!(!ReadFilter::default().hides(ws, &ws.join("secrets").join("key.pem")));
    }

    #[test]
    fn bad_rule_action_asks_instead_of_being_skipped() {
        let rule = |action: &str| PermissionsCfg {
            rules: vec![RuleCfg { tool: "read".into(), pattern: "secrets/*".into(), action: action.into() }],
            ..Default::default()
        };
        // Before this fix the bad rule was skipped and the read default
        // ("allow") won.
        let e = Engine::new(&rule("denny"));
        assert_eq!(e.evaluate("read", "secrets/key.pem", deny_all()).action, Action::Ask);
        // Letter case and spaces do not matter.
        let e = Engine::new(&rule(" Deny "));
        assert_eq!(e.evaluate("read", "secrets/key.pem", deny_all()).action, Action::Deny);
    }
}
