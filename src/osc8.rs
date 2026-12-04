//! Clickable links (OSC 8). ratatui can't measure an escape sequence inside a cell, so links are
//! added after a frame is drawn: each URL or existing file path on screen is printed again, same
//! cells and styles, wrapped in an OSC 8 hyperlink. Terminals without OSC 8 ignore the wrapper.
//!
//! A link is printed again only when its cells changed: ratatui rewrites only cells that differ
//! from the last frame, and a rewrite is what drops the link.

use ratatui::buffer::Buffer;
use ratatui::crossterm::style::{Attribute, Print, ResetColor, SetAttribute, SetBackgroundColor, SetForegroundColor};
use ratatui::crossterm::{cursor, queue};
use ratatui::prelude::IntoCrossterm;
use ratatui::style::Modifier;
use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Links {
    /// links on screen now, by (row, first cell, hash of their cells and target)
    shown: HashSet<(u16, u16, u64)>,
    exists: HashMap<PathBuf, bool>,
}

/// Off with `QH_NO_LINKS=1` and on the Linux console, which prints the sequence.
pub fn enabled() -> bool {
    std::env::var_os("QH_NO_LINKS").is_none_or(|v| v.is_empty() || v == "0")
        && std::env::var("TERM").map_or(true, |t| t != "linux" && t != "dumb")
}

impl Links {
    /// The whole screen was redrawn (a resize or a clear): every link has to be printed again.
    pub fn reset(&mut self) {
        self.shown.clear();
    }

    /// Print the links in `buf` that aren't on screen yet. The cursor is put back where it was.
    pub fn paint(&mut self, buf: &Buffer, cwd: &Path, out: &mut impl Write) -> std::io::Result<()> {
        if self.exists.len() > 4096 {
            self.exists.clear();
        }
        let mut now = HashSet::new();
        let mut todo = vec![];
        for y in buf.area.top()..buf.area.bottom() {
            let cells: Vec<(u16, &str)> = (buf.area.left()..buf.area.right())
                .filter_map(|x| buf.cell((x, y)).map(|c| (x, c.symbol())))
                .collect();
            let exists = &mut self.exists;
            for (from, to, url) in find(&cells, cwd, &mut |p: &Path| *exists.entry(p.to_path_buf()).or_insert_with(|| p.exists())) {
                let mut h = std::collections::hash_map::DefaultHasher::new();
                url.hash(&mut h);
                for x in from..to {
                    if let Some(c) = buf.cell((x, y)) {
                        c.symbol().hash(&mut h);
                        format!("{:?}{:?}{:?}", c.fg, c.bg, c.modifier).hash(&mut h);
                    }
                }
                let key = (y, from, h.finish());
                if !self.shown.contains(&key) {
                    todo.push((y, from, to, url));
                }
                now.insert(key);
            }
        }
        self.shown = now;
        if todo.is_empty() {
            return Ok(());
        }
        queue!(out, cursor::SavePosition)?;
        for (y, from, to, url) in todo {
            queue!(out, cursor::MoveTo(from, y), Print(format!("\x1b]8;;{url}\x1b\\")))?;
            for x in from..to {
                let Some(c) = buf.cell((x, y)) else { continue };
                queue!(out, SetAttribute(Attribute::Reset), SetForegroundColor(c.fg.into_crossterm()), SetBackgroundColor(c.bg.into_crossterm()))?;
                for (m, a) in [(Modifier::BOLD, Attribute::Bold), (Modifier::DIM, Attribute::Dim), (Modifier::ITALIC, Attribute::Italic),
                               (Modifier::UNDERLINED, Attribute::Underlined), (Modifier::REVERSED, Attribute::Reverse)] {
                    if c.modifier.contains(m) {
                        queue!(out, SetAttribute(a))?;
                    }
                }
                queue!(out, Print(c.symbol()))?;
            }
            queue!(out, Print("\x1b]8;;\x1b\\"), SetAttribute(Attribute::Reset), ResetColor)?;
        }
        queue!(out, cursor::RestorePosition)?;
        out.flush()
    }
}

/// Links on one row of cells: (first cell x, one past the last, target URL).
/// Only plain one-cell characters count, so cell positions and characters line up.
pub fn find(cells: &[(u16, &str)], cwd: &Path, exists: &mut impl FnMut(&Path) -> bool) -> Vec<(u16, u16, String)> {
    let mut out = vec![];
    let mut i = 0;
    while i < cells.len() {
        if !word_char(cells[i].1) {
            i += 1;
            continue;
        }
        let start = i;
        while i < cells.len() && word_char(cells[i].1) {
            i += 1;
        }
        let word: String = cells[start..i].iter().map(|c| c.1).collect();
        // the cells must be consecutive (no wide character's blank half inside)
        if cells[i - 1].0 - cells[start].0 != (i - 1 - start) as u16 {
            continue;
        }
        if let Some((skip, len, url)) = target(&word, cwd, exists) {
            let from = cells[start].0 + skip as u16;
            out.push((from, from + len as u16, url));
        }
    }
    out
}

fn word_char(s: &str) -> bool {
    let mut ch = s.chars();
    matches!((ch.next(), ch.next()), (Some(c), None) if c.is_ascii_graphic() && !"\"'`<>|{}".contains(c))
}

/// Where a word points: a URL as is, or a file or folder that exists, from `cwd`.
/// Returns (chars skipped at the front, chars that make the link, target).
fn target(word: &str, cwd: &Path, exists: &mut impl FnMut(&Path) -> bool) -> Option<(usize, usize, String)> {
    let lead = word.len() - word.trim_start_matches(['(', '[', '*', '=']).len();
    let w = &word[lead..];
    let w = w.trim_end_matches(['.', ',', ';', ':', ')', ']', '!', '?', '*']);
    if w.starts_with("https://") || w.starts_with("http://") {
        return (w.len() > 10).then(|| (lead, w.len(), w.to_string()));
    }
    if w.len() < 3 || w.contains("://") || !(w.contains('/') || w.contains('.')) || w.starts_with("..") && w.len() < 4 {
        return None;
    }
    // src/ui.rs:120:4 links the file
    let mut p = w;
    for _ in 0..2 {
        if let Some((a, b)) = p.rsplit_once(':') {
            if !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit()) {
                p = a;
            }
        }
    }
    let path = if let Some(rest) = p.strip_prefix("~/") {
        crate::platform::home().join(rest)
    } else {
        let q = Path::new(p);
        if q.is_absolute() { q.to_path_buf() } else { cwd.join(q) }
    };
    // a bare word like `e.g.` or `v0.2` is never a file
    if !p.contains('/') && !p.rsplit_once('.').is_some_and(|(a, b)| !a.is_empty() && (1..=8).contains(&b.len()) && b.bytes().all(|c| c.is_ascii_alphanumeric())) {
        return None;
    }
    exists(&path).then(|| (lead, w.len(), file_url(&path)))
}

fn file_url(p: &Path) -> String {
    let s = p.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file://");
    if !s.starts_with('/') {
        out.push('/'); // C:/x → file:///C:/x
    }
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"/-_.~:".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(s: &str) -> Vec<(u16, String)> {
        s.chars().enumerate().map(|(i, c)| (i as u16, c.to_string())).collect()
    }

    fn links(s: &str, files: &[&str]) -> Vec<(u16, u16, String)> {
        let r = row(s);
        let cells: Vec<(u16, &str)> = r.iter().map(|(x, c)| (*x, c.as_str())).collect();
        find(&cells, Path::new("/p"), &mut |p: &Path| files.iter().any(|f| p == Path::new(f)))
    }

    #[test]
    fn urls_and_existing_files_link_and_nothing_else_does() {
        let l = links("● Read src/ui.rs:120, see (https://example.com/a?b=1).", &["/p/src/ui.rs"]);
        assert_eq!(l, vec![(7, 20, "file:///p/src/ui.rs".into()), (27, 52, "https://example.com/a?b=1".into())]);
        // a path that doesn't exist, a version, e.g., a bare word: none of them
        assert!(links("edit src/nope.rs v0.2.11 e.g. hello", &["/p/src/ui.rs"]).is_empty());
        assert_eq!(links("main.py", &["/p/main.py"]), vec![(0, 7, "file:///p/main.py".into())]);
        assert_eq!(links("/etc/my file", &["/etc/my"]), vec![(0, 7, "file:///etc/my".into())]);
    }

    #[test]
    fn a_wide_character_inside_a_word_drops_the_link() {
        // cells 0,1 then 3: a wide char's blank half was skipped
        let cells = vec![(0, "s"), (1, "/"), (3, "x")];
        assert!(find(&cells, Path::new("/p"), &mut |_: &Path| true).is_empty());
    }

    #[test]
    fn paint_wraps_the_cells_and_skips_what_is_already_on_screen() {
        use ratatui::layout::Rect;
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 2));
        buf.set_string(0, 1, "go https://a.example/x now", ratatui::style::Style::new());
        let mut l = Links::default();
        let mut out = vec![];
        l.paint(&buf, Path::new("/nowhere"), &mut out).unwrap();
        let s = String::from_utf8_lossy(&out);
        assert!(s.contains("\x1b]8;;https://a.example/x\x1b\\"), "{s:?}");
        assert!(s.contains("\x1b]8;;\x1b\\"));
        let mut again = vec![];
        l.paint(&buf, Path::new("/nowhere"), &mut again).unwrap();
        assert!(again.is_empty(), "unchanged frame printed again");
        l.reset();
        let mut third = vec![];
        l.paint(&buf, Path::new("/nowhere"), &mut third).unwrap();
        assert!(!third.is_empty());
    }

    #[test]
    fn file_urls_escape_and_handle_windows_drives() {
        assert_eq!(file_url(Path::new("/a b/c#d")), "file:///a%20b/c%23d");
        assert_eq!(file_url(Path::new("C:\\x\\y.rs")), "file:///C:/x/y.rs");
    }
}
