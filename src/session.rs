use crate::config::state_dir;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub fn dir() -> PathBuf {
    state_dir().join("sessions")
}

pub fn stamp() -> String {
    crate::platform::stamp()
}

/// A fresh session path; a suffix keeps paths unique when several are made in one second.
pub fn new_path() -> PathBuf {
    let _ = std::fs::create_dir_all(dir());
    let base = stamp();
    let mut p = dir().join(format!("{base}.jsonl"));
    let mut i = 2;
    while p.exists() {
        p = dir().join(format!("{base}-{i}.jsonl"));
        i += 1;
    }
    let _ = std::fs::write(&p, "");
    p
}

/// Rewritten whole each turn: compaction edits earlier messages.
pub fn save(path: &Path, messages: &[Value]) {
    let mut s = String::new();
    for m in messages {
        s.push_str(&m.to_string());
        s.push('\n');
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, s).is_ok() {
        let _ = std::fs::rename(&tmp, path);
    }
}

/// Add one message to the end of the transcript (a whole save follows at turn end).
pub fn append(path: &Path, msg: &Value) {
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new().append(true).open(path) {
        let _ = writeln!(f, "{msg}");
    }
}

/// Replies streaming right now, per transcript: what a kill would otherwise lose.
static PARTIAL: std::sync::Mutex<Vec<(PathBuf, String)>> = std::sync::Mutex::new(Vec::new());

pub fn partial_add(path: &Path, text: &str) {
    let mut p = PARTIAL.lock().unwrap_or_else(|e| e.into_inner());
    match p.iter_mut().find(|(q, _)| q == path) {
        Some((_, s)) => s.push_str(text),
        None => p.push((path.to_path_buf(), text.to_string())),
    }
}

/// The reply finished (or failed): the transcript gets it the normal way.
pub fn partial_clear(path: &Path) {
    PARTIAL.lock().unwrap_or_else(|e| e.into_inner()).retain(|(q, _)| q != path);
}

/// On a kill: every reply still streaming goes to the end of its transcript, marked cut off.
pub fn save_partials() {
    let p = std::mem::take(&mut *PARTIAL.lock().unwrap_or_else(|e| e.into_inner()));
    for (path, text) in p.into_iter().filter(|(_, t)| !t.trim().is_empty()) {
        append(&path, &serde_json::json!({"role": "assistant", "content": format!("{text}\n\n[cut off: qh was closed mid-reply]")}));
    }
}

pub fn load(path: &Path) -> Vec<Value> {
    std::fs::read_to_string(path).unwrap_or_default().lines()
        .filter_map(|l| serde_json::from_str(l).ok()).collect()
}

fn sorted() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir()).into_iter().flatten().flatten()
        .map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "jsonl"))
        .filter(|p| std::fs::metadata(p).is_ok_and(|m| m.len() > 0)).collect(); // empty = reserved, never used
    v.sort();
    v
}

pub fn latest() -> Option<PathBuf> {
    sorted().pop()
}

pub fn list(n: usize) -> String {
    let all = sorted();
    let rows: Vec<String> = all[all.len().saturating_sub(n)..].iter().map(|p| {
        let msgs = load(p);
        let first = msgs.iter().find(|m| m["role"] == "user").and_then(|m| m["content"].as_str()).unwrap_or("");
        let first: String = first.chars().take(60).collect();
        format!("{}  {:>3} msgs  {}", p.file_stem().unwrap_or_default().to_string_lossy(), msgs.len(), first)
    }).collect();
    if rows.is_empty() { "none".into() } else { rows.join("\n") }
}

/// Sessions begun in this folder, newest first: the system prompt names the folder.
fn project(dir: &Path, cwd: &Path) -> Vec<(PathBuf, Vec<Value>)> {
    let tag = format!("working in {}.", cwd.display());
    let mut v: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl")).collect();
    v.sort();
    v.into_iter().rev().filter_map(|p| {
        let msgs = load(&p);
        msgs.iter().find(|m| m["role"] == "system")?["content"].as_str()?.contains(&tag).then_some((p, msgs))
    }).collect()
}

fn text(m: &Value) -> String {
    match &m["content"] {
        Value::String(s) => s.clone(),
        Value::Array(a) => a.iter().filter_map(|p| p["text"].as_str()).collect::<Vec<_>>().join(" "),
        _ => String::new(),
    }
}

fn cut(s: &str, n: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > n { format!("{}…", s.chars().take(n).collect::<String>()) } else { s }
}

/// A short title for a session (named by the model), kept beside its transcript.
pub fn set_title(session: &Path, title: &str) {
    if !title.trim().is_empty() { let _ = std::fs::write(session.with_extension("title"), title.trim()); }
}

fn title_of(session: &Path) -> Option<String> {
    std::fs::read_to_string(session.with_extension("title")).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty())
}

/// This folder's sessions with no short title yet and a long first request: (path, that request).
pub fn untitled(cwd: &Path, n: usize) -> Vec<(PathBuf, String)> {
    for_project(cwd, n).into_iter().filter_map(|x| {
        let p = PathBuf::from(x["path"].as_str()?);
        if title_of(&p).is_some() || x["title"].as_str()?.chars().count() <= 40 { return None }
        let first = load(&p).into_iter().filter(|m| m["role"] == "user").map(|m| text(&m))
            .find(|t| !t.trim_start().starts_with('/'))?;
        Some((p, first))
    }).collect()
}

fn id(p: &Path) -> String {
    p.file_stem().unwrap_or_default().to_string_lossy().into()
}

/// This folder's saved sessions for a sidebar, newest first: id, title (the first request),
/// message count, last change (unix seconds), path.
pub fn for_project(cwd: &Path, n: usize) -> Vec<Value> {
    // the sidebar asks after every turn: only files that changed since last time are read again
    type Seen = (std::time::SystemTime, bool, String, usize); // modified, in this folder, title, messages
    static SEEN: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, Seen>>> = std::sync::Mutex::new(None);
    let tag = format!("working in {}.", cwd.display());
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir()).into_iter().flatten().flatten().map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "jsonl")).collect();
    files.sort();
    let mut g = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let seen = g.get_or_insert_with(Default::default);
    let mut out = vec![];
    for p in files.into_iter().rev() {
        let Ok(meta) = std::fs::metadata(&p) else { continue };
        let modified = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        let fresh = seen.get(&p).is_some_and(|s| s.0 == modified);
        if !fresh {
            let msgs = load(&p);
            let here = msgs.iter().find(|m| m["role"] == "system").and_then(|m| m["content"].as_str()).is_some_and(|c| c.contains(&tag));
            // the title is the first real request, not a /command typed before the app ran them
            let users: Vec<String> = msgs.iter().filter(|m| m["role"] == "user").map(text).collect();
            let first = users.iter().find(|t| !t.trim_start().starts_with('/')).or(users.first()).cloned().unwrap_or_default();
            let title = if users.is_empty() { String::new() } else { cut(&first, 70) };
            seen.insert(p.clone(), (modified, here, title, msgs.len()));
        }
        let (_, here, title, count) = &seen[&p];
        if !*here || title.is_empty() { continue }
        let title = &title_of(&p).unwrap_or_else(|| title.clone());
        let when = modified.duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        out.push(serde_json::json!({"id": id(&p), "title": title, "messages": count, "when": when, "path": p}));
        if out.len() >= n { break }
    }
    out
}

#[derive(Debug, PartialEq, Eq, Clone)]
enum Term {
    Phrase(String), // lowercased literal substring
    Word(String),   // stemmed token
}

/// Lightweight English suffix stemmer (no external crates); only strips when stem length >= 3.
fn stem(w: &str) -> String {
    let mut s = w.to_lowercase();
    let drop_double = |s: &mut String| {
        let b = s.as_bytes();
        if s.chars().count() > 3 && b.len() >= 2 && b[b.len() - 1] == b[b.len() - 2]
            && matches!(b[b.len() - 1], b'b' | b'd' | b'g' | b'm' | b'n' | b'p' | b'r' | b't') {
            s.pop();
        }
    };
    if let Some(r) = s.strip_suffix("ies").filter(|r| r.chars().count() >= 2) {
        s = format!("{r}y");
    } else if let Some(r) = s.strip_suffix("es").filter(|r| r.chars().count() >= 3 && !r.ends_with('e')) {
        s = r.into();
    } else if let Some(r) = s.strip_suffix('s').filter(|r| r.chars().count() >= 3 && !r.ends_with(['s', 'u', 'i'])) {
        s = r.into();
    }
    if let Some(r) = s.strip_suffix("ied").filter(|r| r.chars().count() >= 2) {
        s = format!("{r}y");
    } else if let Some(r) = s.strip_suffix("ing").or_else(|| s.strip_suffix("ed")).filter(|r| r.chars().count() >= 3) {
        s = r.into();
        drop_double(&mut s);
    } else if let Some(r) = ["tion", "ment", "ly"].into_iter().find_map(|x| s.strip_suffix(x)).filter(|r| r.chars().count() >= 3) {
        s = r.into();
    } else if let Some(r) = s.strip_suffix("est").or_else(|| s.strip_suffix("er")).filter(|r| r.chars().count() >= 3) {
        s = r.into();
        drop_double(&mut s);
    }
    if let Some(r) = s.strip_suffix('e').filter(|r| r.chars().count() >= 3 && !r.ends_with('e')) {
        s = r.into();
    }
    s
}

fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(stem).collect()
}

/// Split on uppercase `OR` or `|`, parsing `"quoted phrases"` and whitespace-separated AND terms.
fn parse_query(q: &str) -> Vec<Vec<Term>> {
    let mut branches: Vec<Vec<Term>> = vec![vec![]];
    let mut chars = q.chars().peekable();
    while let Some(&c) = chars.peek() {
        if c.is_whitespace() {
            chars.next();
        } else if c == '|' {
            chars.next();
            if !branches.last().unwrap().is_empty() { branches.push(vec![]); }
        } else if c == '"' {
            chars.next();
            let mut phrase = String::new();
            for ch in chars.by_ref() {
                if ch == '"' { break; }
                phrase.push(ch);
            }
            let p = phrase.trim().to_lowercase();
            if !p.is_empty() {
                let b = branches.last_mut().unwrap();
                let t = Term::Phrase(p);
                if !b.contains(&t) { b.push(t); }
            }
        } else {
            let mut word = String::new();
            while let Some(&ch) = chars.peek() {
                if ch.is_whitespace() || ch == '|' || ch == '"' { break; }
                word.push(ch);
                chars.next();
            }
            if word == "OR" {
                if !branches.last().unwrap().is_empty() { branches.push(vec![]); }
            } else {
                let b = branches.last_mut().unwrap();
                for tok in tokens(&word) {
                    let t = Term::Word(tok);
                    if !b.contains(&t) { b.push(t); }
                }
            }
        }
    }
    branches.retain(|b| !b.is_empty());
    branches
}

fn term_count(term: &Term, lower: &str, toks: &[String]) -> usize {
    match term {
        Term::Word(w) => toks.iter().filter(|t| *t == w).count(),
        Term::Phrase(p) => lower.matches(p.as_str()).count(),
    }
}

/// Earliest character offset of any matching term in `raw`, for snippet centering.
fn first_hit_char(raw: &str, lower: &str, terms: &[Term], ids: &[usize]) -> usize {
    let mut best: Option<usize> = None;
    for &ti in ids {
        let pos = match &terms[ti] {
            Term::Phrase(p) => lower.find(p.as_str()).map(|bi| lower[..bi].chars().count()),
            Term::Word(w) => {
                let mut tok_start: Option<usize> = None;
                let mut tok_str = String::new();
                let mut found = None;
                for (ci, ch) in raw.chars().enumerate() {
                    if ch.is_alphanumeric() {
                        if tok_start.is_none() { tok_start = Some(ci); }
                        tok_str.push(ch);
                    } else if let Some(st) = tok_start.take() {
                        if stem(&tok_str) == *w { found = Some(st); break; }
                        tok_str.clear();
                    }
                }
                if found.is_none() {
                    if let Some(st) = tok_start {
                        if stem(&tok_str) == *w { found = Some(st); }
                    }
                }
                found
            }
        };
        if let Some(p) = pos {
            best = Some(best.map_or(p, |b| b.min(p)));
        }
    }
    best.unwrap_or(0)
}

struct DocMsg<'a> {
    role: &'a str,
    raw: String,
    lower: String,
    toks: Vec<String>,
    first_user: bool,
}

fn search_sessions(all: &[(PathBuf, Vec<Value>)], q: &str) -> String {
    let branches = parse_query(q);
    if branches.is_empty() {
        return format!("no matches for {q:?}");
    }
    let mut terms: Vec<Term> = vec![];
    let mut branch_ids: Vec<Vec<usize>> = Vec::with_capacity(branches.len());
    for b in branches {
        let mut ids = Vec::with_capacity(b.len());
        for t in b {
            let ti = match terms.iter().position(|x| x == &t) {
                Some(i) => i,
                None => { terms.push(t); terms.len() - 1 }
            };
            ids.push(ti);
        }
        branch_ids.push(ids);
    }
    let mut df = vec![0usize; terms.len()];
    let docs: Vec<(usize, &Path, Option<String>, String, Vec<String>, Vec<DocMsg<'_>>, Vec<usize>)> =
        all.iter().enumerate().map(|(idx, (p, msgs))| {
            let title = title_of(p);
            let title_lower = title.as_deref().unwrap_or("").to_lowercase();
            let title_toks = tokens(title.as_deref().unwrap_or(""));
            let mut seen_user = false;
            let mut dmsgs = vec![];
            for m in msgs {
                let role = m["role"].as_str().unwrap_or("");
                if !matches!(role, "user" | "assistant") { continue; }
                let raw = text(m);
                if raw.trim().is_empty() { continue; }
                let first_user = role == "user" && !seen_user;
                if role == "user" { seen_user = true; }
                let lower = raw.to_lowercase();
                let toks = tokens(&raw);
                dmsgs.push(DocMsg { role, raw, lower, toks, first_user });
            }
            let mut tf = vec![0usize; terms.len()];
            for (ti, t) in terms.iter().enumerate() {
                let c = term_count(t, &title_lower, &title_toks)
                    + dmsgs.iter().map(|m| term_count(t, &m.lower, &m.toks)).sum::<usize>();
                tf[ti] = c;
                if c > 0 { df[ti] += 1; }
            }
            (idx, p.as_path(), title, title_lower, title_toks, dmsgs, tf)
        }).collect();

    let n_docs = all.len().max(1) as f64;
    let idf: Vec<f64> = df.iter().map(|&d| (1.0 + n_docs / d.max(1) as f64).ln()).collect();

    let mut scored: Vec<(f64, String)> = vec![];
    for (idx, p, title, title_lower, title_toks, dmsgs, tf) in &docs {
        let matching: Vec<&Vec<usize>> = branch_ids.iter()
            .filter(|b| b.iter().all(|&ti| tf[ti] > 0))
            .collect();
        if matching.is_empty() { continue; }
        let mut matched: Vec<usize> = vec![];
        for b in &matching {
            for &ti in *b {
                if !matched.contains(&ti) { matched.push(ti); }
            }
        }
        let mut score: f64 = matched.iter().map(|&ti| idf[ti] * (1.0 + (tf[ti] as f64).ln())).sum();
        let same_msg = matching.iter().any(|b| {
            b.iter().all(|&ti| term_count(&terms[ti], title_lower, title_toks) > 0)
                || dmsgs.iter().any(|m| b.iter().all(|&ti| term_count(&terms[ti], &m.lower, &m.toks) > 0))
        });
        if same_msg { score += 2.0; }
        let hits_head = matched.iter().any(|&ti| {
            term_count(&terms[ti], title_lower, title_toks) > 0
                || dmsgs.iter().any(|m| m.first_user && term_count(&terms[ti], &m.lower, &m.toks) > 0)
        });
        if hits_head { score += 1.5; }
        // tiny recency tie-breaker (`all` is newest first)
        score += 0.001 * (all.len() - *idx) as f64 / n_docs;

        let mut best_msg: Option<(&DocMsg<'_>, usize, f64)> = None;
        for m in dmsgs {
            let mut distinct = 0usize;
            let mut mscore = 0.0f64;
            for &ti in &matched {
                let c = term_count(&terms[ti], &m.lower, &m.toks);
                if c > 0 {
                    distinct += 1;
                    mscore += idf[ti] * (1.0 + (c as f64).ln());
                }
            }
            if distinct == 0 { continue; }
            let better = match best_msg {
                None => true,
                Some((_, bd, bs)) => distinct > bd || (distinct == bd && mscore > bs),
            };
            if better { best_msg = Some((m, distinct, mscore)); }
        }
        let line = match (best_msg, title) {
            (Some((m, _, _)), Some(t)) => {
                let at = first_hit_char(&m.raw, &m.lower, &terms, &matched);
                let snip: String = m.raw.chars().skip(at.saturating_sub(80)).collect();
                format!("{} [{t}] {}: {}", id(*p), m.role, cut(&snip, 240))
            }
            (Some((m, _, _)), None) => {
                let at = first_hit_char(&m.raw, &m.lower, &terms, &matched);
                let snip: String = m.raw.chars().skip(at.saturating_sub(80)).collect();
                format!("{} {}: {}", id(*p), m.role, cut(&snip, 240))
            }
            (None, Some(t)) => format!("{} title: {}", id(*p), cut(t, 240)),
            (None, None) => continue,
        };
        scored.push((score, line));
    }
    scored.sort_by(|a, b| b.0.total_cmp(&a.0));
    scored.truncate(15);
    if scored.is_empty() {
        format!("no matches for {q:?}")
    } else {
        scored.into_iter().map(|(_, s)| s).collect::<Vec<_>>().join("\n")
    }
}

/// The past_sessions tool: list (no args), search (`query`) or read (`id`) this folder's sessions.
pub fn past(dir: &Path, cwd: &Path, a: &Value, current: &Path) -> String {
    let mut all = project(dir, cwd);
    all.retain(|(p, _)| p != current);
    let (q, want) = (a["query"].as_str().unwrap_or("").trim(), a["id"].as_str().unwrap_or("").trim());
    if !want.is_empty() {
        let Some((_, msgs)) = all.iter().find(|(p, _)| id(p) == want) else { return format!("error: no session {want} in this folder") };
        let (mut out, mut steps) = (String::new(), 0);
        for m in msgs {
            let (role, t) = (m["role"].as_str().unwrap_or(""), text(m));
            if role == "tool" || (role == "assistant" && t.trim().is_empty()) { steps += 1; continue }
            if !matches!(role, "user" | "assistant") { continue }
            if steps > 0 { out.push_str(&format!("· {steps} steps\n")); steps = 0 }
            out.push_str(&format!("{role}: {}\n", cut(&t, 1500)));
        }
        // keep the end: that's where the session left off
        let n = out.chars().count();
        if n > 12000 { out = format!("[earlier part cut]\n{}", out.chars().skip(n - 12000).collect::<String>()) }
        return if out.is_empty() { "empty session".into() } else { out };
    }
    if !q.is_empty() {
        return search_sessions(&all, q);
    }
    let rows: Vec<String> = all.iter().take(20).map(|(p, msgs)| {
        let first = msgs.iter().find(|m| m["role"] == "user").map(text).unwrap_or_default();
        let kb = std::fs::metadata(p).map(|m| m.len() / 1024).unwrap_or(0);
        format!("{}  {} msgs  {kb} KB  {}", id(p), msgs.len(), cut(&first, 80))
    }).collect();
    if rows.is_empty() { "no earlier sessions in this folder".into() } else { rows.join("\n") }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_kill_keeps_the_reply_streaming() {
        let d = std::env::temp_dir().join(format!("qh-partial-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let (a, b) = (d.join("a.jsonl"), d.join("b.jsonl"));
        save(&a, &[json!({"role": "user", "content": "explain"})]);
        save(&b, &[json!({"role": "user", "content": "done one"})]);
        partial_add(&a, "Half of ");
        partial_add(&a, "an answer");
        partial_add(&b, "finished");
        partial_clear(&b); // completed normally: saved by the turn, not here
        save_partials();
        let msgs = load(&a);
        assert_eq!(msgs.len(), 2);
        assert_eq!(msgs[1]["role"], "assistant");
        assert!(msgs[1]["content"].as_str().unwrap().starts_with("Half of an answer\n\n[cut off"), "{msgs:?}");
        assert_eq!(load(&b).len(), 1);
        save_partials(); // nothing left: a second signal adds nothing
        assert_eq!(load(&a).len(), 2);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn past_lists_searches_and_reads_only_this_folder() {
        let d = std::env::temp_dir().join(format!("qh-past-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let sys = |f: &str| json!({"role": "system", "content": format!("You are a terse coding agent working in {f}.\nUse tools.")});
        save(&d.join("20261010-100000.jsonl"), &[sys("/p"), json!({"role": "user", "content": "fix the login bug"}),
            json!({"role": "assistant", "content": "", "tool_calls": [{}]}), json!({"role": "tool", "content": "ok"}),
            json!({"role": "assistant", "content": "Fixed the token refresh."})]);
        save(&d.join("20261011-100000.jsonl"), &[sys("/p"), json!({"role": "user", "content": "add dark mode"})]);
        save(&d.join("20261012-100000.jsonl"), &[sys("/other"), json!({"role": "user", "content": "login elsewhere"})]);
        let cwd = Path::new("/p");
        let l = past(&d, cwd, &json!({}), Path::new(""));
        assert!(l.starts_with("20261011-100000") && l.contains("fix the login bug") && !l.contains("elsewhere"), "{l}");
        let s = past(&d, cwd, &json!({"query": "LOGIN"}), Path::new(""));
        assert!(s.contains("20261010-100000 user: fix the login bug") && !s.contains("20261012"), "{s}");
        let r = past(&d, cwd, &json!({"id": "20261010-100000"}), Path::new(""));
        assert_eq!(r, "user: fix the login bug\n· 2 steps\nassistant: Fixed the token refresh.\n");
        assert!(past(&d, cwd, &json!({"id": "20261012-100000"}), Path::new("")).starts_with("error"));
        // the session asking isn't one of its own past sessions
        let me = d.join("20261011-100000.jsonl");
        let mine = past(&d, cwd, &json!({}), &me);
        assert!(!mine.contains("20261011-100000") && mine.contains("20261010-100000"), "{mine}");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn stem_and_query_parsing() {
        assert_eq!(stem("caching"), stem("cached"));
        assert_eq!(stem("caching"), stem("caches"));
        assert_eq!(stem("caching"), stem("cache"));
        assert_eq!(stem("running"), "run");
        assert_eq!(stem("stopped"), "stop");
        assert_eq!(stem("class"), "class");
        assert_eq!(stem("queries"), "query");
        assert_eq!(tokens("token_refresh"), vec!["token", "refresh"]);

        assert_eq!(parse_query("foo bar"), vec![vec![Term::Word("foo".into()), Term::Word("bar".into())]]);
        assert_eq!(parse_query("foo OR bar"), vec![vec![Term::Word("foo".into())], vec![Term::Word("bar".into())]]);
        assert_eq!(parse_query("foo | bar"), vec![vec![Term::Word("foo".into())], vec![Term::Word("bar".into())]]);
        assert_eq!(parse_query("\"token refresh\" bug"),
            vec![vec![Term::Phrase("token refresh".into()), Term::Word("bug".into())]]);
    }

    #[test]
    fn past_search_supports_and_or_phrases_stemming_titles_and_ranking() {
        let d = std::env::temp_dir().join(format!("qh-past-rank-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let sys = json!({"role": "system", "content": "You are a terse coding agent working in /proj.\nUse tools."});
        let cwd = Path::new("/proj");

        // s1 (oldest): multi-term in same message + stemmed caching + phrase
        let p1 = d.join("20261001-100000.jsonl");
        save(&p1, &[sys.clone(),
            json!({"role": "user", "content": "start task"}),
            json!({"role": "assistant", "content": "Added redis caching with token refresh."})]);
        // s2 (middle): terms split across turns (user has cached, assistant has redis)
        let p2 = d.join("20261002-100000.jsonl");
        save(&p2, &[sys.clone(),
            json!({"role": "user", "content": "start another task"}),
            json!({"role": "assistant", "content": "The response was cached locally."}),
            json!({"role": "user", "content": "now hook up redis"}),
            json!({"role": "assistant", "content": "Connected token then later refresh."})]);
        // s3 (newest): title match + running/run stemming + snake_case
        let p3 = d.join("20261003-100000.jsonl");
        save(&p3, &[sys.clone(),
            json!({"role": "user", "content": "worker stopped while running token_refresh"})]);
        set_title(&p3, "OAuth migration");

        // multi-term AND across turns and within one message: s1 (same msg) outranks newer s2 (split turns)
        let r = past(&d, cwd, &json!({"query": "caches redis"}), Path::new(""));
        let lines: Vec<&str> = r.lines().collect();
        assert_eq!(lines.len(), 2, "{r}");
        assert!(lines[0].starts_with("20261001-100000"), "same-msg hit should rank first: {r}");
        assert!(lines[1].starts_with("20261002-100000"), "{r}");

        // OR matches either branch
        let r = past(&d, cwd, &json!({"query": "redis OR oauth"}), Path::new(""));
        assert!(r.contains("20261001-100000") && r.contains("20261002-100000") && r.contains("20261003-100000"), "{r}");

        // quoted phrase requires adjacency: matches s1 ("token refresh"), not s2 ("token then later refresh")
        let r = past(&d, cwd, &json!({"query": "\"token refresh\""}), Path::new(""));
        assert!(r.contains("20261001-100000") && !r.contains("20261002-100000"), "{r}");

        // stemming ("run" matches "running", "stop" matches "stopped") + snake_case + title shown
        let r = past(&d, cwd, &json!({"query": "run stop token"}), Path::new(""));
        assert!(r.contains("20261003-100000") && r.contains("[OAuth migration]"), "{r}");

        // title-only query matches via .title file
        let r = past(&d, cwd, &json!({"query": "oauth"}), Path::new(""));
        assert!(r.contains("20261003-100000") && r.contains("OAuth migration"), "{r}");

        let _ = std::fs::remove_dir_all(&d);
    }
}
