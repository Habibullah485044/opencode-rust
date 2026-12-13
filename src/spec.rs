//! The work spec: before a run starts, one plain model call turns the
//! user's request into what they want (goal), what they get (output) and
//! how to prove it is done (done-when checks). The worker sees it next to
//! the request, and the final check proves each item with tools before the
//! run is handed back.
//!
//! Seen live: "create an image using binary 0 and 1" became a `.txt` grid,
//! and the mission's last step reported "Checked the completed result"
//! without opening anything. A spec says "Output: a PNG image"; the final
//! check makes the model show it is one.

/// Text the app sends as a user message during a final check.
pub const FINAL_CHECK_PREFIX: &str = "[final check]";

/// Text the app sends as a user message for the design review.
pub const DESIGN_REVIEW_PREFIX: &str = "[design review]";

/// What makes a page look AI-made. Seen live: five runs on four models
/// all opened with "A little … *happiness*." on cream with a serif headline
/// and a round badge. Named, so the model can see it in its own page.
pub const AI_LOOK: &str = "- a hero headline with one word in coloured italics (\"A little crumb of *happiness*.\")\n\
- a small uppercase label above the headline (\"YOUR WORKSPACE · 00 BOARDS\")\n\
- round or rotated \"stamp\" badges (\"Baked with love\", \"Fresh today\")\n\
- cream or beige background with a serif display font as the default look\n\
- copy like \"Made with love\", \"Crafted with care\", \"Welcome to\", \"Make room for…\"\n\
- three icons in a row with a line of text each; gradient blobs; emoji as icons\n\
- a marketing hero on an app: an app opens on its working screen (the board, the inbox)";

/// The design review request: the screenshots (as `[image: path]`), the
/// brief, and the look to avoid. One round: judge, fix, look again.
pub fn design_review_request(goal: &str, design: Option<&str>, shots: &[std::path::PathBuf]) -> String {
    let pictures: Vec<String> = shots.iter().map(|p| format!("[image: {}]", p.display())).collect();
    format!(
        "{DESIGN_REVIEW_PREFIX} Here are screenshots of what you built (desktop 1440px, phone 390px).\n\
         Goal: {goal}\nDesign brief: {}\n\n\
         Look at them as the client's art director. Does it look made for this business and its \
         people, or like a template? These mark a page as AI-made; count each one you see:\n{AI_LOOK}\n\n\
         Then fix the biggest problems in the code (layout, type, colour, imagery, copy). Keep what \
         already works. After the changes, run check_page with look: true and judge again. Reply \
         with: what you changed, and one line per item above: `SEEN` or `CLEAR`.\n{}",
        design.unwrap_or("none given: choose a direction that fits this business and say it"),
        pictures.join("\n")
    )
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Spec {
    pub goal: String,
    pub output: String,
    pub done_when: Vec<String>,
    pub assuming: Vec<String>,
    /// For something people look at (a site, an app screen): who it is for,
    /// the mood, and a visual direction that fits this business.
    pub design: Option<String>,
    /// The skills that fit this task (names from the skill menu), read and
    /// followed by the worker.
    pub skills: Vec<String>,
}

/// Worth a spec call? Short chatter, slash commands and the app's own
/// messages (`[mission …]`, `[turbo …]`, `[final check]`) are not, nor are
/// greetings, questions, remarks and one-line commands: the spec call costs
/// a whole model request (74 s seen live) before any work starts. It used to
/// be "4+ words", which planned "hi bro how are you" and every question.
/// A decision model (Laya, 2026-11) scored no better than that on real
/// messages, so this stays a word rule.
pub fn needs_spec(request: &str) -> bool {
    let t = request.trim();
    if t.starts_with('/') || t.starts_with('[') {
        return false;
    }
    let words = words_of(t);
    if words.len() < 4 || wants_an_answer(t) {
        return false;
    }
    // One-line commands: do them, no plan ("delete the stray index.html").
    const ACT: &[&str] = &[
        "run", "rerun", "start", "stop", "restart", "delete", "remove", "commit", "push", "pull", "open", "close",
        "kill", "install", "clean", "deploy", "yes", "no", "cargo", "npm", "git", "show", "list",
    ];
    !(ACT.contains(&words[0].as_str()) && words.len() <= 6)
}

/// The message's words, lower case, split on anything not a letter or digit.
fn words_of(t: &str) -> Vec<String> {
    t.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

/// A verb that asks for work in the project (Roman Urdu too: "bana do", "theek karo").
const WORK: &[&str] = &[
    "build",
    "create",
    "make",
    "add",
    "fix",
    "write",
    "implement",
    "design",
    "redesign",
    "refactor",
    "change",
    "update",
    "remove",
    "translate",
    "convert",
    "migrate",
    "replace",
    "rename",
    "improve",
    "generate",
    "bana",
    "banao",
    "theek",
];

/// The message wants to be told something (a question, an explanation, an
/// opinion, a remark or a greeting), not work done. Used by the spec and by
/// the skill note (`server::skill_hint`): the decision model reads some
/// questions as tasks with confidence ("ye error kyu aa raha hai" as a fix
/// at 94%), and a plan or a "follow skill X's method" note then sent the
/// model off working on what nobody asked for.
pub fn wants_an_answer(request: &str) -> bool {
    let t = request.trim();
    let lower = t.to_lowercase();
    let words = words_of(t);
    let Some(first) = words.first().map(String::as_str) else { return false };
    let work = words.iter().any(|w| WORK.contains(&w.as_str()));
    // "can you build …?" asks for work; "can you explain …?" does not.
    if ["can you", "could you", "can u", "would you", "please"].iter().any(|p| lower.starts_with(p)) {
        return !work;
    }
    // Greetings and small talk ("oky lets have a small chat bro").
    const GREET: &[&str] =
        &["hi", "hello", "hey", "thanks", "thank", "ok", "oky", "okay", "lol", "haha", "nice", "cool"];
    if GREET.contains(&first) && !work {
        return true;
    }
    // Asking to be told something ("explain how the parser handles errors",
    // "tell me what compact does", "one question …").
    const ASKING: &[&str] = &[
        "explain",
        "tell me",
        "one question",
        "quick question",
        "i want to know",
        "i wonder",
        "any idea",
        "describe",
        "walk me through",
        "help me understand",
    ];
    if ASKING.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    // Questions and remarks ("but dahl has the biggest context window").
    const ASK: &[&str] = &[
        "what", "whats", "why", "how", "which", "who", "when", "where", "is", "are", "does", "do", "did", "should",
        "would", "will", "btw", "but", "so", "kya", "kyu", "kyun", "kaise",
    ];
    // Opens with a command ("add a toggle, ok?"): work, whatever follows.
    let command = WORK.contains(&first);
    // "do" asks only with a subject after it ("do you know", "do u have");
    // "do it" and "do the same for settings" are commands.
    let second = words.get(1).map(String::as_str).unwrap_or("");
    let asks_first = match first {
        "do" => ["you", "u", "i", "we", "they"].contains(&second),
        w => ASK.contains(&w),
    };
    // A question mark anywhere, not only at the end: "why not make it the
    // default?? or …" and "…a simple code question?? like" were planned
    // as work, and the plan then had the model build what nobody asked for.
    if asks_first || (asks_with_a_question_mark(t) && !command) {
        return true;
    }
    // A question word early: "for now how many agents can it call".
    const EARLY_ASK: &[&str] = &["what", "whats", "why", "how", "which", "kya", "kyu", "kyun", "kaise"];
    !command && words.iter().take(3).any(|w| EARLY_ASK.contains(&w.as_str()))
}

/// A `?` that asks: after a word or a space and before a space, the end, or
/// more punctuation ("why so??", "hai ?"). Pasted code and links are not
/// questions: Rust's `read(p)?;`, `Ok(x?)` and `page?id=3` do not count.
fn asks_with_a_question_mark(t: &str) -> bool {
    let chars: Vec<char> = t.chars().collect();
    chars.iter().enumerate().any(|(i, &c)| {
        let before = i.checked_sub(1).map(|j| chars[j]);
        let after = chars.get(i + 1).copied();
        c == '?'
            && before.is_some_and(|b| b.is_alphanumeric() || b.is_whitespace() || "?!\"'".contains(b))
            && after.is_none_or(|a| a.is_whitespace() || "?!\"'".contains(a))
    })
}

pub const SYSTEM: &str = "You turn a request to a coding agent into a short work spec. You never \
do the work and never ask questions: where the request is unclear, choose what the user most \
likely means and say so under ASSUMING.";

/// The request for the spec call. `context` is what the chat said last (a
/// follow-up like "why is it a txt?" needs it); `files` the project's
/// top-level names (an empty folder means: build from scratch).
pub fn prompt(request: &str, context: Option<&str>, files: &[String], skill_menu: &str) -> String {
    let mut p = String::new();
    if let Some(c) = context.filter(|c| !c.trim().is_empty()) {
        let c: String = c.chars().take(1500).collect();
        p.push_str(&format!("The agent's last reply in this chat:\n{c}\n\n"));
    }
    p.push_str(&format!(
        "Project folder: {}\n\nThe user's request:\n{request}\n\n",
        if files.is_empty() { "empty".to_string() } else { files.join(", ") }
    ));
    if !skill_menu.trim().is_empty() {
        p.push_str(&format!(
            "The agent's skills (a SKILL.md each, with the method for that kind of work):\n{skill_menu}\n\n\
             After DONE WHEN and ASSUMING, add one line: SKILLS: <1 or 2 skill names from this list \
             that fit the task, best first, comma separated, or none>\n\n"
        ));
    }
    p.push_str(
        "Reply in exactly this form:\n\
         KIND: task | question | chat\n\
         GOAL: <one sentence: what the user wants, in their words>\n\
         OUTPUT: <what they get: which files, in which format, where>\n\
         DESIGN: <only for something people look at: who it is for, the mood, and a visual \
         direction that fits this business (palette, type, layout), not a default look>\n\
         DONE WHEN:\n\
         - <a check a tool call can prove: the file exists and opens as a PNG, a command prints X, \
         check_page shows Y at phone and desktop width>\n\
         ASSUMING:\n\
         - <a choice you made where the request is unclear>\n\n\
         Rules:\n\
         - KIND question = they want an answer or an explanation, chat = small talk; then stop \
         after the KIND line.\n\
         - Read the request by its intent: an \"image\" is an image file (PNG or SVG) unless they \
         ask for text; an \"app\" or \"website\" must work, not only look right; a fix must fix the \
         cause the user saw.\n\
         - A website or page: it must look like a professional designer made it for this \
         business (a clear visual direction, real content, not a generic template), work on \
         phones and desktops, and pass check_page.\n\
         - Use the names from the request exactly. Add no features they did not ask for.\n\
         - 2 to 5 DONE WHEN items, 0 to 3 ASSUMING items, each one line.",
    );
    p
}

/// The spec in a reply, or `None` for a question, chat, or a reply that is
/// not in the form (a weak model's chatter must not become a spec).
pub fn parse(reply: &str) -> Option<Spec> {
    let mut spec = Spec::default();
    let mut kind = String::new();
    let mut list: Option<&str> = None;
    for line in reply.lines() {
        let l = line.trim().trim_start_matches(['*', '#', '`']).trim();
        let upper = l.to_ascii_uppercase();
        let value = |key: &str| l[key.len()..].trim_start_matches([':', ' ', '*']).trim().to_string();
        if upper.starts_with("KIND") {
            kind = value("KIND").to_ascii_lowercase();
            list = None;
        } else if upper.starts_with("GOAL") {
            spec.goal = value("GOAL");
            list = None;
        } else if upper.starts_with("OUTPUT") {
            spec.output = value("OUTPUT");
            list = None;
        } else if upper.starts_with("SKILLS") {
            spec.skills = value("SKILLS")
                .split(',')
                .map(|n| n.trim().trim_matches(['`', '*', '"', '.']).to_string())
                .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case("none") && !n.starts_with('<'))
                .take(2)
                .collect();
            list = None;
        } else if upper.starts_with("DESIGN") {
            spec.design = Some(value("DESIGN")).filter(|d| !d.is_empty() && !d.starts_with('<'));
            list = None;
        } else if upper.starts_with("DONE WHEN") {
            list = Some("done");
        } else if upper.starts_with("ASSUMING") {
            list = Some("assume");
        } else if let Some(item) = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")).map(str::trim) {
            match list {
                Some("done") if !item.is_empty() => spec.done_when.push(item.to_string()),
                Some("assume") if !item.is_empty() && !item.starts_with('<') => spec.assuming.push(item.to_string()),
                _ => {}
            }
        }
    }
    spec.done_when.truncate(6);
    spec.assuming.truncate(3);
    let task = kind.starts_with("task") || (kind.is_empty() && !spec.done_when.is_empty());
    (task && !spec.goal.is_empty() && !spec.done_when.is_empty()).then_some(spec)
}

/// What the user sees before the work starts.
pub fn for_user(s: &Spec) -> String {
    format!("**Spec** — {}\n{}", s.goal, details(s))
}

/// The goal written with its spec, as a mission keeps it: every step brief
/// and the coordinator see the checks, and a resumed mission still has them.
pub fn with_goal(request: &str, s: &Spec) -> String {
    format!("{}\n\n{}", request.trim(), details(s))
}

/// The spec back from [`with_goal`] text (`None` when it has none).
pub fn from_goal(text: &str) -> Option<Spec> {
    let (goal, rest) = text.split_once("\nOutput:")?;
    parse(&format!("KIND: task\nGOAL: {}\nOutput:{rest}", goal.split_whitespace().collect::<Vec<_>>().join(" ")))
}

fn details(s: &Spec) -> String {
    let mut out = format!("Output: {}\n", s.output);
    if let Some(d) = &s.design {
        out.push_str(&format!("Design: {d}\n"));
    }
    out.push_str("Done when:");
    for d in &s.done_when {
        out.push_str(&format!("\n- {d}"));
    }
    if !s.assuming.is_empty() {
        out.push_str("\nAssuming:");
        for a in &s.assuming {
            out.push_str(&format!("\n- {a}"));
        }
    }
    if !s.skills.is_empty() {
        out.push_str(&format!("\nSkills: {}", s.skills.join(", ")));
    }
    out
}

/// What the worker gets next to the request. The spec comes from a quick
/// guess at what the message asks for, made before the worker read it, so
/// the worker is told that a question is answered, not built (a question
/// taken for work used to send the model off building things nobody asked
/// for).
pub fn for_model(s: &Spec) -> String {
    format!(
        "Work spec for this request (a guess at what it asks for, made before work started):\n{}\n\n\
         If the user's message only asks a question or wants an explanation or an opinion, the guess \
         was wrong: answer it in chat, change no files, and ignore this spec.\n\nOtherwise build to \
         this spec. {}Before you finish, prove every done-when item with a tool call (open or run what \
         you made); the app checks them again after you.",
        for_user(s).replacen("**Spec** — ", "Goal: ", 1),
        if s.skills.is_empty() {
            String::new()
        } else {
            let files: Vec<String> = s.skills.iter().map(|n| format!("`.opencode/skills/{n}/SKILL.md`")).collect();
            format!("First read these skills and follow their method: {}.\n", files.join(", "))
        }
    )
}

/// The first final-check message.
pub fn check_request(s: &Spec) -> String {
    let items: Vec<String> = s.done_when.iter().enumerate().map(|(i, d)| format!("{}. {d}", i + 1)).collect();
    format!(
        "{FINAL_CHECK_PREFIX} Before this is handed back, prove each item below NOW with tool calls \
         (read or run what you made, check_page a page, list the output folder). Do not answer \
         from memory.\nGoal: {}\nOutput: {}\n{}\n\nThen reply with one line per item: \
         `PASS: <item> — <the evidence you saw>` or `FAIL: <item> — <what is wrong>`. If an item \
         fails, fix it and check it again before you reply.",
        s.goal,
        s.output,
        items.join("\n")
    )
}

/// The follow-up when the model checked but wrote no PASS/FAIL lines.
pub fn lines_request(s: &Spec) -> String {
    let items: Vec<String> = s.done_when.iter().enumerate().map(|(i, d)| format!("{}. {d}", i + 1)).collect();
    format!(
        "{FINAL_CHECK_PREFIX} Your reply had no PASS/FAIL lines. From what you just checked, reply \
         with one line per item: `PASS: <item> — <the evidence you saw>` or `FAIL: <item> — <what is \
         wrong>`. Call a tool again only for an item you did not check.\n{}",
        items.join("\n")
    )
}

/// The follow-up when items still fail, or were "passed" without a look.
pub fn retry_request(problem: &str) -> String {
    format!(
        "{FINAL_CHECK_PREFIX} Not done yet: {problem}\nFix it, prove every item again with tool \
         calls, and reply with the PASS/FAIL lines."
    )
}

/// Counts of PASS and FAIL lines, and the failing items.
pub fn verdicts(reply: &str) -> (usize, Vec<String>) {
    let mut pass = 0;
    let mut fails = Vec::new();
    for line in reply.lines() {
        let l = line
            .trim()
            .trim_start_matches(['*', '-', '`', ' '])
            .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.')
            .trim();
        let upper = l.to_ascii_uppercase();
        if upper.starts_with("PASS") {
            pass += 1;
        } else if upper.starts_with("FAIL") {
            fails.push(l[4..].trim_start_matches([':', ' ', '*']).trim().to_string());
        }
    }
    (pass, fails)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spec_reply_is_read() {
        let reply = "KIND: task\nGOAL: Draw a heart from 0s and 1s\n**OUTPUT:** `binary-image/heart.png`, a PNG\n\
                     DONE WHEN:\n- heart.png exists and is a valid PNG\n- it shows a heart\nASSUMING:\n- 16x16 pixels\n";
        let s = parse(reply).unwrap();
        assert_eq!(s.goal, "Draw a heart from 0s and 1s");
        assert!(s.output.contains("PNG"), "{}", s.output);
        assert_eq!(s.done_when.len(), 2);
        assert_eq!(s.assuming, ["16x16 pixels"]);
        assert!(for_user(&s).contains("- it shows a heart"));
        assert!(check_request(&s).starts_with(FINAL_CHECK_PREFIX));
    }

    #[test]
    fn a_design_brief_is_read_and_handed_on() {
        let reply = "KIND: task\nGOAL: A site for a bakery\nOUTPUT: index.html\n\
                     DESIGN: families nearby; warm, playful; tomato red and flour white, chunky sans\n\
                     DONE WHEN:\n- check_page passes";
        let s = parse(reply).unwrap();
        assert_eq!(
            s.design.as_deref(),
            Some("families nearby; warm, playful; tomato red and flour white, chunky sans")
        );
        assert!(for_model(&s).contains("Design: families nearby"));
        assert_eq!(parse("KIND: task\nGOAL: x\nOUTPUT: y\nDESIGN: <only for…>\nDONE WHEN:\n- z").unwrap().design, None);
        let review = design_review_request("A site", s.design.as_deref(), &["d.png".into()]);
        assert!(
            review.starts_with(DESIGN_REVIEW_PREFIX)
                && review.contains("[image: d.png]")
                && review.contains("coloured italics")
        );
    }

    #[test]
    fn a_mission_goal_keeps_its_spec() {
        let s = Spec {
            goal: "Draw a heart".into(),
            output: "heart.png".into(),
            done_when: vec!["heart.png is a PNG".into()],
            assuming: vec![],
            design: None,
            skills: vec![],
        };
        let stored = with_goal("make a heart\nfrom 0 and 1", &s);
        let back = from_goal(&stored).unwrap();
        assert_eq!(back.goal, "make a heart from 0 and 1");
        assert_eq!((back.output.as_str(), back.done_when.as_slice()), ("heart.png", s.done_when.as_slice()));
        assert_eq!(from_goal("just a goal"), None);
    }

    #[test]
    fn questions_chat_and_chatter_get_no_spec() {
        assert_eq!(parse("KIND: question"), None);
        assert_eq!(parse("KIND: chat\nGOAL: say hi"), None);
        assert_eq!(parse("Sure! I will build it now."), None);
        assert_eq!(parse("KIND: task\nGOAL: x\nDONE WHEN:\n"), None, "no checks, no spec");
    }

    #[test]
    fn only_real_requests_are_specced() {
        assert!(needs_spec("create a folder and start creating an image using binary 0 and 1"));
        assert!(!needs_spec("hi there"));
        assert!(!needs_spec("/mission build a site"));
        assert!(!needs_spec("[turbo] keep going on the todos"));
        assert!(!needs_spec("[final check] prove it"));
    }

    /// The messages of the 2026-11 Laya test (build and fix need a plan;
    /// chat, questions and one-line commands do not), plus some it never
    /// saw, so the rule is not only fitted to its own examples.
    #[test]
    fn plans_only_real_work() {
        let plan = [
            "the chats in the sidebar go invisible when i open a chat, fix it",
            "npm run build fails with TypeError: cannot read properties of undefined, fix it",
            "the login button does nothing when i click it, please fix",
            "my css is broken on mobile, the menu overlaps the logo",
            "the timer doesnt pause when i press pause",
            "sidebar theek karo, projects gayab ho jate hain",
            "it wanted to ask me questions but couldnt, fix that",
            "Build a small Pomodoro timer web page in this folder with start, pause and reset.",
            "create a landing page for my shoe store",
            "add a dark mode to the settings page",
            "make a REST API in rust with axum for todos",
            "every project needs to be removed one by one, add a way to remove many at once",
            "write tests for the payment module",
            "using the unslop skill design the front end again",
            "make it ask questions even in turbo mode",
            "i want a real time website that shows what my tool is doing, like a brain",
            "bhai mere shoes ke liye website bana do",
            "add a provider pool so it switches when one is rate limited",
            "translate the readme into urdu",
            // not in the Laya set
            "can you build a landing page for my bakery?",
            "please add a dark mode toggle to settings",
            "hey can you fix the failing build in ci",
            // 2026-11: real requests that must keep their plan under the
            // question rules below.
            "i added some feature like coding one, the model instead of writing the code n thinking , he simply \
             write the code in file, can u check it",
            "one more thing add a logout button to the header",
            "add a toggle for dark mode, ok?",
        ];
        let no_plan = [
            "Hello bro, so how are you?",
            "oky until its working lets have a small chat bro",
            "what is spec and while testing i saw it takes a lot of time, why so??",
            "why did my tool take 13 minutes to build the website when you took 3?",
            "if i sell this as a tool is it ready to be sold?",
            "which provider is best, they have different prices",
            "how does notebooklm work and gather data",
            "what does this error mean: Cannot find module 'react'",
            "but dahl has the biggest context window",
            "btw how do u do searching?? i dont think u have your own brave search api",
            "what is a vector index",
            "yaar ye error kyu aa raha hai?",
            "delete the stray index.html",
            "start the dev server",
            "open the project in vs code",
            "rerun deepseek and minimax",
            // not in the Laya set
            "could you explain how the agent loop works?",
            "how do i add dark mode to the settings page",
            "thanks a lot bro that worked",
            "run cargo test for the gui",
            // 2026-11: the user's real questions, all planned as work before
            // (a question mark mid-message, or no question word first).
            "FOR NOW HOW MANY AGENTS CAN IT CALL!!",
            "one question likeinsteas  of callin through like this /company <goal> why not make it part of \
             default system?? or we can make it when the work is heavy u knoww",
            "one more thing somwtimes the cheap model guesses wrong when i ask something it simply u know what \
             it does ask the model do this when i havent even asked a simple code question?? like",
            "explain how the parser handles errors in this project",
            "tell me what the compact module does",
        ];
        let wrong: Vec<&str> =
            plan.iter().filter(|m| !needs_spec(m)).chain(no_plan.iter().filter(|m| needs_spec(m))).copied().collect();
        assert!(wrong.is_empty(), "misjudged: {wrong:#?}");
    }

    /// The shared question test (spec and skill note). Short messages count
    /// too: the skill note has no 4-word minimum.
    #[test]
    fn questions_want_an_answer_and_requests_do_not() {
        let answer = [
            "ye error kyu aa raha hai?",
            "why?",
            "hi bro",
            "FOR NOW HOW MANY AGENTS CAN IT CALL!!",
            "explain the parser",
            "one more thing somwtimes the cheap model guesses wrong?? like",
            "could you explain how the agent loop works",
            "is this safe",
            "do you know why it fails",
            "did it work",
        ];
        let work = [
            "fix it",
            "do it",
            "do the same for the settings page",
            "add a toggle for dark mode, ok?",
            "the login button does nothing when i click it, please fix",
            "can you build a landing page for my bakery?",
            // A `?` in pasted code or a link is not a question.
            "this fails: let v = read_file(p)?; fix the error handling",
            "the page at /item?id=3 shows nothing, fix the query",
            "return Ok(x?) is wrong here, change it to map_err",
        ];
        let wrong: Vec<&str> = answer
            .iter()
            .filter(|m| !wants_an_answer(m))
            .chain(work.iter().filter(|m| wants_an_answer(m)))
            .copied()
            .collect();
        assert!(wrong.is_empty(), "misjudged: {wrong:#?}");
        assert!(!wants_an_answer(""), "nothing said, nothing asked");
        // The pasted-code request still gets its plan.
        assert!(needs_spec("this fails: let v = read_file(p)?; fix the error handling"));
    }

    #[test]
    fn verdict_lines_are_counted() {
        let reply =
            "Checked.\n1. PASS: file exists — read it\n- **FAIL**: shows a heart — it is a text grid\nPASS: menu works";
        let (pass, fails) = verdicts(reply);
        assert_eq!(pass, 2);
        assert_eq!(fails, ["shows a heart — it is a text grid"]);
        assert_eq!(verdicts("All good, everything works."), (0, vec![]));
    }

    #[test]
    fn the_prompt_carries_the_context() {
        let p = prompt(
            "why is it a txt?",
            Some("Created image.txt"),
            &["binary-image".into()],
            "- frontend-design: Distinctive interfaces",
        );
        assert!(p.contains("Created image.txt") && p.contains("binary-image") && p.contains("why is it a txt?"));
        assert!(prompt("x", None, &[], "").contains("Project folder: empty"));
        assert!(p.contains("SKILLS:") && p.contains("frontend-design: Distinctive"), "the skill menu to pick from");
        assert!(!prompt("x", None, &[], "").contains("SKILLS:"), "no skills, no question about them");
    }

    #[test]
    fn the_skills_that_fit_are_picked_and_handed_on() {
        let reply = "KIND: task\nGOAL: A bakery site\nOUTPUT: index.html\nDONE WHEN:\n- check_page passes\n\
                     ASSUMING:\n- one page\nSKILLS: `frontend-design`, build-anything, test-driven-development, extra";
        let s = parse(reply).unwrap();
        assert_eq!(s.skills, ["frontend-design", "build-anything"], "two at most: each one read rides along");
        let note = for_model(&s);
        assert!(
            note.contains("First read these skills") && note.contains(".opencode/skills/frontend-design/SKILL.md"),
            "{note}"
        );
        // A guess, with the way out for a question taken for work.
        assert!(note.contains("a guess at what it asks for"), "{note}");
        assert!(note.contains("only asks a question") && note.contains("change no files"), "{note}");
        assert!(for_user(&s).contains("Skills: frontend-design, build-anything"));
        assert!(parse("KIND: task\nGOAL: x\nOUTPUT: y\nDONE WHEN:\n- z\nSKILLS: none").unwrap().skills.is_empty());
        // A mission keeps the pick with its goal.
        let back = from_goal(&with_goal("make a site", &s)).unwrap();
        assert_eq!(back.skills, s.skills);
    }
}
