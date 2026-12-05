//! The Roles page of the team room: who has which role, and a checklist editor for roles, like
//! picking permissions in IAM. Every action is a line in plain words, grouped, with the risky ones
//! marked; file access is "whole project", "only these folders" (ticked from the project's own
//! top folders) or "none". Enter signs the role into the team policy; teammates check it again.
use crate::policy::{Policy, Role};
use crate::theme;
use ratatui::crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::Rect;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Paragraph, Wrap};
use ratatui::Frame;
use std::collections::BTreeSet;
use std::path::Path;

/// (group heading, [(action, plain words, risky)])
const GROUPS: [(&str, &[(&str, &str, bool)]); 4] = [
    ("Seeing", &[
        ("see", "see who's online and their sessions", false),
        ("transcripts", "read their chats", false),
        ("chat", "chat with the team", false),
    ]),
    ("Questions", &[
        ("ask", "ask your agents questions (read-only)", false),
        ("ask-auto", "...answered without asking you first", false),
        ("promise", "let your agent promise them things", false),
    ]),
    ("Work", &[
        ("work", "send work to your tabs (you accept it)", false),
        ("auto-accept", "...work starts without asking (you also opt in per person)", true),
        ("handover", "hand their work over to you", false),
        ("run", "run commands in that work", true),
        ("web", "use the web in that work", false),
    ]),
    ("Team admin", &[
        ("invite", "invite people", true),
        ("remove", "remove people", true),
        ("grant", "give people roles", true),
    ]),
];

#[derive(Clone, PartialEq)]
enum Access { All, Some(BTreeSet<String>), None }

impl Access {
    fn word(&self) -> &'static str {
        match self { Access::All => "whole project", Access::Some(_) => "only these folders", Access::None => "none" }
    }
    fn next(&self, back: bool) -> Access {
        let order = [Access::All, Access::Some(BTreeSet::new()), Access::None];
        let i = order.iter().position(|a| std::mem::discriminant(a) == std::mem::discriminant(self)).unwrap_or(0);
        order[if back { (i + 2) % 3 } else { (i + 1) % 3 }].clone()
    }
    fn globs(&self) -> Vec<String> {
        match self {
            Access::All => vec!["**".into()],
            Access::Some(s) => s.iter().map(|d| format!("{d}/**")).collect(),
            Access::None => vec![],
        }
    }
    fn of(globs: &[String]) -> Access {
        if globs.iter().any(|g| g == "**") { Access::All }
        else if globs.is_empty() { Access::None }
        else { Access::Some(globs.iter().map(|g| g.trim_end_matches("/**").to_string()).collect()) }
    }
}

/// One line of the editor.
#[derive(Clone, PartialEq)]
enum Row { Name, Preset, Heading(&'static str), Act(&'static str), Files(bool), Folder(bool, String) }

struct Edit {
    name: String,
    new: bool,
    preset: usize,
    acts: BTreeSet<String>,
    read: Access,
    write: Access,
    folders: Vec<String>,
    at: usize,
    keep: Role, // what isn't on the checklist (spend, tabs, ceiling) carries over
}

impl Edit {
    fn rows(&self) -> Vec<Row> {
        let mut r = vec![Row::Name, Row::Preset];
        for (g, acts) in GROUPS {
            r.push(Row::Heading(g));
            r.extend(acts.iter().map(|a| Row::Act(a.0)));
        }
        r.push(Row::Heading("Files"));
        for write in [false, true] {
            r.push(Row::Files(write));
            if matches!(if write { &self.write } else { &self.read }, Access::Some(_)) {
                r.extend(self.folders.iter().map(|f| Row::Folder(write, f.clone())));
            }
        }
        r
    }
    fn role(&self) -> Role {
        Role {
            name: self.name.clone(),
            actions: crate::policy::ACTIONS.iter().filter(|a| self.acts.contains(**a)).map(|a| a.to_string()).collect(),
            read: self.read.globs(),
            write: self.write.globs(),
            ..self.keep.clone()
        }
    }
    fn from_role(r: &Role, folders: Vec<String>, new: bool) -> Edit {
        Edit { name: if new { String::new() } else { r.name.clone() }, new, preset: 0, acts: r.actions.iter().cloned().collect(),
               read: Access::of(&r.read), write: Access::of(&r.write), folders, at: 0,
               keep: Role { grant_up_to: r.grant_up_to.clone(), ..r.clone() } }
    }
}

#[derive(Default)]
pub struct RolesPage {
    sel: usize,
    edit: Option<Edit>,
    pick: Option<(String, usize)>, // giving someone a role: (who, which)
    delete: Option<String>,        // asked once: d again deletes
}

/// What the page asks the room to show.
pub enum Out { None, Note(String), Err(String) }

/// The project's top folders a role can be limited to (from git, so ignored ones stay out).
fn folders(root: &Path) -> Vec<String> {
    let out = std::process::Command::new("git").args(["ls-files", "-z"]).current_dir(root).output();
    let mut dirs: BTreeSet<String> = BTreeSet::new();
    if let Ok(o) = out {
        for f in o.stdout.split(|b| *b == 0) {
            let f = String::from_utf8_lossy(f);
            if let Some((d, _)) = f.split_once('/') {
                if !d.starts_with('.') { dirs.insert(d.to_string()); }
            }
        }
    }
    dirs.into_iter().take(40).collect()
}

fn role_names(info: &crate::team::RolesInfo) -> Vec<String> {
    crate::policy::builtins().into_iter().map(|r| r.name).chain(info.custom.iter().map(|r| r.name.clone())).collect()
}

impl RolesPage {
    /// The list: people first, then the team's own roles, then "+ new role".
    fn list_len(info: &crate::team::RolesInfo) -> usize {
        info.people.len() + info.custom.len() + 1
    }

    pub fn busy(&self) -> bool {
        self.edit.is_some() || self.pick.is_some()
    }

    pub fn key(&mut self, k: KeyEvent, root: &Path) -> Out {
        let Some(info) = crate::team::roles_info() else { return Out::Err("team mode is off".into()) };
        if let Some(e) = self.edit.as_mut() {
            let rows = e.rows();
            e.at = e.at.min(rows.len() - 1);
            let here = rows[e.at].clone();
            match (k.code, &here) {
                (KeyCode::Esc, _) => { self.edit = None; return Out::None }
                (KeyCode::Enter, _) => {
                    let role = e.role();
                    if role.name.is_empty() { return Out::Err("give the role a name first (a-z, 0-9, -)".into()) }
                    let desc = Policy::default().describe(&role);
                    let body = serde_json::json!({"role": serde_json::to_value(&role).unwrap_or_default()});
                    return match crate::team::roles_propose("define-role", body) {
                        Ok(()) => { self.edit = None; Out::Note(format!("role {} signed: {desc}", role.name)) }
                        Err(w) => Out::Err(w),
                    };
                }
                (KeyCode::Up, _) => e.at = e.at.checked_sub(1).unwrap_or(rows.len() - 1),
                (KeyCode::Down, _) | (KeyCode::Tab, _) => e.at = (e.at + 1) % rows.len(),
                (KeyCode::Backspace, Row::Name) if e.new => { e.name.pop(); }
                (KeyCode::Char(c), Row::Name) if e.new => {
                    if (c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') && e.name.len() < 32 { e.name.push(c) }
                }
                (KeyCode::Left | KeyCode::Right, Row::Preset) => {
                    let b = crate::policy::builtins();
                    e.preset = if k.code == KeyCode::Left { (e.preset + b.len() - 1) % b.len() } else { (e.preset + 1) % b.len() };
                    let p = &b[e.preset];
                    e.acts = p.actions.iter().cloned().collect();
                    e.read = Access::of(&p.read);
                    e.write = Access::of(&p.write);
                }
                (KeyCode::Char(' '), Row::Act(a)) => {
                    let a = a.to_string();
                    if !e.acts.remove(&a) { e.acts.insert(a); }
                }
                (KeyCode::Char(' ') | KeyCode::Left | KeyCode::Right, Row::Files(w)) => {
                    let back = k.code == KeyCode::Left;
                    let acc = if *w { &mut e.write } else { &mut e.read };
                    *acc = acc.next(back);
                }
                (KeyCode::Char(' '), Row::Folder(w, d)) => {
                    if let Access::Some(set) = if *w { &mut e.write } else { &mut e.read } {
                        if !set.remove(d) { set.insert(d.clone()); }
                    }
                }
                (KeyCode::Char('j'), r) if *r != Row::Name => e.at = (e.at + 1) % rows.len(),
                (KeyCode::Char('k'), r) if *r != Row::Name => e.at = e.at.checked_sub(1).unwrap_or(rows.len() - 1),
                _ => {}
            }
            return Out::None;
        }
        let names = role_names(&info);
        if let Some((who, i)) = self.pick.as_mut() {
            match k.code {
                KeyCode::Esc => self.pick = None,
                KeyCode::Up | KeyCode::Char('k') => *i = i.checked_sub(1).unwrap_or(names.len() - 1),
                KeyCode::Down | KeyCode::Char('j') => *i = (*i + 1) % names.len(),
                KeyCode::Enter => {
                    let (who, role) = (who.clone(), names[(*i).min(names.len() - 1)].clone());
                    self.pick = None;
                    let repo = crate::team::repo().unwrap_or_default();
                    return match crate::team::roles(&repo, &format!("{who} {role}")) { Ok(m) => Out::Note(m), Err(w) => Out::Err(w) };
                }
                _ => {}
            }
            return Out::None;
        }
        let n = Self::list_len(&info);
        self.sel = self.sel.min(n - 1);
        let lead = info.i_lead;
        let person = info.people.get(self.sel).cloned();
        let custom = self.sel.checked_sub(info.people.len()).and_then(|i| info.custom.get(i)).cloned();
        if k.code != KeyCode::Char('d') { self.delete = None }
        match k.code {
            KeyCode::Up | KeyCode::Char('k') => self.sel = self.sel.checked_sub(1).unwrap_or(n - 1),
            KeyCode::Down | KeyCode::Char('j') => self.sel = (self.sel + 1) % n,
            KeyCode::Char('s') if !info.active => {
                let repo = crate::team::repo().unwrap_or_default();
                return match crate::team::roles(&repo, "setup") { Ok(m) => Out::Note(m), Err(w) => Out::Err(w) };
            }
            _ if !info.active => return Out::Note("team roles aren't on yet: press s to set them up (you become the first lead), then n makes a new role".into()),
            _ if !lead && matches!(k.code, KeyCode::Enter | KeyCode::Char('n' | 'e' | 'd')) => return Out::Note("only a lead changes roles".into()),
            KeyCode::Enter if person.is_some() => {
                let (who, role, _) = person.unwrap_or_default();
                self.pick = Some((who, names.iter().position(|r| *r == role).unwrap_or(1)));
            }
            KeyCode::Enter | KeyCode::Char('e') if custom.is_some() => {
                self.edit = custom.map(|r| Edit::from_role(&r, folders(root), false));
            }
            KeyCode::Enter | KeyCode::Char('n') => {
                let start = crate::policy::builtins().into_iter().nth(1).expect("member is built in");
                let mut e = Edit::from_role(&start, folders(root), true);
                e.preset = 1;
                e.keep.about = String::new();
                self.edit = Some(e);
            }
            KeyCode::Char('d') if custom.is_some() => {
                let name = custom.map(|r| r.name).unwrap_or_default();
                if self.delete.as_deref() == Some(name.as_str()) {
                    self.delete = None;
                    return match crate::team::roles_propose("delete-role", serde_json::json!({"name": name})) {
                        Ok(()) => Out::Note(format!("role {name} deleted; whoever had it is a member now")),
                        Err(w) => Out::Err(w),
                    };
                }
                self.delete = Some(name.clone());
                let who = info.holders.get(&name).map(|v| v.join(", ")).unwrap_or_default();
                return Out::Note(format!("d again deletes role {name}{}", if who.is_empty() { String::new() } else { format!(" ({who} go back to member)") }));
            }
            _ => {}
        }
        Out::None
    }

    /// The editor's rows from the cursor on, by action name (tests walk to one).
    #[cfg(test)]
    pub fn rows_for_test(&self) -> Vec<String> {
        let Some(e) = &self.edit else { return vec![] };
        e.rows()[e.at..].iter().map(|r| match r { Row::Act(a) => a.to_string(), _ => String::new() }).collect()
    }

    pub fn hint(&self) -> &'static str {
        match (&self.edit, &self.pick) {
            (Some(e), _) if e.at == 0 && e.new => "type the name (a-z 0-9 -) · ↓ next · Enter sign the role · Esc cancel",
            (Some(_), _) => "↑↓ move · Space tick · ←→ change · Enter sign the role · Esc cancel",
            (_, Some(_)) => "↑↓ pick a role · Enter give it · Esc cancel",
            _ if crate::team::roles_info().is_some_and(|i| !i.active) => "↑↓ pick · s set up team roles (you become the first lead) · ← menu · Esc back",
            _ => "↑↓ pick · Enter give a role / edit · n new role · e edit · d delete · ← menu · Esc back",
        }
    }

    pub fn draw(&mut self, f: &mut Frame, area: Rect) {
        let Some(info) = crate::team::roles_info() else { return };
        let w = area.width as usize;
        let mut lines: Vec<Line> = vec![];
        if let Some(e) = &self.edit {
            let rows = e.rows();
            let at = e.at.min(rows.len() - 1);
            let role = e.role();
            lines.push(Line::styled(if e.new { " NEW ROLE".to_string() } else { format!(" EDIT ROLE {}", e.name) }, theme::bold(theme::ink())));
            let mut picked_line = 0;
            for (i, r) in rows.iter().enumerate() {
                let here = i == at;
                if here { picked_line = lines.len() }
                let mark = if here { Span::styled(" › ", theme::bold(theme::orange())) } else { Span::raw("   ") };
                let tick = |on: bool| if on { "[x]" } else { "[ ]" };
                let line = match r {
                    Row::Name => Line::from(vec![mark, Span::styled("name        ", theme::fg(theme::dim())),
                        Span::styled(if e.name.is_empty() { "(type a name)".to_string() } else { e.name.clone() }, theme::bold(theme::ink())),
                        Span::raw(if here && e.new { "▏" } else { "" })]),
                    Row::Preset => Line::from(vec![mark, Span::styled("start from  ", theme::fg(theme::dim())),
                        Span::styled(format!("‹ {} ›", crate::policy::builtins()[e.preset].name), theme::fg(theme::ink2()))]),
                    Row::Heading(h) => Line::styled(format!("   {h}"), theme::bold(theme::dim())),
                    Row::Act(a) => {
                        let (_, words, risky) = GROUPS.iter().flat_map(|g| g.1.iter()).find(|x| x.0 == *a).copied().unwrap_or((a, a, false));
                        let on = e.acts.contains(*a);
                        Line::from(vec![mark, Span::styled(format!("{} ", tick(on)), theme::fg(if on { theme::ink() } else { theme::dim() })),
                            Span::styled(words.to_string(), theme::fg(if on { theme::ink() } else { theme::ink2() })),
                            Span::styled(if risky { "  risky" } else { "" }, theme::fg(theme::orange()))])
                    }
                    Row::Files(wr) => {
                        let acc = if *wr { &e.write } else { &e.read };
                        Line::from(vec![mark, Span::styled(if *wr { "change files  " } else { "read files    " }, theme::fg(theme::ink2())),
                            Span::styled(format!("‹ {} ›", acc.word()), theme::bold(theme::ink()))])
                    }
                    Row::Folder(wr, d) => {
                        let on = matches!(if *wr { &e.write } else { &e.read }, Access::Some(s) if s.contains(d));
                        Line::from(vec![mark, Span::styled(format!("    {} {d}/", tick(on)), theme::fg(if on { theme::ink() } else { theme::ink2() }))])
                    }
                };
                lines.push(line);
            }
            lines.push(Line::raw(""));
            lines.push(Line::styled(format!("   {}", Policy::default().describe(&role)), theme::fg(theme::ink())));
            if !e.new {
                let who = info.holders.get(&e.name).map(|v| v.join(", ")).unwrap_or_default();
                lines.push(Line::styled(format!("   held by {}", if who.is_empty() { "nobody yet".into() } else { who }), theme::fg(theme::dim())));
            }
            lines.push(Line::styled("   secrets (.env, keys, .git) are never shared, whatever you tick", theme::fg(theme::dim())));
            // keep the picked line on screen
            let h = area.height as usize;
            let top = picked_line.saturating_sub(h.saturating_sub(4));
            f.render_widget(Paragraph::new(lines).scroll((top as u16, 0)), area);
            return;
        }
        for l in info.status.lines().take(2) {
            lines.push(Line::styled(format!(" {l}"), theme::fg(theme::ink2())));
        }
        lines.push(Line::raw(""));
        let names = role_names(&info);
        let n = Self::list_len(&info);
        let sel = self.sel.min(n - 1);
        lines.push(Line::styled(" PEOPLE", theme::bold(theme::dim())));
        for (i, (who, role, desc)) in info.people.iter().enumerate() {
            let here = i == sel;
            lines.push(Line::from(vec![Span::styled(if here { " › " } else { "   " }, theme::bold(theme::orange())),
                Span::styled(format!("{:<16}", clip(who, 15)), theme::bold(theme::ink())), Span::styled(format!("{role:<12}"), theme::fg(theme::orange())),
                Span::styled(clip(desc, w.saturating_sub(33)), theme::fg(theme::ink2()))]));
            if here {
                if let Some((_, p)) = &self.pick {
                    for (j, r) in names.iter().enumerate() {
                        lines.push(Line::styled(format!("      {} {r}", if j == *p { "›" } else { " " }), if j == *p { theme::bold(theme::ink()) } else { theme::fg(theme::ink2()) }));
                    }
                }
            }
        }
        if info.people.is_empty() { lines.push(Line::styled("   nobody else in the team yet", theme::fg(theme::dim()))) }
        lines.push(Line::raw(""));
        lines.push(Line::styled(" THE TEAM'S OWN ROLES", theme::bold(theme::dim())));
        for (i, r) in info.custom.iter().enumerate() {
            let here = info.people.len() + i == sel;
            let who = info.holders.get(&r.name).map(|v| v.len()).unwrap_or(0);
            lines.push(Line::from(vec![Span::styled(if here { " › " } else { "   " }, theme::bold(theme::orange())),
                Span::styled(format!("{:<16}", clip(&r.name, 15)), theme::bold(theme::ink())),
                Span::styled(format!("{:<12}", match who { 0 => "nobody".to_string(), 1 => "1 person".into(), n => format!("{n} people") }), theme::fg(theme::dim())),
                Span::styled(clip(&Policy::default().describe(r), w.saturating_sub(33)), theme::fg(theme::ink2()))]));
        }
        let here = sel == n - 1;
        lines.push(Line::styled(format!("{}+ new role", if here { " › " } else { "   " }), if here { theme::bold(theme::ink()) } else { theme::fg(theme::ink2()) }));
        f.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
    }
}

fn clip(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n.saturating_sub(1)).collect::<String>() + "…" }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_checklist_builds_the_role_you_ticked() {
        let member = crate::policy::builtins().into_iter().nth(1).unwrap();
        let mut e = Edit::from_role(&member, vec!["docs".into(), "src".into()], true);
        e.name = "frontend".into();
        e.acts.remove("web");
        e.acts.insert("run".into());
        e.write = Access::Some(["src".to_string()].into_iter().collect());
        let r = e.role();
        assert_eq!(r.name, "frontend");
        assert!(r.actions.contains(&"run".to_string()) && !r.actions.contains(&"web".to_string()));
        assert_eq!(r.write, vec!["src/**".to_string()]);
        assert_eq!(r.read, vec!["**".to_string()]);
        // folder rows show only for "only these folders"
        assert!(e.rows().contains(&Row::Folder(true, "docs".into())));
        assert!(!e.rows().contains(&Row::Folder(false, "docs".into())));
        // editing keeps what isn't on the checklist
        let mut capped = r.clone();
        capped.spend = Some((1.0, 5.0));
        let back = Edit::from_role(&capped, vec![], false).role();
        assert_eq!(back.spend, Some((1.0, 5.0)));
        assert_eq!(back.write, vec!["src/**".to_string()]);
    }

    #[test]
    fn every_action_is_on_the_checklist_once() {
        let listed: Vec<&str> = GROUPS.iter().flat_map(|g| g.1.iter().map(|a| a.0)).collect();
        for a in crate::policy::ACTIONS {
            assert_eq!(listed.iter().filter(|x| **x == a).count(), 1, "{a}");
        }
    }
}
