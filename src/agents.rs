//! Custom agents: markdown files in `.qh/agents/<name>.md` (walking up from cwd, nearer wins)
//! or `~/.config/qh/agents/<name>.md`. Optional YAML frontmatter sets name, description, model
//! and tools; the body is appended to the session's system prompt. Read-only config: never
//! written by qh.
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    pub name: String,
    pub description: String,
    pub model: Option<String>,
    pub tools: Option<Vec<String>>,
    pub prompt: String,
    pub path: PathBuf,
}

fn split_front(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix("---\n").or_else(|| text.strip_prefix("---\r\n"))?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.trim_end_matches(['\r', '\n']).trim() == "---" {
            return Some((&rest[..offset], &rest[offset + line.len()..]));
        }
        offset += line.len();
    }
    None
}

fn unquote(s: &str) -> &str {
    let s = s.trim();
    if s.len() >= 2 && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\''))) {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn parse_tools(raw: &str) -> Option<Vec<String>> {
    let mut s = raw.trim();
    // [a, b] or a quoted "a, b": strip the one pair of brackets or quotes
    if s.len() >= 2
        && ((s.starts_with('[') && s.ends_with(']'))
            || (s.starts_with('"') && s.ends_with('"') && !s[1..s.len() - 1].contains('"'))
            || (s.starts_with('\'') && s.ends_with('\'') && !s[1..s.len() - 1].contains('\'')))
    {
        s = &s[1..s.len() - 1];
    }
    let list: Vec<String> = s.split(',')
        .map(|item| unquote(item).to_string())
        .filter(|item| !item.is_empty())
        .collect();
    (!list.is_empty()).then_some(list)
}

fn parse(text: &str, path: PathBuf) -> Agent {
    let stem = path.file_stem().unwrap_or_default().to_string_lossy().to_string();
    let mut name = String::new();
    let mut description = String::new();
    let mut model = None;
    let mut tools = None;
    let body = match split_front(text) {
        Some((head, body)) => {
            for l in head.lines() {
                let Some((k, raw)) = l.split_once(':') else { continue };
                match k.trim() {
                    "name" => { let v = unquote(raw); if !v.is_empty() { name = v.to_string() } }
                    "description" => { let v = unquote(raw); if !v.is_empty() { description = v.to_string() } }
                    "model" => { let v = unquote(raw); if !v.is_empty() { model = Some(v.to_string()) } }
                    "tools" => tools = parse_tools(raw),
                    _ => {}
                }
            }
            body
        }
        None => text,
    };
    if name.is_empty() {
        name = stem;
    }
    Agent { name, description, model, tools, prompt: body.trim().to_string(), path }
}

pub fn find(cwd: &Path) -> Vec<Agent> {
    let mut out: Vec<Agent> = vec![];
    let dirs = cwd.ancestors().map(|d| d.join(".qh/agents"))
        .chain([crate::config::config_dir().join("agents")]);
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut paths: Vec<PathBuf> = rd.flatten().map(|e| e.path())
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "md"))
            .collect();
        paths.sort();
        for p in paths {
            let Ok(t) = std::fs::read_to_string(&p) else { continue };
            let a = parse(&t, p);
            if a.name.is_empty() || out.iter().any(|x| x.name == a.name) {
                continue; // nearer wins
            }
            out.push(a);
        }
    }
    out
}

pub fn get(cwd: &Path, name: &str) -> Option<Agent> {
    find(cwd).into_iter().find(|a| a.name == name)
}

/// The system prompt's list, or "" when there are none.
pub fn listing(cwd: &Path) -> String {
    let list = find(cwd);
    if list.is_empty() {
        return String::new();
    }
    let rows: Vec<String> = list.iter().map(|a| {
        let desc: String = a.description.chars().take(200).collect();
        if desc.is_empty() { format!("- {}", a.name) } else { format!("- {}: {desc}", a.name) }
    }).collect();
    format!("\n\nAgents (pass agent=\"<name>\" to spawn to delegate a task to one):\n{}", rows.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Guard(PathBuf, Option<std::ffi::OsString>);
    impl Drop for Guard {
        fn drop(&mut self) {
            match &self.1 {
                Some(v) => std::env::set_var("QH_CONFIG", v),
                None => std::env::remove_var("QH_CONFIG"),
            }
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_frontmatter_tools_and_missing_frontmatter() {
        let raw = "---\nname: reviewer\ndescription: \"Check diffs for bugs\"\nmodel: anthropic:claude-sonnet-4-5\ntools: read_file, grep, find_references, bash\n---\nReview changes strictly.\nReport file:line findings only.\n";
        let a = parse(raw, PathBuf::from("ignored.md"));
        assert_eq!(a.name, "reviewer");
        assert_eq!(a.description, "Check diffs for bugs");
        assert_eq!(a.model.as_deref(), Some("anthropic:claude-sonnet-4-5"));
        assert_eq!(a.tools, Some(vec!["read_file".into(), "grep".into(), "find_references".into(), "bash".into()]));
        assert_eq!(a.prompt, "Review changes strictly.\nReport file:line findings only.");

        // missing frontmatter falls back to filename stem and full body
        let plain = parse("Just review tests.\n", PathBuf::from("/tmp/tester.md"));
        assert_eq!(plain.name, "tester");
        assert_eq!(plain.description, "");
        assert_eq!(plain.model, None);
        assert_eq!(plain.tools, None);
        assert_eq!(plain.prompt, "Just review tests.");

        // unclosed frontmatter falls back to full text without panicking
        let unclosed = parse("---\nname: broken\nbody here", PathBuf::from("broken.md"));
        assert_eq!(unclosed.name, "broken");
        assert!(unclosed.prompt.contains("body here"));

        // tool list shapes: brackets, quotes, profile name, empty
        assert_eq!(parse_tools("[read_file, 'grep', \"bash\"]"), Some(vec!["read_file".into(), "grep".into(), "bash".into()]));
        assert_eq!(parse_tools("\"read_file, grep\""), Some(vec!["read_file".into(), "grep".into()]));
        assert_eq!(parse_tools("\"read_file\", \"grep\""), Some(vec!["read_file".into(), "grep".into()]));
        assert_eq!(parse_tools("coding"), Some(vec!["coding".into()]));
        assert_eq!(parse_tools("  "), None);
        assert_eq!(parse_tools("[]"), None);

        // CRLF frontmatter and default name from stem
        let crlf = parse("---\r\ndescription: CRLF agent\r\n---\r\nBody\r\n", PathBuf::from("win.md"));
        assert_eq!(crlf.name, "win");
        assert_eq!(crlf.description, "CRLF agent");
        assert_eq!(crlf.prompt, "Body");
    }

    #[test]
    fn project_overrides_global_and_nearer_wins() {
        let _env = crate::hub::lock(&crate::hub::tests::ENV);
        let root = std::env::temp_dir().join(format!("qh-agents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let prev = std::env::var_os("QH_CONFIG");
        let _guard = Guard(root.clone(), prev);
        let cfg_dir = root.join("cfg");
        let proj = root.join("proj");
        let sub = proj.join("nested");
        std::fs::create_dir_all(cfg_dir.join("agents")).unwrap();
        std::fs::create_dir_all(proj.join(".qh/agents")).unwrap();
        std::fs::create_dir_all(sub.join(".qh/agents")).unwrap();
        std::env::set_var("QH_CONFIG", cfg_dir.join("config.toml"));

        std::fs::write(cfg_dir.join("agents/reviewer.md"), "---\ndescription: global\n---\nGlobal body").unwrap();
        std::fs::write(cfg_dir.join("agents/global-only.md"), "---\ndescription: only global\n---\nOnly global").unwrap();
        std::fs::write(proj.join(".qh/agents/reviewer.md"), "---\ndescription: project\n---\nProject body").unwrap();
        std::fs::write(sub.join(".qh/agents/reviewer.md"), "---\ndescription: nested\n---\nNested body").unwrap();

        let at_proj = find(&proj);
        assert_eq!(at_proj.len(), 2);
        assert_eq!(get(&proj, "reviewer").unwrap().description, "project");
        assert_eq!(get(&proj, "global-only").unwrap().description, "only global");
        assert_eq!(get(&sub, "reviewer").unwrap().description, "nested");
        assert!(get(&proj, "missing").is_none());

        let list = listing(&proj);
        assert!(list.contains("- reviewer: project") && list.contains("- global-only: only global"), "{list}");

        // empty dir with empty config_dir produces empty listing
        let empty = root.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        std::env::set_var("QH_CONFIG", root.join("empty-cfg/config.toml"));
        assert_eq!(listing(&empty), "");
    }
}
