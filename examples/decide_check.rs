//! Scores the decision model on labelled messages, next to the word rule.
//!
//! `cargo run --example decide_check [messages.json] [model] [--show]`
//!
//! `--show` prints every message with its kind and skill, not only misses.
//! The skills offered are the app's own (`skills::load_skills` of this folder).
//! The file is a list of `{ "text": ..., "want": "build|fix|run|question|chat" }`
//! (default `bench/decide_messages.json`). The key comes from the config the
//! app uses (`[decision] api_key`, `$OPENROUTER_API_KEY`).

use opencode_rust::config::Config;
use opencode_rust::decide;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let show = std::env::args().any(|a| a == "--show");
    let args: Vec<String> = std::env::args().filter(|a| !a.starts_with("--")).collect();
    let path = args.get(1).map_or("bench/decide_messages.json", String::as_str);
    let rows: Vec<serde_json::Value> = serde_json::from_str(&std::fs::read_to_string(path)?)?;
    let cfg = Config::load(std::path::Path::new("."))?;
    let mut dcfg = cfg.decision.clone();
    if let Some(m) = args.get(2) {
        dcfg.model = m.clone();
        dcfg.fallback_models.clear();
    }
    dcfg.timeout_ms = dcfg.timeout_ms.max(10_000);
    let key = dcfg.key(&cfg.provider).ok_or_else(|| anyhow::anyhow!("no decision key: set [decision] api_key"))?;
    let skills: Vec<(String, String)> = opencode_rust::skills::load_skills(std::path::Path::new("."))
        .into_iter()
        .filter(|s| !opencode_rust::skills::NOT_AUTO_PICKED.contains(&s.name.as_str()))
        .map(|s| (s.name, s.description))
        .collect();
    println!("{} skills offered", skills.len());
    let (mut kind_ok, mut spec_ok, mut words_ok, mut both_ok, mut n, mut cost) = (0, 0, 0, 0, 0, 0.0);
    // Company mode on its own: rows with "size": "large" want it, no other row does.
    let (mut company_ok, mut company_missed, mut company_wrong) = (0, Vec::new(), Vec::new());
    let mut times = Vec::new();
    for r in &rows {
        let (text, want) = (r["text"].as_str().unwrap_or(""), r["want"].as_str().unwrap_or(""));
        // A spec is wanted for build and fix work (the notebook's PLAN set).
        let want_spec = matches!(want, "build" | "fix");
        let t0 = std::time::Instant::now();
        let d = match decide::decide(&dcfg, &key, text, None, &skills).await {
            Ok(d) => d,
            Err(e) => {
                println!("ERROR {e:#} | {text}");
                continue;
            }
        };
        times.push(t0.elapsed().as_millis());
        n += 1;
        cost += d.cost.unwrap_or(0.0);
        let words = opencode_rust::spec::needs_spec(text);
        let want_company = r["size"].as_str() == Some("large");
        let company = d.company_worthy(text);
        company_ok += (company == want_company) as u32;
        if want_company && !company {
            company_missed.push(text.to_string());
        }
        if company && !want_company {
            company_wrong.push(text.to_string());
        }
        kind_ok += (d.kind.name() == want) as u32;
        spec_ok += (d.needs_spec() == want_spec) as u32;
        words_ok += (words == want_spec) as u32;
        // What the app does: a spec only when both want one.
        both_ok += ((words && d.needs_spec()) == want_spec) as u32;
        if show || d.kind.name() != want || d.needs_spec() != want_spec || company != want_company {
            // The kind's probability: what `decide::KIND_MIN` is tuned on.
            let p = d.kind_p.map_or("  -".to_string(), |p| format!("{:3.0}%", p * 100.0));
            // The size and its probability: what `decide::SIZE_MIN` is tuned on.
            let size = d.size.map_or("-".to_string(), |s| s.name().to_string());
            let sp = d.size_p.map_or("  -".to_string(), |p| format!("{:3.0}%", p * 100.0));
            println!(
                "want {want:8} got {:8} {p} size={size:6} {sp} company={company} output={:?} spec={} words={} skill={:?} | {text}",
                d.kind.name(),
                d.output,
                d.needs_spec(),
                words,
                d.skill
            );
        }
    }
    times.sort();
    let pct = |x: u32| if n == 0 { 0.0 } else { 100.0 * x as f64 / n as f64 };
    println!("\nmodel {} on {n} messages", dcfg.model);
    println!("kind (5 choices):        {kind_ok}/{n} = {:.0}%", pct(kind_ok));
    println!("spec or not (decision):  {spec_ok}/{n} = {:.0}%", pct(spec_ok));
    println!("spec or not (word rule): {words_ok}/{n} = {:.0}%", pct(words_ok));
    println!("spec or not (both, app): {both_ok}/{n} = {:.0}%", pct(both_ok));
    println!("company or not:          {company_ok}/{n} = {:.0}%", pct(company_ok));
    for m in &company_missed {
        println!("  large, but no company: {m}");
    }
    for m in &company_wrong {
        println!("  company, but not large: {m}");
    }
    if !times.is_empty() {
        println!("time per message: median {} ms, slowest {} ms", times[times.len() / 2], times[times.len() - 1]);
    }
    println!("cost: ${cost:.6} in total");
    Ok(())
}
