//! The Office view: every agent of a chat drawn as a character in a cut-open
//! office building (company mode Phase 2, docs/company-mode.md). The page
//! draws it (`src/gui.html`, `renderOffice`); this module decides what each
//! agent is in it, so that logic is tested without a window.
//!
//! Company agents are named `<department>-director` / `<department>-worker`
//! (`crate::company`); any other agent (a plain `spawn`, `/team`) is staff
//! without a department.

/// The departments, in the order their offices stand on the middle floor.
pub const DEPARTMENTS: [&str; 5] = ["product", "research", "engineering", "design", "qa"];

/// An agent's place in the office: its department (`None` = staff of a plain
/// run) and whether it is a director (middle floor) or works on the ground
/// floor.
#[derive(Debug, PartialEq, Eq)]
pub struct Place {
    pub dept: Option<&'static str>,
    pub director: bool,
}

/// Where an agent named `name` sits.
pub fn place_of(name: &str) -> Place {
    let split = name.rsplit_once('-');
    let dept = split.and_then(|(d, _)| DEPARTMENTS.iter().copied().find(|x| *x == d));
    match (dept, split.map(|(_, role)| role)) {
        (Some(d), Some("director")) => Place { dept: Some(d), director: true },
        (Some(d), Some("worker")) => Place { dept: Some(d), director: false },
        _ => Place { dept: None, director: false },
    }
}

/// The name tag on a worker's desk: the files of its work order, else the
/// order's title, else nothing. Reads the two lines `company::worker_task`
/// writes ("Your work order: …", "Your files (…): a, b").
pub fn desk_label(task: &str) -> Option<String> {
    let files = task
        .lines()
        .find_map(|l| l.trim().strip_prefix("Your files (change only these; other workers own the rest):"))
        .map(|f| f.split(',').map(str::trim).filter(|x| !x.is_empty()).collect::<Vec<_>>().join(", "))
        .filter(|f| !f.is_empty());
    // "… department. Your work order: <title>" sits on one line.
    let title = || {
        task.lines()
            .find_map(|l| l.split_once("Your work order:").map(|(_, t)| t.trim().to_string()))
            .filter(|t| !t.is_empty())
    };
    files.or_else(title)
}

/// New (F-office-ui): the one line an agent's card shows under its name: a
/// worker's work order title, else the company's task (a director's task
/// starts "The company's task:" on a line of its own, so its first line said
/// nothing), else the task's first line. Clipped to `HEADLINE_MAX` chars so
/// a pasted essay doesn't ride along in every repaint.
pub fn headline(task: &str) -> Option<String> {
    let order = task.lines().find_map(|l| l.split_once("Your work order:").map(|(_, t)| t.trim()));
    let goal = || {
        let rest = task.trim_start().strip_prefix("The company's task:")?;
        rest.lines().map(str::trim).find(|l| !l.is_empty())
    };
    let first = || task.lines().map(str::trim).find(|l| !l.is_empty());
    let line = order.filter(|t| !t.is_empty()).or_else(goal).or_else(first)?;
    Some(if line.chars().count() > HEADLINE_MAX {
        line.chars().take(HEADLINE_MAX - 1).collect::<String>() + "\u{2026}"
    } else {
        line.to_string()
    })
}

/// The longest headline sent to the page; the card shows two lines of it.
pub const HEADLINE_MAX: usize = 160;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn company_agents_get_their_department_and_others_do_not() {
        assert_eq!(place_of("engineering-director"), Place { dept: Some("engineering"), director: true });
        assert_eq!(place_of("qa-director"), Place { dept: Some("qa"), director: true });
        assert_eq!(place_of("design-worker"), Place { dept: Some("design"), director: false });
        // A plain spawn, a role file and an unknown department are staff.
        for name in ["worker", "explore", "review", "project-security", "sales-director", "director", ""] {
            assert_eq!(place_of(name), Place { dept: None, director: false }, "{name}");
        }
    }

    #[test]
    fn the_desk_shows_the_files_else_the_order_title() {
        let task = "The company's task: build a shop\n\nYou work for the engineering department. Your work order: \
                    Checkout API\n\nwrite it\n\nYour files (change only these; other workers own the rest): \
                    server/pay.js,  server/cart.js\n\nDone when: tests pass";
        assert_eq!(desk_label(task).as_deref(), Some("server/pay.js, server/cart.js"));
        let no_files =
            "The company's task: x\n\nYou work for the design department. Your work order: Shop page\n\ndo it";
        assert_eq!(desk_label(no_files).as_deref(), Some("Shop page"));
        assert_eq!(desk_label("Find where the parser handles errors"), None, "a plain spawn's task");
    }

    #[test]
    fn the_card_headline_is_the_order_else_the_goal_else_the_first_line() {
        let worker = "The company's task: build a shop\n\nYou work for the design department. Your work order: \
                      Shop page\n\ndo it";
        assert_eq!(headline(worker).as_deref(), Some("Shop page"));
        // A director's task puts the goal under a header line of its own.
        let director = "The company's task:\n\nbuild a shop with a cart\n\n## Your answer\n\nWrite the orders";
        assert_eq!(headline(director).as_deref(), Some("build a shop with a cart"));
        let plain = "\n  Find where the parser handles errors\nmore";
        assert_eq!(headline(plain).as_deref(), Some("Find where the parser handles errors"));
        assert_eq!(headline("  \n "), None);
        let long = headline(&"x".repeat(500)).unwrap();
        assert_eq!(long.chars().count(), HEADLINE_MAX, "clipped with an ellipsis");
        assert!(long.ends_with('\u{2026}'));
    }
}
