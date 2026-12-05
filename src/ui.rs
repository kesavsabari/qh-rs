//! Immediate-mode TUI: every frame draws only what is on screen, so the number
//! of sessions costs nothing until one is shown. Input and hub events share one
//! channel; the loop sleeps until something arrives, then drains everything
//! queued before drawing once.
use crate::theme;
use crate::engine;
use crate::hub::{lock, Answer, Event, Hub, MAX_HOPS};
use crate::{context, session, tools};
use ratatui::crossterm::event::{self, Event as TermEvent, KeyCode, KeyEvent, KeyEventKind, KeyModifiers as Mods};
use ratatui::crossterm::execute;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use ratatui::Frame;
use serde_json::{json, Value};
use std::collections::{HashMap, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use unicode_width::UnicodeWidthChar;

const FRAME: Duration = std::time::Duration::from_millis(16);

pub enum Ui {
    Hub(String, Event),
    Term(TermEvent),
    Side(u64, engine::SideEv),
}

const GRID_MAX: usize = 4;
const MAX_ITEMS: usize = 400;
const HELP: &str = "/new <name> [profile]  new session (Ctrl+N: instant, auto-named)
/new --worktree [name]  new tab in its own git worktree (branch qh/<name>)
/fork [name | @msg]    fork this session into a new tab (from now or an earlier message)
/worktree [name]       move this tab into its own git worktree
/merge [--discard]     merge this worktree tab into its base branch (diff first), or throw it away
/close (Ctrl+W)        close this session
/msg <name> <text>     message another session as yourself
/release               let this session's held messages through
/pause | /resume       hold / resume all automatic messaging
/layout tabs|grid      one session, or up to 4 side by side (Ctrl+G toggles)
/model [search]        pick this tab's model (local, Ollama cloud, any provider); /model default <m> for new tabs
/provider              connect providers: sign in, add/test/remove keys
/cwd [path]            this session's working folder
/add-dir [path]        grant this tab read/write access to another folder (/add-dir remove <path>)
/image <path> (Ctrl+V)  attach an image to your next message; Backspace on an empty line removes it
/map (Ctrl+B)          live map of sessions, messages and shared folders
/team (Ctrl+T)         start or join a team; in a team, the team room: map, chat, requests, tasks, PRs
/dm <login> <text>     private message to a teammate (only the two of you can read it); @login in chat pings
/team group <name> <login>…  a private group chat; /team group lists yours
/project (Ctrl+P)      switch project: team and personal; the others keep running (Ctrl+Space or Ctrl+] flips team ⇄ personal)
/anyway                this tab was paused because a teammate is changing the same function: go ahead anyway
/answers [auto|ask|off] whether teammates' agents may ask yours (answered from a read-only copy, 20 an hour)
/promise [fn what]     make a teammate's last answer (or your own words) a checked promise: edits that break it are held
/review-request        ask the owners of the code you changed (git blame, CODEOWNERS) to have their agents review it
/memory [open|edit|forget <name>]  what qh remembers about you and this project (memory = false turns it off)
/tier                  how the context window was sized to your GPU
/context [64k|auto]    set this model's context limit, to find its sweet spot
/review [PR|branch]   review your changes, a PR or a branch: findings by severity with file:line
/init                  write or update AGENTS.md from the repo
/rewind [N]            go back to before one of your messages: chat, files or both (a picker without N)
/export [path|copy]    the session as Markdown to a file or the clipboard
/btw [question]    side chat on a message; it isn't added to the main chat
/mode [ask|auto-edit|auto|plan] (Shift+Tab)  /role [text]  /think  /tokens  /compact  /clear  /profile [name]
/docs (guide in your browser)  /update (newest qh)  /undo  /diff  /ask-other [model] [question]  /allow [pattern]  /sandbox  /tasks [stop <id>]  /sessions  /agents [name|list] (custom agents)  /commands (your own /name prompts)  /mcp (servers)
Shift+←/→ (or Alt+←/→, Alt+1..9) switch tabs · Shift+↑/↓ or PgUp/PgDn scroll · Option+←/→ a word · Ctrl+O open last tool · Ctrl+R replies only · Ctrl+L log · Esc interrupt · Ctrl+Q quit
Ctrl+Y  side chat (again: switch focus) · Ctrl+F  keep side chat in main";


/// What the `/` autocomplete offers; custom commands are added from .qh/commands.
const COMMANDS: [(&str, &str); 57] = [
    ("/memory", "what qh remembers: list, open, edit, forget"),
    ("/btw", "side chat on a message; it isn't added to the main chat"),
    ("/model", "pick this tab's model"), ("/provider", "connect providers: sign in, keys"),
    ("/new", "new session tab"), ("/fork", "fork this session into a new tab"), ("/worktree", "this tab in its own git worktree"),
    ("/merge", "merge this worktree tab back (diff first)"), ("/merge --discard", "remove this worktree and its branch"),
    ("/close", "close this tab"), ("/mode", "ask · auto-edit · auto · plan"),
    ("/compact", "shrink the conversation"), ("/clear", "start this tab fresh"), ("/undo", "undo the agent's file changes"),
    ("/ask-other", "second opinion on the diff or plan from another model"),
    ("/diff", "show the agent's file changes"), ("/cwd", "this tab's working folder"), ("/add-dir", "grant this tab read/write access to another folder"), ("/think", "thinking on/off, or an effort level"),
    ("/tokens", "context use, tokens and cost"), ("/tier", "this tab's context window"), ("/context", "set this model's context limit: /context 64k, /context auto"), ("/profile", "tool set: coding, general, browser, all"),
    ("/role", "give this tab a role"), ("/map", "map of sessions and messages"), ("/layout", "tabs or grid"),
    ("/msg", "message another tab"), ("/sessions", "saved sessions"), ("/allow", "auto-approve rules; /allow localhost:3000 lets the browser open it"), ("/sandbox", "what commands and tools may touch"),
    ("/tasks", "background tasks; /tasks stop <id>"), ("/review", "review changes, a PR or a branch"), ("/init", "write AGENTS.md"), ("/rewind", "go back to before a message"), ("/export", "session as Markdown"),
    ("/release", "let held messages through"), ("/pause", "hold automatic messaging"), ("/resume", "resume messaging"),
    ("/mcp", "MCP servers"), ("/team", "your team: start or join; in a team, opens the team room (Ctrl+T)"), ("/roles", "team roles: who may do what on your machine"), ("/stop", "stop a worker this tab spawned (Ctrl+X)"), ("/relay", "relay server for teammates nothing else reaches"), ("/agents", "open a tab with a custom agent"), ("/commands", "your own /commands"), ("/help", "everything"), ("/docs", "open the docs in your browser"), ("/update", "install the newest qh"), ("/project", "switch project (Ctrl+P)"),
    ("/image", "attach an image to your next message (Ctrl+V pastes one)"),
    ("/anyway", "let this tab edit what a teammate is changing"),
    ("/answers", "may teammates' agents ask yours: auto · ask · off"),
    ("/dm", "private message to a teammate: /dm <login> <text>"),
    ("/promise", "hold teammates to their last answer: edits that break it are held"),
    ("/review-request", "ask the owners' agents to review what you'd push (also done before the agent's git push)"),
    ("/cd", "same as /cwd"), ("/providers", "same as /provider"),
];

/// What each command can take, shown under it in the autocomplete. `<…>` marks something you
/// type; picking such an entry fills the box instead of running it.
const SUBCOMMANDS: &[(&str, &str)] = &[
    ("/context <size>", "limit this model's context, e.g. 32k, 128k, 200000"),
    ("/context auto", "back to the model's own window"),
    ("/think on", "the model thinks, at its default effort"),
    ("/think off", "no thinking: fastest"),
    ("/think low", "think briefly"),
    ("/think medium", "think at medium effort"),
    ("/think high", "think hard: slower, uses more of the plan"),
    ("/provider add <name>", "save an API key (hidden while you paste)"),
    ("/provider connect <name>", "sign in, test, replace or remove"),
    ("/provider signin chatgpt", "use your ChatGPT plan: sign in in the browser"),
    ("/provider signout chatgpt", "forget the ChatGPT sign-in"),
    ("/provider test <name>", "check the key works (lists its models)"),
    ("/provider remove <name>", "delete a saved key"),
    ("/model <search>", "search the model list, or type an exact name"),
    ("/model local", "back to your local model"),
    ("/model default", "which model new tabs start on"),
    ("/model default <provider/model>", "set the model new tabs start on"),
    ("/mode ask", "asks before anything that changes something"),
    ("/mode auto-edit", "file edits run; bash and browser typing still ask"),
    ("/mode auto", "everything runs except dangerous commands"),
    ("/mode plan", "read-only: explores and writes a plan"),
    ("/profile coding", "read, write and edit files, bash, search (starts the tab fresh)"),
    ("/profile general", "read files, bash, web and browser; no editing"),
    ("/profile browser", "just the browser plus reading and writing files"),
    ("/profile all", "every tool"),
    ("/promise <function> <what must stay true>", "your own promise, checked when a teammate edits it"),
    ("/promise list", "the promises this tab holds"),
    ("/promise drop <function>", "stop holding a teammate to it"),
    ("/dm <login> <text>", "a private message: only the two of you can read it"),
    ("/team group <name> <login> <login>…", "a private group chat: only its members can read it"),
    ("/team group", "your groups"),
    ("/team link", "how each teammate is reached: lan, relay or git, round trip, and why not"),
    ("/team sent", "requests you sent and where each stands"),
    ("/team amend <id> <text>", "edit an open request you sent"),
    ("/team withdraw", "take back a request you sent that isn't answered yet"),
    ("/answers auto", "teammates' agents ask yours; up to 20 answers an hour"),
    ("/answers ask", "you allow each question first"),
    ("/answers off", "they only see your fact sheet"),
    ("/layout tabs", "one session at a time"),
    ("/layout grid", "all sessions side by side"),
    ("/new <name> [profile]", "open a new session tab"),
    ("/fork <name>", "fork from the end of this chat into a new tab"),
    ("/fork @<msg> [name]", "fork right after an earlier message"),
    ("/msg <tab> <text>", "send a message to another tab's agent"),
    ("/cwd <folder>", "change this tab's working folder"),
    ("/add-dir <folder>", "grant this tab read/write access to another folder"),
    ("/add-dir remove <folder>", "revoke an added writable folder"),
    ("/allow <pattern>", "auto-approve matching tool calls, e.g. bash:cargo *"),
    ("/role <text>", "tell this tab what it's for"),
    ("/btw <question>", "side chat on a message; it isn't added to the main chat"),
    ("/agents <name>", "open a new tab running that custom agent"),
    ("/agents list", "list discovered custom agents and their files"),
];

/// Prompt templates as markdown files; a project's own override the user's global ones.
fn custom_commands(cwd: &std::path::Path) -> Vec<(String, std::path::PathBuf)> {
    let mut out: Vec<(String, std::path::PathBuf)> = vec![];
    let dirs = cwd.ancestors().map(|d| d.join(".qh/commands"))
        .chain([crate::config::config_dir().join("commands")]);
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut found: Vec<_> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "md")).collect();
        found.sort();
        for p in found {
            let n = p.file_stem().unwrap_or_default().to_string_lossy().to_string();
            if !out.iter().any(|(x, _)| *x == n) {
                out.push((n, p));
            }
        }
    }
    out
}

fn icon(status: &str) -> &'static str {
    match status {
        "working" => " …",
        "waiting-model" => " …",
        "confirm" => " !",
        "asking" => " ↔",
        "held" => " ||",
        _ => "",
    }
}

const MAP_TAB: &str = "\u{0}map"; // the team space's map, as a tab

enum Item {
    User(String),
    Reply(String),
    Note(String),
    Cmd(String), // a /command as typed, so its answer has context
    Err(String),
    Tool { title: String, args: String, result: String, open: bool },
    Side { title: String, body: String, open: bool },
    Foot(String), // "worked for 12s" under a finished turn
}

#[derive(Default)]
struct View {
    items: VecDeque<Item>,
    streaming: bool,
    scroll: usize,
    unread: bool,
}

impl View {
    fn push(&mut self, it: Item) {
        if self.items.len() >= MAX_ITEMS {
            self.items.pop_front();
        }
        self.items.push_back(it);
    }
}

struct Confirm {
    session: String,
    tool: String,
    args: Value,
    rule: String,
    reply: Sender<Answer>,
    cwd: std::path::PathBuf,
    warn: String, // another session's files this would touch
}

const SIDE_FORK_PREFIX: &str = "[side chat, for context only — no reply needed]\n";

struct SidePane {
    id: u64,
    tab: String,
    anchor: String,
    msgs: Vec<Value>,
    view: View,
    input: Vec<char>,
    cur: usize,
    running: bool,
    waiting: bool,
    cancel: Arc<std::sync::atomic::AtomicBool>,
    focused: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum BtwArg<'a> {
    Pick,
    Index(usize),
    Ask(&'a str),
}

fn parse_btw(arg: &str) -> BtwArg<'_> {
    let arg = arg.trim();
    if arg.is_empty() {
        BtwArg::Pick
    } else if let Some(rest) = arg.strip_prefix('@') {
        match rest.trim().parse::<usize>() {
            Ok(n) => BtwArg::Index(n),
            Err(_) => BtwArg::Ask(arg),
        }
    } else {
        BtwArg::Ask(arg)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ForkArg<'a> {
    Pick,
    Run { upto: Option<usize>, name: Option<&'a str> },
    Err(&'static str),
}

fn parse_fork(arg: &str) -> ForkArg<'_> {
    const USAGE: &str = "usage: /fork [name]  ·  /fork @<msg> [name]";
    let parts: Vec<&str> = arg.split_whitespace().collect();
    match parts.as_slice() {
        [] => ForkArg::Pick,
        [first, rest @ ..] if first.starts_with('@') => {
            if rest.len() > 1 { return ForkArg::Err(USAGE); }
            let name = rest.first().copied();
            if name.is_some_and(|n| n.starts_with('-')) { return ForkArg::Err(USAGE); }
            let upto = match &first[1..] {
                "end" | "now" => None,
                s => match s.parse::<usize>() {
                    Ok(n) => Some(n),
                    Err(_) => return ForkArg::Err(USAGE),
                },
            };
            ForkArg::Run { upto, name }
        }
        [name] if !name.starts_with('-') => ForkArg::Run { upto: None, name: Some(name) },
        _ => ForkArg::Err(USAGE),
    }
}

fn next_fork_name(base: &str, existing: &[String]) -> String {
    let first = format!("{base}-fork");
    if !existing.contains(&first) {
        return first;
    }
    (2..).map(|i| format!("{base}-fork{i}")).find(|n| !existing.contains(n)).unwrap()
}

/// The first non-empty line as plain words: a one-line preview shows no markdown marks.
/// A built-in command's message starts with the command you typed (`/review main\n\n<prompt>`);
/// show that line instead of the long prompt. Typed messages never start with `/` (that runs a command).
fn typed(text: &str) -> &str {
    match text.split_once("\n\n") {
        Some((head, _)) if head.starts_with('/') && !head.contains('\n') => head,
        _ => text,
    }
}

fn first_line(s: &str) -> String {
    let l = s.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim();
    let l = l.trim_start_matches('#').trim_start();
    let l = l.strip_prefix("- ").or_else(|| l.strip_prefix("* ")).unwrap_or(l);
    l.replace("**", "").replace('`', "")
}

/// Side questions and their final replies only (tool output omitted), capped at 6000 chars.
fn format_side_qa(items: &VecDeque<Item>) -> (usize, String) {
    let mut pairs: Vec<(String, String)> = vec![];
    for it in items {
        match it {
            Item::User(q) => pairs.push((q.clone(), String::new())),
            Item::Reply(a) if !a.trim().is_empty() => {
                if let Some(last) = pairs.last_mut() {
                    last.1 = a.clone();
                }
            }
            _ => {}
        }
    }
    let k = pairs.len();
    let mut out = String::new();
    for (i, (q, a)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        out.push_str("Q: ");
        out.push_str(q.trim());
        if !a.trim().is_empty() {
            out.push_str("\nA: ");
            out.push_str(a.trim());
        }
    }
    (k, out.chars().take(6000).collect())
}

struct App {
    project: std::path::PathBuf, // the project on screen; tabs of other projects keep running unseen
    hub: Arc<Hub>,
    tx: Option<Sender<Ui>>,
    views: HashMap<String, View>,
    side: Option<SidePane>,
    next_side_id: u64,
    side_rect: Rect,
    /// a mouse drag selecting screen text: (start, end) as (col, row); copied when the button lifts
    sel: Option<((u16, u16), (u16, u16))>,
    /// the screen as last drawn while selecting, to read the selected text from
    screen: Option<ratatui::buffer::Buffer>,
    active: String,
    grid: bool,
    recent: Vec<String>,
    log: VecDeque<String>,
    show_log: bool,
    replies: bool, // only your messages and the agent's answers; tool calls fold to a count
    input: Vec<char>,
    cur: usize,
    chips: Vec<String>, // images (base64) attached to the next message
    hist: Vec<String>,
    hist_i: usize,
    confirms: VecDeque<Confirm>,
    picker: Option<Picker>,
    secret: Option<String>, // provider whose API key is being typed (input is masked, never kept in history)
    map: Option<crate::map::Map>,
    // where things were last drawn, for mouse clicks
    tab_hits: Vec<(u16, u16, String)>,
    body: Rect,
    picker_rows: Option<(Rect, usize)>, // list area and the first visible row's index
    quit: bool,
    sugg_sel: usize, // highlighted row of the / autocomplete
    team_view: Option<crate::teamview::TeamView>, // Ctrl+T overview
    tick_seen: u64, // the team's generation at the last idle redraw
    tick_at: Instant,
    /// per session: when its current turn started, what it's doing, how much it has written
    clocks: HashMap<String, Clock>,
    /// workers seen working, and when each stopped (a finished one stays in the panel a while)
    worker_end: HashMap<String, Option<Instant>>,
    /// per session: what you sent while it worked, pinned under the turn until that turn ends
    queued: HashMap<String, Vec<String>>,
    /// a guess at your next message per tab (shown greyed, Tab takes it), with the message count it was made at
    suggested: Arc<std::sync::Mutex<HashMap<String, (usize, String)>>>,
    outside: Option<Vec<String>>, // a terminal step with the UI suspended: ["create", friends…] or ["join", repo]
    // the two spaces Ctrl+Space flips between: the last personal project and the last team one
    last_personal: std::path::PathBuf,
    last_team: std::path::PathBuf,
    wt_hinted: bool, // the "two tabs edit one repo: try /worktree" hint was shown
    map_was_open: bool, // the team space had its map up when you left it
    notifier: crate::notify::Notifier,
}

/// Popup list (`/model`, `/provider`): type to filter, arrows to move, Enter runs `cmd value`.
/// Items with a group are shown under a heading per group.
struct Picker {
    title: &'static str,
    cmd: String,
    all: Vec<(String, String, String)>, // (value passed to cmd, label shown, group heading or "")
    filter: String,
    sel: usize,
    cur: String,
}

fn projects_file() -> std::path::PathBuf {
    crate::config::state_dir().join("projects.txt")
}

/// Projects you've opened, newest first: (folder, unix time last shown).
fn recent_projects() -> Vec<(std::path::PathBuf, u64)> {
    let mut v: Vec<(std::path::PathBuf, u64)> = std::fs::read_to_string(projects_file()).unwrap_or_default().lines()
        .filter_map(|l| l.split_once('\t')).map(|(t, p)| (std::path::PathBuf::from(p), t.parse().unwrap_or(0))).collect();
    v.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
    v
}

fn remember_project(root: &std::path::Path) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut v = recent_projects();
    v.retain(|(p, _)| p != root);
    v.insert(0, (root.to_path_buf(), now));
    v.truncate(40);
    let _ = std::fs::create_dir_all(crate::config::state_dir());
    let _ = std::fs::write(projects_file(), v.iter().map(|(p, t)| format!("{t}\t{}", p.display())).collect::<Vec<_>>().join("\n"));
}

fn ago(t: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    match now.saturating_sub(t) { d @ 0..60 => format!("{d}s ago"), d @ 60..3600 => format!("{} min ago", d / 60),
                                  d @ 3600..86400 => format!("{}h ago", d / 3600), d => format!("{}d ago", d / 86400) }
}

/// One level of the "open another folder" browser for /project.
fn project_browser(dir: &std::path::Path) -> Picker {
    let d = dir.display().to_string();
    let mut all: Vec<(String, String, String)> = vec![(format!("open {d}"), format!("✓ open {d}"), String::new())];
    if let Some(up) = dir.parent() {
        all.push((format!("browse {}", up.display()), "↑ up".into(), String::new()));
    }
    let mut subs: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten()
        .filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| !n.starts_with('.')).collect();
    subs.sort_by_key(|n| n.to_lowercase());
    for n in subs {
        all.push((format!("browse {}", dir.join(&n).display()), format!("{n}/"), d.clone()));
    }
    Picker { title: "open a folder", cmd: "/project".into(), all, filter: String::new(), sel: 0, cur: String::new() }
}

/// One level of the /team create folder browser.
fn folder_picker(dir: &std::path::Path) -> Picker {
    let d = dir.display().to_string();
    let mut all: Vec<(String, String, String)> = vec![];
    if crate::teamsetup::not_a_project(dir).is_ok() {
        all.push((format!("create-at {d}"), format!("✓ start the team in {d}"), String::new()));
    }
    all.push((format!("new-in {d}"), "＋ new folder here".into(), String::new()));
    if let Some(up) = dir.parent() {
        all.push((format!("browse {}", up.display()), "↑ up".into(), String::new()));
    }
    let mut subs: Vec<String> = std::fs::read_dir(dir).into_iter().flatten().flatten()
        .filter(|e| e.path().is_dir())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| !n.starts_with('.'))
        .collect();
    subs.sort_by_key(|n| n.to_lowercase());
    for n in subs {
        all.push((format!("browse {}", dir.join(&n).display()), format!("{n}/"), d.clone()));
    }
    Picker { title: "team: which folder?", cmd: "/team".into(), all, filter: String::new(), sel: 0, cur: String::new() }
}

/// " q•h": the eye blinks when idle, pulses while working, looks at you (›) when it needs you,
/// and is a grey dash when the model is unreachable.
fn eye_mark(status: &str) -> Line<'static> {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    let t = START.get_or_init(Instant::now).elapsed().as_secs_f32();
    let (g, c) = match status {
        "working" | "waiting-model" => ("•", if (t * 1.6) % 1.0 < 0.5 { theme::orange() } else { theme::ember() }),
        "confirm" | "asking" => (if (t * 0.6) % 1.0 < 0.5 { "•" } else { "›" }, theme::orange()),
        "error" | "offline" => ("-", theme::dim()),
        _ => (if t % 4.0 > 3.8 { " " } else { "•" }, theme::orange()),
    };
    Line::from(vec![Span::styled(" q", theme::bold(theme::ink())), Span::styled(g, theme::bold(c)), Span::styled("h", theme::bold(theme::ink()))])
}

/// Started as `qh team`: the team space and everything about teammates is on screen. Plain `qh`
/// keeps the team connected underneath (holds, claims, answers) but shows none of it; a request
/// that needs you arrives as a desktop notification.
pub static TEAM_UI: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn team_ui() -> bool {
    TEAM_UI.load(std::sync::atomic::Ordering::Relaxed)
}

/// What solo `qh` says when a team key is pressed.
const TEAM_ELSEWHERE: &str = "teammates live in their own screen: run `qh team` (this one keeps holds and claims working underneath)";

/// A control-key chord the way this OS writes it: ⌃K on macOS, ^K on Linux, Ctrl+K on Windows.
fn ctrl_key(c: char) -> String {
    if cfg!(target_os = "macos") { format!("⌃{c}") } else if cfg!(windows) { format!("Ctrl+{c}") } else { format!("^{c}") }
}

/// A shifted key the same way: ⇧Tab, or Shift+Tab on Windows.
fn shift_key(k: &str) -> String {
    if cfg!(windows) { format!("Shift+{k}") } else { format!("⇧{k}") }
}

/// The picker command that puts the pick in the input instead of running it.
const FILL: &str = "\u{0}fill";

/// ⌃K: every command and key in one list; a pick lands in the input, to add to or run.
fn palette() -> Picker {
    let mut all: Vec<(String, String, String)> = COMMANDS.iter()
        .map(|(c, d)| (format!("{c} "), format!("{c:<18} {d}"), "commands".to_string())).collect();
    all.extend(SUBCOMMANDS.iter().map(|(c, d)| {
        let fill = c.split(['<', '[']).next().unwrap_or(c).trim_end().to_string() + " ";
        (fill, format!("{c}  {d}"), "more".to_string())
    }));
    Picker { title: "everything", cmd: FILL.into(), all, filter: String::new(), sel: 0, cur: String::new() }
}

fn picker_g(title: &'static str, all: Vec<(String, String, String)>) -> Picker {
    Picker { title, cmd: "/team".into(), all, filter: String::new(), sel: 0, cur: String::new() }
}

fn picker(title: &'static str, cmd: &str, all: Vec<(String, String)>) -> Picker {
    Picker { title, cmd: cmd.into(), all: all.into_iter().map(|(v, l)| (v, l, String::new())).collect(),
             filter: String::new(), sel: 0, cur: String::new() }
}

impl Picker {
    fn hits(&self) -> Vec<&(String, String, String)> {
        let f = self.filter.to_lowercase();
        self.all.iter().filter(|(_, l, g)| {
            let hay = format!("{} {}", g.to_lowercase(), l.to_lowercase());
            f.split_whitespace().all(|w| hay.contains(w))
        }).collect()
    }

    /// Display rows: a heading (None, text) whenever the group changes, then items (Some(hit index), label).
    fn rows(&self) -> Vec<(Option<usize>, String)> {
        let mut out = vec![];
        let mut last: Option<&str> = None;
        for (i, (_, l, g)) in self.hits().into_iter().enumerate() {
            if !g.is_empty() && last != Some(g.as_str()) {
                out.push((None, g.clone()));
            }
            last = Some(g.as_str());
            out.push((Some(i), l.clone()));
        }
        out
    }
}

/// Every model the user can pick, grouped by where it runs: the local Ollama, Ollama's cloud
/// catalog through it, then each provider that has a key or sign-in. (value, label, group).
fn model_list(hub: &Hub) -> Vec<(String, String, String)> {
    let k = |c: Option<usize>| c.map(|c| format!(" · {}k", c / 1000)).unwrap_or_default();
    let mut out: Vec<(String, String, String)> = crate::backend::list_models(&hub.cfg.host).into_iter()
        .map(|n| {
            let g = if crate::backend::is_cloud(&n) { "Ollama cloud" } else { "Local (Ollama)" };
            (n.clone(), n, g.to_string())
        }).collect();
    out.sort_by_key(|(_, _, g)| g != "Local (Ollama)"); // stable: keeps each group's order
    for p in crate::providers::usable().into_iter().filter(|p| p.name != "ollama") {
        let Ok(models) = crate::providers::models(&p) else { continue };
        let group = match p.name.as_str() {
            "chatgpt" => "ChatGPT (your plan)".to_string(),
            n => format!("{n}{}", if p.local { " (local)" } else { "" }),
        };
        for mi in models {
            let v = crate::providers::display(&p.name, &mi.id);
            let price = if mi.price_in > 0.0 { format!(" · ${:.2}/${:.2} per M", mi.price_in, mi.price_out) } else { String::new() };
            out.push((v, format!("{}{}{price}", mi.id, k(mi.ctx)), group.clone()));
        }
    }
    // recently used models first, under their own group
    let mut top: Vec<(String, String, String)> = crate::hub::recent_models().iter()
        .filter_map(|r| out.iter().position(|(v, _, _)| v == r).map(|i| out.remove(i)))
        .map(|(v, l, _)| (v, l, "Recent".to_string())).collect();
    top.extend(out);
    top
}

pub fn emitter(tx: Sender<Ui>) -> crate::hub::Emit {
    let tx = std::sync::Mutex::new(tx);
    Box::new(move |name: &str, ev: Event| {
        let _ = lock(&tx).send(Ui::Hub(name.to_string(), ev));
    })
}

static KEYS_PAUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether an idle screen is due a redraw: something on the team changed, or the times it shows
/// ("3m ago") have moved on.
fn tick_due(gen: u64, seen: u64, running: bool, since: Duration) -> bool {
    gen != seen || (running && since >= Duration::from_secs(30))
}

pub fn run(hub: Arc<Hub>, tx: Sender<Ui>, rx: Receiver<Ui>) -> std::io::Result<()> {
    let mut term = ratatui::init();
    let _ = execute!(std::io::stdout(), event::EnableBracketedPaste, event::EnableFocusChange);
    if hub.cfg.mouse {
        let _ = execute!(std::io::stdout(), event::EnableMouseCapture);
    }
    let side_tx = tx.clone();
    std::thread::spawn(move || loop {
        // paused while a terminal step (team setup) owns stdin, or it would eat the user's keys
        if KEYS_PAUSED.load(std::sync::atomic::Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(30));
            continue;
        }
        match event::poll(std::time::Duration::from_millis(30)) {
            Ok(false) => continue,
            Ok(true) => match event::read() {
                Ok(ev) => if tx.send(Ui::Term(ev)).is_err() { break },
                Err(_) => break,
            },
            Err(_) => break,
        }
    });
    let mut app = App::blank(hub.clone());
    app.tx = Some(side_tx);
    for n in hub.names() {
        app.load_view(&n);
    }
    if let Some(n) = hub.names().first() {
        app.set_active(n);
    }
    // presence comes back on in every team project you have tabs in; the one on screen last
    let mut done: Vec<std::path::PathBuf> = vec![];
    let active = app.active.clone();
    for n in hub.names().into_iter().filter(|n| *n != active).chain(std::iter::once(active.clone())) {
        let Some(cwd) = hub.get(&n).map(|m| m.cwd()) else { continue };
        let root = crate::teamview::project_root(&cwd);
        if done.contains(&root) || !crate::team::enabled_for(&cwd) { continue }
        done.push(root);
        match app.start_team_in(&n) {
            Ok(s) => if team_ui() { app.note(&n, s) },
            Err(e) => app.err(&n, format!("team presence: {e}")),
        }
    }
    // started outside every team project: the last one used stays connected in the background
    if done.is_empty() {
        if let Some(p) = recent_projects().into_iter().map(|(p, _)| p).find(|p| p.is_dir() && crate::team::enabled_for(p)) {
            let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            match app.start_team_at(p.clone(), &active, true) {
                Ok(_) => { app.last_team = p; if team_ui() { app.note(&active, format!("team {name} · {} to open", ctrl_key(']'))) } }
                Err(e) => app.err(&active, format!("team presence: {e}")),
            }
        }
    }
    app.project = std::path::PathBuf::new(); // so the team on screen follows the active tab
    app.set_active(&active);
    // the home folder is never a project (teamsetup::not_a_project): say so, it isn't refused
    if hub.get(&active).is_some_and(|m| crate::teamsetup::not_a_project(&m.cwd()).is_err()) {
        app.note(&active, "working in your home folder: commands can change everything in it but the protected and secret paths. Open a project folder with Ctrl+P");
    }
    if team_ui() && !app.in_team_space() { app.flip_space() }
    if team_ui() && app.in_team_space() && app.team_view.is_none() { app.open_map() }
    #[cfg(windows)]
    if crate::sandbox::enabled(&hub.cfg) {
        if let Some(s) = crate::sandbox_windows::offer_once() { app.note(&active, s) }
    }
    let mut links = crate::osc8::Links::default();
    let links_on = crate::osc8::enabled();
    let mut links_area = Rect::default();
    let res = 'run: loop {
        match term.draw(|f| app.draw(f)) {
            Err(e) => break Err(e),
            // paths and URLs on screen become clickable (OSC 8), after the frame is out
            Ok(done) if links_on => {
                if done.area != links_area {
                    links.reset();
                    links_area = done.area;
                }
                let cwd = app.hub.get(&app.active).map(|m| m.cwd()).unwrap_or_default();
                let _ = links.paint(done.buffer, &cwd, &mut std::io::stdout());
            }
            Ok(_) => {}
        }
        let drawn = Instant::now();
        // the map and a working tab's spinner animate, so they redraw on a timer; otherwise wait for something to happen
        if app.map.is_some() || app.busy() {
            // the spinner needs ~10 frames a second, not the map's 20
            match rx.recv_timeout(if app.map.is_some() { FRAME * 3 } else { Duration::from_millis(100) }) {
                Ok(x) => app.handle(x),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => break Ok(()),
            }
        } else {
            // nothing to do but look at the team now and then: what it changed by itself doesn't
            // redraw otherwise (a focus ending, someone going offline, an error). At most once a second
            loop {
                match rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(x) => { app.handle(x); break }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => if app.team_tick() { app.hub.changed() },
                    Err(_) => break 'run Ok(()),
                }
            }
        }
        // at most one frame per FRAME: a fast stream is batched, not drawn token by token
        loop {
            let left = FRAME.saturating_sub(drawn.elapsed());
            match if left.is_zero() { rx.try_recv().map_err(|_| ()) } else { rx.recv_timeout(left).map_err(|_| ()) } {
                Ok(x) => app.handle(x),
                Err(()) => break,
            }
        }
        if app.outside.as_ref().is_some_and(|s| s.first().is_some_and(|k| k == "edit")) {
            // /memory edit: the user's editor on one memory file, then back
            let path = std::path::PathBuf::from(app.outside.take().and_then(|mut s| s.pop()).unwrap_or_default());
            KEYS_PAUSED.store(true, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(80));
            let _ = execute!(std::io::stdout(), event::DisableBracketedPaste, event::DisableMouseCapture, event::DisableFocusChange);
            let _ = ratatui::try_restore(); // never prints: the terminal may be gone
            let editor = std::env::var("VISUAL").or_else(|_| std::env::var("EDITOR")).unwrap_or_else(|_| if cfg!(windows) { "notepad".into() } else { "vi".into() });
            let mut words = editor.split_whitespace();
            let ran = std::process::Command::new(words.next().unwrap_or("vi")).args(words).arg(&path).status();
            term = ratatui::init();
            KEYS_PAUSED.store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = execute!(std::io::stdout(), event::EnableBracketedPaste, event::EnableFocusChange);
            if app.hub.cfg.mouse { let _ = execute!(std::io::stdout(), event::EnableMouseCapture); }
            let _ = term.clear();
            links.reset();
            if let Some(d) = path.parent() { crate::memory::reindex(d) }
            let a = app.active.clone();
            match ran {
                Ok(_) => app.note(&a, format!("saved {}", path.display())),
                Err(e) => app.err(&a, format!("couldn't run {editor}: {e}")),
            }
        }
        if let Some(mut step) = app.outside.take() {
            let kind = if step.is_empty() { String::new() } else { step.remove(0) };
            // hand the terminal to the guided team setup, then take it back
            KEYS_PAUSED.store(true, std::sync::atomic::Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(80)); // let an in-flight poll finish
            let _ = execute!(std::io::stdout(), event::DisableBracketedPaste, event::DisableMouseCapture, event::DisableFocusChange);
            let _ = ratatui::try_restore(); // never prints: the terminal may be gone
            let cwd = app.hub.get(&app.active).map(|m| m.cwd()).unwrap_or_default();
            let prev = std::env::current_dir().ok();
            let _ = std::env::set_current_dir(&cwd);
            println!("\n— qh team setup —\n");
            // no "press Enter" here: qh's key reader can swallow it and leave you stuck
            let res = if kind == "join" {
                crate::teamsetup::join_inner(step.first().map(String::as_str).unwrap_or(""), step.get(1).map(String::as_str)).map(|dir| {
                    // work in the downloaded project from now on
                    if let Some(m) = app.hub.get(&app.active) { *lock(&m.cwd) = dir; }
                    app.hub.save();
                })
            } else {
                crate::teamsetup::create_inner(&step)
            };
            let ok = res.is_ok();
            if let Some(p) = prev { let _ = std::env::set_current_dir(p); }
            term = ratatui::init();
            KEYS_PAUSED.store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = execute!(std::io::stdout(), event::EnableBracketedPaste, event::EnableFocusChange);
            if app.hub.cfg.mouse { let _ = execute!(std::io::stdout(), event::EnableMouseCapture); }
            let _ = term.clear();
            links.reset();
            let a = app.active.clone();
            if let Err(e) = &res { app.err(&a, format!("team setup: {e}")) }
            if ok && !crate::team::running() {
                match app.start_team() {
                    Ok(s) => app.note(&a, s),
                    Err(e) => app.err(&a, format!("team mode: {e}")),
                }
            }
        }
        if app.quit {
            break Ok(());
        }
    };
    let _ = execute!(std::io::stdout(), event::DisableBracketedPaste, event::DisableMouseCapture, event::DisableFocusChange);
    let _ = ratatui::try_restore(); // never prints: the terminal may be gone
    crate::team::stop_and_flush(); // tell teammates we left
    res
}

pub fn suggest_rule(tool: &str, a: &Value, rules: &[String]) -> String {
    if tool == "network" {
        return format!("net:{}", a["host"].as_str().unwrap_or(""));
    }
    if tool == "bash" {
        let cmd = a["cmd"].as_str().unwrap_or("");
        if tools::dangerous(cmd) {
            return String::new();
        }
        // One rule per part of the chain that isn't already covered, joined with ", ".
        let Some(segs) = tools::segments(cmd) else { return String::new() };
        let mut out: Vec<String> = vec![];
        for seg in segs.iter().filter(|s| !crate::engine::seg_ok(rules, s)) {
            let w: Vec<&str> = seg.split_whitespace().collect();
            let r = match w.as_slice() {
                [] => continue,
                ["git", sub, ..] => format!("git {sub}*"),
                [first, ..] => format!("{first}*"),
            };
            if !out.contains(&r) {
                out.push(r);
            }
        }
        return out.join(", ");
    }
    let path = a["path"].as_str().unwrap_or("");
    match std::path::Path::new(path).parent().map(|p| p.display().to_string()) {
        Some(d) if !d.is_empty() && d != "." => format!("{tool}:{d}/*"),
        _ => format!("{tool}:*"),
    }
}

/// `@path` attaches that file's contents (capped) to the message; `@login` of a teammate tells
/// the model who that is, what they're on, and how to hand them their part.
fn expand_mentions(line: &str) -> String {
    let mut out = line.to_string();
    let people = crate::team::people();
    let mut named: Vec<String> = vec![];
    for w in line.split_whitespace().filter_map(|w| w.strip_prefix('@')) {
        let login = w.trim_end_matches(|c: char| !(c.is_alphanumeric() || c == '-' || c == '_'));
        let hit = if !w.contains(['/', '\\']) && !login.is_empty() {
            crate::team::resolve_name(login).ok().and_then(|who| people.iter().find(|p| p.0 == who))
        } else { None };
        if let Some((who, _, seen, sessions, role)) = hit {
            if !named.contains(who) {
                named.push(who.clone());
                out += &format!("\n\n<teammate login=\"{who}\" role=\"{role}\" status=\"{seen}\" sessions=\"{}\">\n\
{who} is another person on this team, with their own qh agent on their own machine. Work the user gives to {who} is theirs: \
don't do it yourself. Agree the shared parts first (API routes, data shapes, file layout), then send {who} their part with \
tell_team, and use ask_team for questions about what they own. {}\n</teammate>", sessions.join(","), crate::hub::TEAM_FILES);
            }
            continue;
        }
        let p = if let Some(r) = w.strip_prefix("~/") { crate::config::home().join(r) } else { w.into() };
        if let Ok(body) = std::fs::read(&p) {
            let body = String::from_utf8_lossy(&body);
            let body: String = if body.chars().count() > 6000 { body.chars().take(6000).collect::<String>() + "\n…truncated" } else { body.into() };
            out += &format!("\n\n<file path=\"{}\">\n{body}\n</file>", p.display());
        }
    }
    out
}

/// Paths shown short: relative to the working directory, or ~ for home.
fn short_path(p: &str) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    let home = crate::config::home();
    let path = std::path::Path::new(p);
    if let Ok(r) = path.strip_prefix(&cwd) {
        return r.display().to_string();
    }
    match path.strip_prefix(&home) {
        Ok(r) if !home.as_os_str().is_empty() => format!("~/{}", r.display()),
        _ => p.to_string(),
    }
}

/// One readable line per tool call: the argument that matters, not raw JSON.
pub fn tool_title(tool: &str, a: &Value) -> String {
    let s = |k: &str| a[k].as_str().unwrap_or("").to_string();
    let one = |t: String, n: usize| clip(t.lines().next().unwrap_or(""), n);
    let size = |n: usize| if n >= 1000 { format!("{:.1}k chars", n as f64 / 1000.0) } else { format!("{n} chars") };
    match tool {
        "read_file" => {
            let range = match (a["start"].as_i64(), a["end"].as_i64()) {
                (Some(x), Some(y)) => format!(" L{x}-{y}"),
                (Some(x), None) if x > 1 => format!(" L{x}-"),
                _ => String::new(),
            };
            format!("▤ read {}{range}", short_path(&s("path")))
        }
        "write_file" => format!("✚ write {} ({})", short_path(&s("path")), size(s("content").chars().count())),
        "edit_file" => {
            let (o, n) = edit_counts(&s("old"), &s("new"));
            let what = match (o, n) { (0, n) => format!("+{n}"), (o, 0) => format!("−{o}"), (o, n) => format!("−{o} +{n}") };
            format!("✎ edit {} ({what} line{})", short_path(&s("path")), if o.max(n) == 1 { "" } else { "s" })
        }
        "bash" => format!("❯ {}", one(s("cmd"), 100)),
        "grep" => format!("⌕ grep {} {}", s("pattern"), short_path(&s("path"))),
        "find_references" => format!("⌕ references to {}", s("name")),
        "rename_symbol" => format!("⇄ rename {} → {}", s("old"), s("new")),
        "remember" => format!("✱ remember {}", one(s("fact"), 80)),
        "web_search" => format!("⌕ search {}", one(s("query"), 90)),
        "ask_model" => format!("⇆ ask {} {}", s("model"), one(s("question"), 80)),
        "fetch" => format!("⇣ fetch {}", one(s("goal"), 90)),
        "web_fetch" | "browse" => format!("↗ {tool} {}", clip(&s("url"), 90)),
        "click" => format!("◉ click [{}]", a["ref"]),
        "type" => format!("⌨ type [{}] \"{}\"{}", a["ref"], one(s("text"), 60),
                          if a["submit"].as_bool() == Some(true) { " ⏎" } else { "" }),
        "select" => format!("▾ select [{}] {}", a["ref"], s("option")),
        "scroll" => format!("↕ scroll {}", if s("direction").is_empty() { "down".into() } else { s("direction") }),
        "back" | "screenshot" | "snapshot" | "list_sessions" => format!("· {tool}"),
        "send_message" => format!("→ {}: {}", s("to"), one(s("text"), 90)),
        "tell_team" => {
            let id = a["id"].as_u64().map(|n| n.to_string()).unwrap_or_else(|| s("id").trim_start_matches('#').to_string());
            match s("action").trim().to_lowercase().as_str() {
                "list" => {
                    let to = s("to");
                    let to = to.trim().trim_start_matches('@');
                    if to.is_empty() { "· team sent".into() } else { format!("· team sent @{to}") }
                }
                "amend" => format!("✎ amend #{id}: {}", one(s("text"), 80)),
                "cancel" | "withdraw" => format!("· withdraw #{id}"),
                "expire" => format!("· expire #{id}"),
                _ => format!("→ @{}: {}", s("to").trim_start_matches('@'), one(s("text"), 90)),
            }
        }
        "read_team_file" => format!("▤ @{}:{}", s("to").trim_start_matches('@'), s("path")),
        "qh_status" => "· status".to_string(),
        "promise" => format!("⚑ counts on {}: {}", s("name"), one(s("text"), 80)),
        "list_team_files" => format!("▤ @{} changed files", s("to").trim_start_matches('@')),
        "ask" => format!("? {}: {}", s("to"), one(s("question"), 90)),
        "spawn" => format!("+ spawn {}: {}", s("name"), one(s("task"), 80)),
        "read_session" => format!("▤ read session {}", s("name")),
        _ => {
            let kv: Vec<String> = a.as_object().into_iter().flatten()
                .map(|(k, v)| format!("{k}={}", v.as_str().map(String::from).unwrap_or_else(|| v.to_string()))).collect();
            format!("• {tool} {}", one(kv.join(" "), 90))
        }
    }
}

/// Tabs and control characters have no cell width, so the terminal and ratatui disagree on
/// where text ends and stale characters stay on screen. Expand tabs, drop the rest.
fn clean(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\t' => out.push_str("    "),
            c if c.is_control() && c != '\n' => {}
            c => out.push(c),
        }
    }
    out
}

fn clip(s: &str, n: usize) -> String {
    let s = &clean(s);
    let mut out: String = s.chars().take(n).collect();
    if s.chars().nth(n).is_some() {
        out.push('…');
    }
    out
}

impl App {
    fn blank(hub: Arc<Hub>) -> App {
        App {
            project: std::path::PathBuf::new(),
            hub, tx: None, views: HashMap::new(), side: None, next_side_id: 0, side_rect: Rect::default(), sel: None, screen: None, clocks: HashMap::new(), worker_end: HashMap::new(), queued: HashMap::new(), suggested: Arc::default(),
            active: String::new(), grid: false, recent: vec![],
            log: VecDeque::new(), show_log: false, replies: false, input: vec![], cur: 0, chips: vec![], hist: vec![], hist_i: 0,
            confirms: VecDeque::new(), picker: None, secret: None, map: None,
            tab_hits: vec![], body: Rect::default(), picker_rows: None, quit: false, sugg_sel: 0, team_view: None, tick_seen: 0, tick_at: Instant::now(), outside: None,
            last_personal: std::path::PathBuf::new(), last_team: std::path::PathBuf::new(), map_was_open: false, wt_hinted: false,
            notifier: Default::default(),
        }
    }

    fn view(&mut self, name: &str) -> &mut View {
        self.views.entry(name.to_string()).or_default()
    }

    /// A view starts with the last few exchanges of its saved history.
    fn load_view(&mut self, name: &str) {
        let Some(m) = self.hub.get(name) else { return };
        let msgs = lock(&m.msgs);
        let shown: Vec<&Value> = msgs.iter().skip(1)
            .filter(|x| matches!(context::role(x), "user" | "assistant") && !context::content(x).is_empty()).collect();
        let mut v = View::default();
        for x in &shown[shown.len().saturating_sub(10)..] {
            let c = context::content(x);
            if context::role(x) == "user" {
                if let Some(btw) = x.get("btw").filter(|b| !b.is_null()) {
                    let title = btw["title"].as_str().unwrap_or("btw").to_string();
                    let body = c.strip_prefix(SIDE_FORK_PREFIX).unwrap_or(c).to_string();
                    v.push(Item::Side { title, body, open: false });
                } else {
                    v.push(Item::User(clip(typed(c), 500)));
                }
            } else {
                v.push(Item::Reply(c.to_string()));
            }
        }
        drop(msgs);
        self.views.insert(name.to_string(), v);
    }

    /// Whether to redraw an idle screen (see `tick_due`).
    fn team_tick(&mut self) -> bool {
        let gen = crate::team::generation();
        if !tick_due(gen, self.tick_seen, crate::team::running(), self.tick_at.elapsed()) { return false }
        self.tick_seen = gen;
        self.tick_at = Instant::now();
        true
    }

    fn note(&mut self, name: &str, s: impl Into<String>) {
        let s = s.into();
        let v = self.view(name);
        // pressing a key again that only prints a note shouldn't stack copies
        if !matches!(v.items.back(), Some(Item::Note(last)) if *last == s) {
            v.push(Item::Note(s));
        }
    }

    fn err(&mut self, name: &str, s: impl Into<String>) {
        self.view(name).push(Item::Err(s.into()));
    }

    /// The tabs of the project on screen, in order.
    fn tabs(&self) -> Vec<String> {
        let all = self.hub.names();
        let mine: Vec<String> = all.iter().filter(|n| self.hub.get(n)
            .is_some_and(|m| crate::teamview::project_root(&m.cwd()) == self.project)).cloned().collect();
        if mine.is_empty() { all } else { mine }
    }

    fn set_active(&mut self, name: &str) {
        let Some(m) = self.hub.get(name) else { return };
        if self.side.as_ref().is_some_and(|s| s.tab != name) {
            self.close_side();
        }
        let root = crate::teamview::project_root(&m.cwd());
        if root != self.project {
            // the team room and status bar follow the project on screen
            if let Some((_, repo)) = crate::team::github_repo(&root) {
                if crate::team::running_for(&repo) { crate::team::set_current(&repo) } else { crate::team::set_current("") }
            } else {
                crate::team::set_current("");
            }
            remember_project(&root);
            if crate::team::enabled_for(&root) { self.last_team = root.clone() } else { self.last_personal = root.clone() }
            self.project = root;
        }
        self.active = name.to_string();
        self.recent.retain(|n| n != name);
        self.recent.insert(0, name.to_string());
        self.view(name).unread = false;
    }

    fn shown(&self) -> Vec<String> {
        let names = self.tabs();
        if !self.grid {
            return vec![self.active.clone()];
        }
        let pick: Vec<&String> = self.recent.iter().filter(|n| names.contains(n)).take(GRID_MAX).collect();
        names.into_iter().filter(|n| pick.contains(&n)).collect()
    }

    // ---- events -----------------------------------------------------------

    fn handle(&mut self, ui: Ui) {
        match ui {
            Ui::Hub(name, ev) => self.hub_event(name, ev),
            Ui::Side(id, ev) => self.side_event(id, ev),
            Ui::Term(TermEvent::Key(k)) if k.kind != KeyEventKind::Release => self.key(k),
            Ui::Term(TermEvent::Mouse(ev)) => self.mouse(ev),
            Ui::Term(TermEvent::Paste(s)) => {
                // keys go to the room while it's open, and so does a paste: its open box, or nowhere
                if let Some(tv) = self.team_view.as_mut() {
                    tv.paste(&s);
                    return;
                }
                if let Some(side) = self.side.as_mut().filter(|side| side.focused && self.picker.is_none() && self.map.is_none()) {
                    for c in s.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }) {
                        side.input.insert(side.cur, c);
                        side.cur += 1;
                    }
                    return;
                }
                let cwd = self.hub.get(&self.active).map(|m| m.cwd()).unwrap_or_default();
                if self.secret.is_none() {
                    if let Some(p) = crate::image::path_in(&s, &cwd) {
                        let p = p.display().to_string();
                        let all = vec![(p.clone(), "attach it as an image".to_string()), (format!("--text {s}"), "paste the path as text".to_string())];
                        self.picker = Some(picker("that's an image file: attach it?", "/image", all));
                        return;
                    }
                }
                for c in s.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }) {
                    self.input.insert(self.cur, c);
                    self.cur += 1;
                }
            }
            Ui::Term(TermEvent::FocusGained) => self.notifier.focused = Some(true),
            Ui::Term(TermEvent::FocusLost) => self.notifier.focused = Some(false),
            Ui::Term(_) => {}
        }
    }

    fn hub_event(&mut self, name: String, ev: Event) {
        if !name.is_empty() && name != self.active && !matches!(ev, Event::Changed | Event::Added | Event::Log(_)) {
            self.view(&name).unread = true;
        }
        let mode = crate::notify::mode(&self.hub.cfg.notify);
        let now = std::time::Instant::now();
        match &ev {
            Event::Token(_) | Event::ToolCall { .. } | Event::ToolResult { .. } => self.notifier.activity(&name, now),
            Event::Done { .. } if self.notifier.done(mode, &name, now) => crate::notify::send(mode, &format!("qh: {name} finished")),
            Event::Confirm { .. } if self.notifier.confirm(mode, &name, now) => crate::notify::send(mode, &format!("qh: {name} needs your OK")),
            _ => {}
        }
        // team events (requests, pings, direct messages, answers): one notification each
        for t in crate::team::take_alerts() {
            if self.notifier.team_event(mode) { crate::notify::send(mode, &t) }
        }
        self.tick_clock(&name, &ev);
        match ev {
            Event::Token(t) => {
                let v = self.view(&name);
                // a /command typed meanwhile adds lines below the reply; the reply still grows in place
                let streaming = v.streaming;
                match v.items.iter_mut().rev().find(|i| matches!(i, Item::Reply(_))) {
                    Some(Item::Reply(s)) if streaming => s.push_str(&t),
                    _ => {
                        v.push(Item::Reply(t));
                        v.streaming = true;
                    }
                }
            }
            Event::ToolCall { name: tool, args } => {
                let a = args.to_string();
                if matches!(tool.as_str(), "send_message" | "ask" | "spawn") {
                    let to = args["to"].as_str().or(args["name"].as_str()).unwrap_or("");
                    let text = ["text", "question", "task"].iter().find_map(|k| args[*k].as_str()).unwrap_or("");
                    self.log_line(format!("{name} → {to}: {text}"));
                }
                // with routing on, each step says which model handled it
                let mut title = tool_title(&tool, &args);
                if !self.hub.cfg.fetch_model.is_empty() {
                    let by = if tool == "fetch" { self.hub.cfg.fetch_model.clone() } else {
                        self.hub.get(&name).map(|m| { let s = lock(&m.set); crate::providers::display(&s.provider, &s.model) }).unwrap_or_default()
                    };
                    title = format!("[{by}] {title}");
                }
                let v = self.view(&name);
                v.streaming = false;
                // edits show their diff straight away (Ctrl+O folds it); other tools start folded
                let open = matches!(tool.as_str(), "edit_file" | "write_file");
                v.push(Item::Tool { title, args: a, result: String::new(), open });
            }
            Event::ToolResult { name: tool, result } => {
                // a turn's calls are listed together and their results arrive in the same order,
                // so the result belongs to the earliest unanswered call in the trailing run of tool lines
                let v = self.view(&name);
                // notes can land mid-run (an auto-approval, a hint): they don't end it
                let run = v.items.iter().rev().take_while(|i| matches!(i, Item::Tool { .. } | Item::Note(_))).count();
                let start = v.items.len() - run;
                if let Some(Item::Tool { title, result: r, args, .. }) = v.items.iter_mut().skip(start)
                    .find(|i| matches!(i, Item::Tool { result, .. } if result.is_empty())) {
                    let mut hint = result_hint(&tool, &result);
                    if hint == "done" && tool == "edit_file" { hint = edit_summary(args) }
                    title.push_str(&format!("{HINT}{hint}"));
                    *r = if result.is_empty() { " ".into() } else { clip(&result, 4000) };
                    if tool == "edit_file" { edit_line(args, &result) }
                }
                self.worktree_hint(&name);
            }
            Event::Verify { cmd, ok, secs, tail } => {
                let last = tail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("");
                let msg = if ok { format!("✓ check passed: {cmd} ({secs:.1} s)") } else { format!("✗ check failed: {cmd} ({secs:.1} s): {}", clip(last, 100)) };
                self.note(&name, msg)
            }
            Event::Compact { stage, before, after } => self.note(&name, format!("compacted ({stage}): ≈{before} → ≈{after} tokens")),
            Event::Notice(t) => {
                self.view(&name).streaming = false;
                self.note(&name, t)
            }
            Event::Done { .. } => {
                self.view(&name).streaming = false;
                self.flush_queued(&name);
                self.make_suggestion(&name);
            }
            Event::Confirm { tool, args, reply, cwd, warn, guard } => {
                let rules = self.hub.get(&name).map(|m| lock(&m.set).allow.clone()).unwrap_or_default();
                let rule = if tool == "budget" { "budget".to_string() } else if tool == "review_hold" { "handoff".to_string() } else if guard && tool != "network" { String::new() } else { suggest_rule(&tool, &args, &rules) };
                self.confirms.push_back(Confirm { session: name, tool, args, rule, reply, cwd, warn });
            }
            Event::Added => {
                if !self.views.contains_key(&name) {
                    self.load_view(&name);
                }
            }
            Event::Log(s) => self.log_line(s),
            Event::Remembered { action, scope, name: what, .. } => {
                let verb = match action.as_str() { "forgot" => "forgot", "proposed" => "proposed to the team", "declined" => "team note declined", _ => "remembered" };
                self.note(&name, format!("{verb}: {what} ({scope}) · /memory"))
            }
            Event::Changed => self.retake_teams(),
        }
    }

    fn side_event(&mut self, id: u64, ev: engine::SideEv) {
        let Some(s) = self.side.as_mut().filter(|s| s.id == id) else { return };
        match ev {
            engine::SideEv::Token(t) => {
                s.waiting = false;
                let streaming = s.view.streaming;
                match s.view.items.iter_mut().rev().find(|i| matches!(i, Item::Reply(_))) {
                    Some(Item::Reply(r)) if streaming => r.push_str(&t),
                    _ => {
                        s.view.push(Item::Reply(t));
                        s.view.streaming = true;
                    }
                }
            }
            engine::SideEv::Tool { tool, mut title, args, result } => {
                s.waiting = false;
                s.view.streaming = false;
                let first = result_hint(&tool, &result);
                if !first.is_empty() {
                    title.push_str(&format!("{HINT}{first}"));
                }
                let res = if result.is_empty() { " ".into() } else { clip(&result, 4000) };
                s.view.push(Item::Tool { title, args, result: res, open: false });
            }
            engine::SideEv::Waiting => s.waiting = true,
            engine::SideEv::Err(e) => {
                s.waiting = false;
                s.view.streaming = false;
                s.view.push(Item::Err(e));
            }
            engine::SideEv::Done(msgs) => {
                s.msgs = msgs;
                s.running = false;
                s.waiting = false;
                s.view.streaming = false;
            }
        }
    }

    fn open_btw_picker(&mut self) {
        let a = self.active.clone();
        let all: Vec<(String, String, String)> = self.views.get(&a).map(|v| {
            v.items.iter().enumerate().rev().filter_map(|(i, it)| {
                let (text, group) = match it {
                    Item::User(s) if !s.trim().is_empty() => (s.as_str(), "you"),
                    Item::Reply(s) if !s.trim().is_empty() => (s.as_str(), "reply"),
                    _ => return None,
                };
                Some((format!("@{i}"), clip(&first_line(text), 70), group.to_string()))
            }).take(40).collect()
        }).unwrap_or_default();
        if all.is_empty() {
            return self.note(&a, "nothing in this chat yet for a side chat");
        }
        self.picker = Some(Picker { title: "side chat on…", cmd: "/btw".into(), all, filter: String::new(), sel: 0, cur: String::new() });
    }

    fn open_fork_picker(&mut self) {
        let a = self.active.clone();
        let Some(m) = self.hub.get(&a) else { return };
        let msgs = lock(&m.msgs).clone();
        let ckpt_turns = lock(&m.turn).ckpt.turns();
        let mut all: Vec<(String, String, String)> = vec![
            ("@end".to_string(), "now (end of chat)".to_string(), String::new()),
        ];
        // count user messages before each index so we know which checkpoint turns happened after it
        let mut users_before = vec![0usize; msgs.len()];
        let mut seen_users = 0usize;
        for (i, x) in msgs.iter().enumerate() {
            users_before[i] = seen_users;
            if context::role(x) == "user" {
                seen_users += 1;
            }
        }
        let mut count = 0usize;
        for i in (1..msgs.len()).rev() {
            let x = &msgs[i];
            let r = context::role(x);
            if !matches!(r, "user" | "assistant") { continue; }
            let raw = context::content(x);
            let text = x.get("btw").and_then(|b| b["title"].as_str()).unwrap_or(raw);
            if text.trim().is_empty() { continue; }
            let who = if r == "user" { "you" } else { "reply" };
            let after = users_before[i];
            let mut changed: Vec<&str> = vec![];
            for (t, _, files) in &ckpt_turns {
                if *t >= after {
                    for f in files {
                        if !changed.contains(&f.as_str()) { changed.push(f.as_str()); }
                    }
                }
            }
            let suffix = if changed.is_empty() {
                String::new()
            } else {
                format!(" · {} file{} changed after", changed.len(), if changed.len() == 1 { "" } else { "s" })
            };
            let max = if suffix.is_empty() { 62 } else { 38 };
            let label = format!("{who}: {}{suffix}", clip(&first_line(text), max));
            all.push((format!("@{i}"), label, "earlier messages".to_string()));
            count += 1;
            if count >= 40 { break; }
        }
        self.picker = Some(Picker { title: "fork session at…", cmd: "/fork".into(), all, filter: String::new(), sel: 0, cur: String::new() });
    }

    fn open_side(&mut self, anchor_text: String, initial: Option<&str>) {
        let a = self.active.clone();
        let Some(m) = self.hub.get(&a) else { return };
        let mut msgs = lock(&m.msgs).clone();
        engine::repair(&mut msgs);
        let quoted: String = anchor_text.chars().take(4000).collect();
        msgs.push(json!({
            "role": "user",
            "content": format!(
                "[side chat] The user is asking a side question about this earlier message. \
                Answer it; you only have read-only tools here and nothing you say is added to the main chat.\n\n> {quoted}"
            )
        }));
        self.next_side_id += 1;
        let id = self.next_side_id;
        self.side = Some(SidePane {
            id,
            tab: a,
            anchor: clean(&first_line(&anchor_text)),
            msgs,
            view: View::default(),
            input: vec![],
            cur: 0,
            running: false,
            waiting: false,
            cancel: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            focused: true,
        });
        if let Some(q) = initial {
            self.send_side(q.to_string());
        }
    }

    fn send_side(&mut self, line: String) {
        let line = line.trim().to_string();
        if line.is_empty() {
            return;
        }
        let Some(s) = self.side.as_mut() else { return };
        if s.running {
            return;
        }
        let Some(m) = self.hub.get(&s.tab) else { return };
        s.view.scroll = 0;
        s.view.push(Item::User(line.clone()));
        s.msgs.push(json!({"role": "user", "content": line}));
        let Some(tx) = self.tx.clone() else { return };
        s.running = true;
        s.waiting = false;
        s.cancel.store(false, std::sync::atomic::Ordering::Relaxed);
        let (hub, mut msgs, cancel, id) = (self.hub.clone(), s.msgs.clone(), s.cancel.clone(), s.id);
        std::thread::Builder::new().name("qh-side".into()).spawn(move || {
            engine::side_turn(&hub, &m, &mut msgs, &cancel, |ev| {
                let _ = tx.send(Ui::Side(id, ev));
            });
        }).expect("spawn side thread");
    }

    fn close_side(&mut self) {
        if let Some(s) = self.side.take() {
            s.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn fork_side(&mut self) {
        let Some(s) = self.side.take() else { return };
        s.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        let (k, body) = format_side_qa(&s.view.items);
        if k == 0 {
            return;
        }
        let anchor = if s.anchor.is_empty() { "chat".into() } else { clip(&s.anchor, 50) };
        let title = format!("btw: {anchor} · {k} question{}", if k == 1 { "" } else { "s" });
        self.view(&s.tab).push(Item::Side { title: title.clone(), body: body.clone(), open: false });
        if let Some(m) = self.hub.get(&s.tab) {
            let msg = json!({
                "role": "user",
                "content": format!("{SIDE_FORK_PREFIX}{body}"),
                "btw": {"title": title},
            });
            self.hub.push_context(&m, msg);
        }
    }

    fn side_key(&mut self, k: KeyEvent) {
        let (ctrl, alt, shift) = (k.modifiers.contains(Mods::CONTROL), k.modifiers.contains(Mods::ALT), k.modifiers.contains(Mods::SHIFT));
        match k.code {
            KeyCode::Char('q') | KeyCode::Char('c') if ctrl => {
                self.close_side();
                self.quit = true;
            }
            KeyCode::Char('y') if ctrl => {
                if let Some(s) = self.side.as_mut() {
                    s.focused = false;
                }
            }
            KeyCode::Char('f') if ctrl => self.fork_side(),
            KeyCode::Esc => {
                let cancel_only = self.side.as_ref()
                    .is_some_and(|s| s.running && !s.cancel.swap(true, std::sync::atomic::Ordering::Relaxed));
                if !cancel_only {
                    self.close_side();
                }
            }
            KeyCode::Char('o') if ctrl => {
                if let Some(s) = self.side.as_mut() {
                    if let Some(Item::Tool { open, .. }) = s.view.items.iter_mut().rev().find(|i| matches!(i, Item::Tool { .. })) {
                        *open = !*open;
                    }
                }
            }
            KeyCode::Char('u') if ctrl => {
                if let Some(s) = self.side.as_mut() {
                    s.input.drain(..s.cur);
                    s.cur = 0;
                }
            }
            KeyCode::Char('a') if ctrl => {
                if let Some(s) = self.side.as_mut() { s.cur = 0; }
            }
            KeyCode::Char('e') if ctrl => {
                if let Some(s) = self.side.as_mut() { s.cur = s.input.len(); }
            }
            KeyCode::Char('b') if alt => {
                if let Some(s) = self.side.as_mut() { s.cur = word_left(&s.input, s.cur); }
            }
            KeyCode::Char('f') if alt => {
                if let Some(s) = self.side.as_mut() { s.cur = word_right(&s.input, s.cur); }
            }
            KeyCode::Up | KeyCode::Down if shift => {
                if let Some(s) = self.side.as_mut() {
                    s.view.scroll = if k.code == KeyCode::Up { s.view.scroll + 3 } else { s.view.scroll.saturating_sub(3) };
                }
            }
            KeyCode::PageUp => {
                if let Some(s) = self.side.as_mut() { s.view.scroll += 15; }
            }
            KeyCode::PageDown => {
                if let Some(s) = self.side.as_mut() { s.view.scroll = s.view.scroll.saturating_sub(15); }
            }
            KeyCode::Enter => {
                let line = match self.side.as_mut() {
                    Some(s) if s.running => {
                        if !matches!(s.view.items.back(), Some(Item::Note(t)) if t.starts_with("wait")) {
                            s.view.push(Item::Note("wait for the reply to finish (Esc cancels)".into()));
                        }
                        return;
                    }
                    Some(s) => {
                        let line: String = s.input.drain(..).collect();
                        s.cur = 0;
                        line
                    }
                    None => return,
                };
                self.send_side(line);
            }
            KeyCode::Backspace => {
                if let Some(s) = self.side.as_mut() {
                    if s.cur > 0 {
                        s.cur -= 1;
                        s.input.remove(s.cur);
                    }
                }
            }
            KeyCode::Delete => {
                if let Some(s) = self.side.as_mut() {
                    if s.cur < s.input.len() {
                        s.input.remove(s.cur);
                    }
                }
            }
            KeyCode::Left if !ctrl && !alt && !shift => {
                if let Some(s) = self.side.as_mut() { s.cur = s.cur.saturating_sub(1); }
            }
            KeyCode::Right if !ctrl && !alt && !shift => {
                if let Some(s) = self.side.as_mut() { s.cur = (s.cur + 1).min(s.input.len()); }
            }
            KeyCode::Home => {
                if let Some(s) = self.side.as_mut() { s.cur = 0; }
            }
            KeyCode::End => {
                if let Some(s) = self.side.as_mut() { s.cur = s.input.len(); }
            }
            KeyCode::Char(c) if ctrl == alt => {
                if let Some(s) = self.side.as_mut() {
                    s.input.insert(s.cur, c);
                    s.cur += 1;
                }
            }
            _ => {}
        }
    }

    /// `qh team` closed after taking the team over from this window: connect it again, so holds
    /// and claims work in its tabs.
    fn retake_teams(&mut self) {
        for repo in crate::team::take_retake() {
            let tab = self.hub.names().into_iter().find(|n| self.hub.get(n)
                .and_then(|m| crate::team::github_repo(&m.cwd())).is_some_and(|(_, r)| r == repo));
            let Some(tab) = tab else { continue };
            match self.start_team_in(&tab) {
                Ok(_) => self.note(&tab, format!("team {repo} connected here again (`qh team` closed)")),
                Err(e) => self.err(&tab, format!("team: {e}")),
            }
        }
    }

    /// Once per run: two plain tabs in one checkout have both edited files: suggest /worktree.
    fn worktree_hint(&mut self, name: &str) {
        if self.wt_hinted {
            return;
        }
        let edited = |n: &str| self.hub.get(n).filter(|m| !lock(&m.turn).changed.is_empty())
            .map(|m| m.cwd()).filter(|c| crate::worktree::info(c).is_none()).and_then(|c| crate::worktree::checkout(&c));
        let Some(root) = edited(name) else { return };
        if let Some(other) = self.hub.names().into_iter().find(|o| o != name && edited(o).as_ref() == Some(&root)) {
            self.wt_hinted = true;
            self.note(name, format!("{name} and {other} are both editing {}: /worktree gives this tab its own checkout and branch, /merge brings it back", root.display()));
        }
    }

    fn log_line(&mut self, s: String) {
        if self.log.len() >= 500 {
            self.log.pop_front();
        }
        self.log.push_back(s);
    }

    fn key(&mut self, k: KeyEvent) {
        // Ctrl+Q quits even with a question open: what was waiting is turned down, nothing runs
        if !self.confirms.is_empty() && k.code == KeyCode::Char('q') && k.modifiers.contains(Mods::CONTROL) {
            for c in self.confirms.drain(..) { let _ = c.reply.send(Answer::No); }
            self.quit = true;
            return;
        }
        if let Some(c) = self.confirms.front() {
            let ans = match k.code {
                KeyCode::Char('y') | KeyCode::Enter => Some(Answer::Yes),
                KeyCode::Char('a') if !c.rule.is_empty() && c.tool != "review_hold" => Some(Answer::Always(c.rule.clone())),
                KeyCode::Char('h') if c.tool == "review_hold" => Some(Answer::Always(c.rule.clone())),
                KeyCode::Char('n') | KeyCode::Esc => Some(Answer::No),
                _ => None,
            };
            if let Some(a) = ans {
                let c = self.confirms.pop_front().unwrap();
                let _ = c.reply.send(a);
            }
            return;
        }
        if let Some(tv) = self.team_view.as_mut() {
            let cwd = self.hub.get(&self.active).map(|m| m.cwd()).unwrap_or_default();
            if k.code == KeyCode::Char('q') && k.modifiers.contains(Mods::CONTROL) {
                self.quit = true;
                return;
            }
            // Ctrl+] too: input methods (fcitx, macOS input sources) often take Ctrl+Space.
            // Most terminals send Ctrl+] as 0x1D, which arrives as Ctrl+5.
            if matches!(k.code, KeyCode::Char(' ' | ']' | '5')) && k.modifiers.contains(Mods::CONTROL) {
                return self.flip_space();
            }
            // a session tab: Shift/Alt+←/→ leave the map for the sessions
            if k.modifiers.intersects(Mods::ALT | Mods::SHIFT) && matches!(k.code, KeyCode::Right | KeyCode::Left) {
                self.team_view = None;
                return;
            }
            let a = self.active.clone();
            match tv.key(k, &self.hub, &cwd) {
                crate::teamview::Act::None => {}
                crate::teamview::Act::Close => self.team_view = None,
                crate::teamview::Act::Open(s) => { self.team_view = None; self.set_active(&s) }
                crate::teamview::Act::Work(role, text) => {
                    self.team_view = None;
                    if let Some(m) = self.hub.get(&a) { self.hub.set_role(&m, &role) }
                    self.view(&a).push(Item::User(text.clone()));
                    self.hub.send(&a, &text, "user", 0, None);
                }
                crate::teamview::Act::Task(n, title) => {
                    self.team_view = None;
                    match self.start_task(&cwd, n, &title) {
                        Ok(name) => { self.load_view(&name); self.set_active(&name) }
                        Err(e) => self.err(&a, e),
                    }
                }
                crate::teamview::Act::Note(n) => {
                    if let Some(tv) = self.team_view.as_mut() { tv.flash = Some((n.clone(), false)) }
                    self.note(&a, n)
                }
                crate::teamview::Act::Err(e) => {
                    if let Some(tv) = self.team_view.as_mut() { tv.flash = Some((e.clone(), true)) }
                    self.err(&a, e)
                }
            }
            return;
        }
        if let Some(map) = self.map.as_mut() {
            let ids = map.ids(&self.hub);
            match k.code {
                KeyCode::Esc => self.map = None,
                KeyCode::Char('b') if k.modifiers.contains(Mods::CONTROL) => self.map = None,
                KeyCode::Up | KeyCode::BackTab => map.sel = map.sel.checked_sub(1).unwrap_or(ids.len().saturating_sub(1)),
                KeyCode::Down | KeyCode::Tab => map.sel = (map.sel + 1) % ids.len().max(1),
                KeyCode::Char('f') => map.files = !map.files,
                KeyCode::Enter => {
                    if let Some(id) = ids.get(map.sel).filter(|i| self.hub.get(i).is_some()).cloned() {
                        self.map = None;
                        self.set_active(&id);
                    }
                }
                KeyCode::Char('q') if k.modifiers.contains(Mods::CONTROL) => self.quit = true,
                _ => {}
            }
            return;
        }
        if let Some(p) = self.picker.as_mut() {
            let n = p.hits().len();
            match k.code {
                KeyCode::Esc => self.picker = None,
                KeyCode::Up => p.sel = p.sel.saturating_sub(1),
                KeyCode::Down => p.sel = (p.sel + 1).min(n.saturating_sub(1)),
                KeyCode::PageUp => p.sel = p.sel.saturating_sub(10),
                KeyCode::PageDown => p.sel = (p.sel + 10).min(n.saturating_sub(1)),
                KeyCode::Backspace => {
                    p.filter.pop();
                    p.sel = 0;
                }
                KeyCode::Char(c) if !k.modifiers.contains(Mods::CONTROL) => {
                    p.filter.push(c);
                    p.sel = 0;
                }
                KeyCode::Enter => {
                    let pick = p.hits().get(p.sel).map(|s| s.0.clone());
                    let cmd = p.cmd.clone();
                    self.picker = None;
                    if let Some(name) = pick {
                        if cmd == FILL {
                            self.input = name.chars().collect();
                            self.cur = self.input.len();
                        } else {
                            self.command(&format!("{cmd} {name}"));
                        }
                    }
                }
                _ => {}
            }
            return;
        }
        if self.side.as_ref().is_some_and(|s| s.focused) {
            self.side_key(k);
            return;
        }
        let (ctrl, alt, shift) = (k.modifiers.contains(Mods::CONTROL), k.modifiers.contains(Mods::ALT), k.modifiers.contains(Mods::SHIFT));
        // `/` autocomplete: ↑↓ choose, Tab fills in, Enter runs the highlighted command
        let sugg = self.suggestions();
        if !sugg.is_empty() {
            match k.code {
                KeyCode::Up => { self.sugg_sel = self.sugg_sel.checked_sub(1).unwrap_or(sugg.len() - 1); return }
                KeyCode::Down => { self.sugg_sel = (self.sugg_sel + 1) % sugg.len(); return }
                KeyCode::Tab => {
                    let c = &sugg[self.sugg_sel.min(sugg.len() - 1)].0;
                    self.input = match c.split_once('<') { Some((head, _)) => head.to_string(), None => format!("{c} ") }.chars().collect();
                    self.cur = self.input.len();
                    self.sugg_sel = 0;
                    return;
                }
                // Enter runs what's highlighted, so what you see is what runs; one that still
                // needs something typed (`<who>`) is filled in instead
                KeyCode::Enter => {
                    let c = sugg[self.sugg_sel.min(sugg.len() - 1)].0.clone();
                    if let Some((head, _)) = c.split_once('<') {
                        self.input = head.chars().collect();
                        self.cur = self.input.len();
                        self.sugg_sel = 0;
                        return;
                    }
                    self.input = c.chars().collect();
                    self.cur = self.input.len();
                }
                _ => {}
            }
        }
        if matches!(k.code, KeyCode::Char(_) | KeyCode::Backspace) {
            self.sugg_sel = 0;
        }
        match k.code {
            KeyCode::Char('q') | KeyCode::Char('c') if ctrl => {
                self.close_side();
                self.quit = true;
            }
            KeyCode::Char('x') if ctrl => {
                let a = self.active.clone();
                let running: Vec<(String, String)> = self.workers(&a).into_iter().filter(|w| w.1)
                    .map(|w| (w.0.clone(), format!("{}  {}", w.0, w.2))).collect();
                match running.len() {
                    0 => self.note(&a, "no workers running in this tab"),
                    1 => self.command(&format!("/stop {}", running[0].0)),
                    _ => self.picker = Some(picker("stop which worker?", "/stop", running)),
                }
            }
            KeyCode::Char('y') if ctrl => {
                if let Some(s) = self.side.as_mut() {
                    s.focused = true;
                } else {
                    self.open_btw_picker();
                }
            }
            KeyCode::Char('n') if ctrl => {
                let names = self.hub.names();
                let n = (2..).map(|i| format!("s{i}")).find(|n| !names.contains(n)).unwrap();
                self.command(&format!("/new {n}"));
            }
            KeyCode::Char('w') if ctrl => self.command("/close"),
            KeyCode::Char('g') if ctrl => self.grid = !self.grid,
            KeyCode::Char('b') if ctrl => self.map = Some(crate::map::Map::default()),
            KeyCode::Char('t') if ctrl => self.open_map(),
            KeyCode::Char(' ' | ']' | '5') if ctrl => self.flip_space(),
            KeyCode::Char('p') if ctrl => self.command("/project"),
            KeyCode::Char('k') if ctrl => self.picker = Some(palette()),
            // Tab on an empty input takes the greyed suggestion
            KeyCode::Tab if self.input.is_empty() => {
                if let Some(t) = self.suggestion() {
                    self.input = t.chars().collect();
                    self.cur = self.input.len();
                }
            }
            KeyCode::BackTab => {
                let m = self.hub.cycle_mode();
                let a = self.active.clone();
                self.note(&a, format!("mode: {m} — {}", crate::hub::mode_help(m)));
            }
            KeyCode::Char('l') if ctrl => self.show_log = !self.show_log,
            KeyCode::Char('r') if ctrl => self.replies = !self.replies,
            KeyCode::Char('o') if ctrl => {
                let a = self.active.clone();
                if let Some(Item::Tool { open, .. } | Item::Side { open, .. }) =
                    self.view(&a).items.iter_mut().rev().find(|i| matches!(i, Item::Tool { .. } | Item::Side { .. })) {
                    *open = !*open;
                }
            }
            KeyCode::Char('u') if ctrl => {
                self.input.drain(..self.cur);
                self.cur = 0;
            }
            KeyCode::Char('a') if ctrl => self.cur = 0,
            KeyCode::Char('v') if ctrl && self.secret.is_none() => {
                let a = self.active.clone();
                match crate::image::clipboard() {
                    Some(b) => match crate::image::encode(&b) {
                        Ok(img) => self.chips.push(img),
                        Err(e) => self.err(&a, e),
                    },
                    None => self.note(&a, "no image on the clipboard (Linux needs wl-paste or xclip); /image <path> attaches a file"),
                }
            }
            KeyCode::Char('e') if ctrl => self.cur = self.input.len(),
            KeyCode::Char(d @ '1'..='9') if alt || ctrl => {
                if let Some(n) = self.tabs().get(d as usize - '1' as usize) {
                    let n = n.clone();
                    self.set_active(&n);
                }
            }
            // Shift works everywhere; macOS takes Ctrl+←/→ for desktops and Terminal turns Option+←/→ into Alt+b/f
            KeyCode::Left | KeyCode::Right if alt || ctrl || shift => self.cycle(if k.code == KeyCode::Left { -1 } else { 1 }),
            KeyCode::Char('b') if alt => self.cur = word_left(&self.input, self.cur),
            KeyCode::Char('f') if alt => self.cur = word_right(&self.input, self.cur),
            // no PgUp/PgDn on a Mac keyboard, and Terminal keeps Fn+↑/↓ for itself
            KeyCode::Up | KeyCode::Down if shift => {
                let a = self.active.clone();
                let v = self.view(&a);
                v.scroll = if k.code == KeyCode::Up { v.scroll + 3 } else { v.scroll.saturating_sub(3) };
            }
            KeyCode::PageUp | KeyCode::PageDown if ctrl => self.cycle(if k.code == KeyCode::PageUp { -1 } else { 1 }),
            KeyCode::Esc if self.secret.is_some() => {
                self.secret = None;
                self.input.clear();
                self.cur = 0;
                let a = self.active.clone();
                self.note(&a, "key entry cancelled");
            }
            KeyCode::Esc => self.hub.interrupt(&self.active),
            KeyCode::PageUp => {
                let a = self.active.clone();
                self.view(&a).scroll += 15;
            }
            KeyCode::PageDown => {
                let a = self.active.clone();
                let v = self.view(&a);
                v.scroll = v.scroll.saturating_sub(15);
            }
            KeyCode::Enter if self.secret.is_some() => {
                let key: String = self.input.drain(..).collect();
                self.cur = 0;
                let name = self.secret.take().unwrap_or_default();
                let a = self.active.clone();
                if key.trim().is_empty() {
                    return self.note(&a, "no key entered");
                }
                let msg = match crate::providers::set_key(&name, &key).and_then(|_| crate::providers::test(&name)) {
                    Ok(n) => format!("✓ {name}: key saved (chmod 600), {n} models available. /model {name} to pick one"),
                    Err(e) => { let _ = crate::providers::remove_key(&name); format!("✗ {name}: {e} (not saved)") }
                };
                self.note(&a, msg);
            }
            KeyCode::Enter => {
                let line: String = self.input.drain(..).collect();
                self.cur = 0;
                let mut line = line.trim().to_string();
                if line.is_empty() && self.chips.is_empty() {
                    return;
                }
                if line.is_empty() {
                    line = "(see the attached image)".into();
                }
                self.hist.push(line.clone());
                self.hist_i = self.hist.len();
                let a = self.active.clone();
                self.view(&a).scroll = 0;
                if line.starts_with('/') {
                    // never echo an API key typed inline
                    let shown = match line.split_whitespace().collect::<Vec<_>>().as_slice() {
                        ["/provider" | "/providers", "add", name, _key, ..] => format!("/provider add {name} ••••••"),
                        _ => line.clone(),
                    };
                    self.view(&a).push(Item::Cmd(shown));
                    self.command(&line);
                } else {
                    self.send(&line);
                }
            }
            KeyCode::Up | KeyCode::Down if !self.hist.is_empty() => {
                self.hist_i = if k.code == KeyCode::Up { self.hist_i.saturating_sub(1) } else { (self.hist_i + 1).min(self.hist.len()) };
                self.input = self.hist.get(self.hist_i).map(|s| s.chars().collect()).unwrap_or_default();
                self.cur = self.input.len();
            }
            KeyCode::Backspace if self.input.is_empty() && !self.chips.is_empty() => {
                self.chips.pop();
            }
            KeyCode::Backspace if self.cur > 0 => {
                self.cur -= 1;
                self.input.remove(self.cur);
            }
            KeyCode::Delete if self.cur < self.input.len() => {
                self.input.remove(self.cur);
            }
            KeyCode::Left => self.cur = self.cur.saturating_sub(1),
            KeyCode::Right => self.cur = (self.cur + 1).min(self.input.len()),
            KeyCode::Home => self.cur = 0,
            KeyCode::End => self.cur = self.input.len(),
            // AltGr arrives as Ctrl+Alt; Alt alone is a shortcut, not text
            KeyCode::Char(c) if ctrl == alt => {
                self.input.insert(self.cur, c);
                self.cur += 1;
            }
            _ => {}
        }
    }

    fn cycle(&mut self, d: isize) {
        let names = self.tabs();
        if let Some(i) = names.iter().position(|n| *n == self.active) {
            let j = (i as isize + d).rem_euclid(names.len() as isize) as usize;
            let n = names[j].clone();
            self.set_active(&n);
        }
    }

    fn send(&mut self, line: &str) {
        let a = self.active.clone();
        let Some(m) = self.hub.get(&a) else { return };
        // mid-turn, your message waits under the turn's output, not above it
        let busy = lock(&m.ctl).running;
        if busy {
            self.queued.entry(a.clone()).or_default().push(line.to_string());
        } else {
            self.view(&a).push(Item::User(line.to_string()));
            self.start_clock(&a);
        }
        if !self.chips.is_empty() {
            let imgs = std::mem::take(&mut self.chips);
            let (provider, model) = { let s = lock(&m.set); (s.provider.clone(), s.model.clone()) };
            let n = imgs.len();
            crate::image::stage(&a, imgs);
            let what = if n == 1 { "1 image".to_string() } else { format!("{n} images") };
            if crate::image::likely_vision(&provider, &model) {
                self.note(&a, format!("+ {what}"));
            } else {
                self.note(&a, format!("+ {what} (sent anyway, but {model} may not read images)"));
            }
        }
        self.hub.send(&a, &expand_mentions(line), "user", 0, None);
    }

    /// Send `prompt` to the active tab but show `shown` as your message (a built-in /command's prompt).
    fn send_as(&mut self, shown: &str, prompt: &str) {
        let a = self.active.clone();
        let Some(m) = self.hub.get(&a) else { return };
        // the typed command's own echo goes: your message row says it
        if matches!(self.view(&a).items.back(), Some(Item::Cmd(_))) { self.view(&a).items.pop_back(); }
        if lock(&m.ctl).running {
            self.queued.entry(a.clone()).or_default().push(shown.to_string());
        } else {
            self.view(&a).push(Item::User(shown.to_string()));
            self.start_clock(&a);
        }
        // the command leads the message, so the chat, /rewind and a reload show what you typed
        self.hub.send(&a, &format!("{shown}\n\n{prompt}"), "user", 0, None);
    }

    /// `/rewind`: your messages, newest first, with how many files changed after each.
    fn open_rewind_picker(&mut self) {
        let a = self.active.clone();
        let Some(m) = self.hub.get(&a) else { return };
        let msgs = lock(&m.msgs).clone();
        let turns = lock(&m.turn).ckpt.turns();
        let users: Vec<String> = msgs.iter().filter(|x| context::role(x) == "user").map(|x| typed(context::content(x)).to_string()).collect();
        let mut all = vec![];
        for (n, text) in users.iter().enumerate().rev().take(40) {
            if text.trim().is_empty() { continue }
            let changed: usize = turns.iter().filter(|(t, _, _)| *t >= n).map(|(_, _, f)| f.len()).sum();
            let tail = if changed == 0 { String::new() } else { format!(" · {changed} file change{} undone", if changed == 1 { "" } else { "s" }) };
            all.push((n.to_string(), format!("{}{tail}", clip(&first_line(text), if tail.is_empty() { 70 } else { 46 })), String::new()));
        }
        if all.is_empty() {
            return self.note(&a, "nothing to rewind yet");
        }
        self.picker = Some(Picker { title: "rewind to before…", cmd: "/rewind".into(), all, filter: String::new(), sel: 0, cur: String::new() });
    }

    /// `/image <path>`; a secret path asks first, like a read_file of it would.
    fn attach(&mut self, a: &str, cwd: &std::path::Path, arg: &str) {
        if let Some(text) = arg.strip_prefix("--text ") {
            for c in text.chars().map(|c| if c == '\n' || c == '\r' { ' ' } else { c }) {
                self.input.insert(self.cur, c);
                self.cur += 1;
            }
            return;
        }
        let (sure, arg) = match arg.strip_prefix("--yes ") { Some(r) => (true, r.trim()), None => (false, arg) };
        if arg.is_empty() {
            return self.note(a, "/image <path>  attach a PNG, JPEG, WebP or GIF (up to 5 MB) to your next message; Ctrl+V pastes one from the clipboard");
        }
        let p = crate::tools::resolve(cwd, arg.trim_matches(|c| c == '\'' || c == '"'));
        if !sure {
            if let Some(why) = crate::sandbox::guard("read_file", &serde_json::json!({"path": p.display().to_string()}), cwd, cwd, &[], &self.hub.cfg) {
                // "no" first: a stray Enter must never send a key to a provider
                let all = vec![("--no".to_string(), "no, don't attach it".to_string()),
                               (format!("--yes {}", p.display()), format!("yes, send it to the model ({why})"))];
                self.picker = Some(picker("attach a secret file?", "/image", all));
                return;
            }
        }
        if arg == "--no" {
            return;
        }
        match crate::image::load(&p) {
            Ok(img) => self.chips.push(img),
            Err(e) => self.err(a, e),
        }
    }

    fn command(&mut self, line: &str) {
        let a = self.active.clone();
        let (cmd, arg) = line.split_once(' ').unwrap_or((line, ""));
        let arg = arg.trim();
        let Some(m) = self.hub.get(&a) else { return };
        let busy = lock(&m.ctl).running;
        match cmd {
            "/help" => self.note(&a, HELP),
            "/new" => {
                let wt = arg.split_whitespace().any(|w| w == "--worktree");
                let mut p = arg.split_whitespace().filter(|w| *w != "--worktree");
                let auto;
                let n = match p.next() {
                    Some(n) => n,
                    None if wt => {
                        let names = self.hub.names();
                        let main = crate::worktree::info(&m.cwd()).map(|w| w.main).or_else(|| crate::worktree::checkout(&m.cwd()));
                        auto = (1..).map(|i| format!("wt{i}")).find(|n| !names.contains(n)
                            && !main.as_ref().is_some_and(|d| d.join(crate::worktree::DIR).join(n).exists())).unwrap();
                        &auto
                    }
                    None => return self.err(&a, "usage: /new <name> [profile]  ·  /new --worktree [name]"),
                };
                let mut cwd = m.cwd();
                if wt {
                    if self.hub.get(n).is_some() {
                        return self.err(&a, format!("a tab named {n} already exists"));
                    }
                    match crate::worktree::create(&cwd, n) {
                        Ok(w) => cwd = w.path,
                        Err(e) => return self.err(&a, e),
                    }
                }
                match self.hub.add(n, p.next(), "", "", None, false, Some(cwd.clone())) {
                    Ok(_) => {
                        if !self.views.contains_key(n) {
                            self.load_view(n);
                        }
                        self.set_active(n);
                        if wt {
                            self.note(n, format!("worktree {} on qh/{n}; /merge brings it back", cwd.display()));
                        }
                    }
                    Err(e) => self.err(&a, e),
                }
            }
            "/fork" => match parse_fork(arg) {
                ForkArg::Pick => self.open_fork_picker(),
                ForkArg::Err(e) => self.err(&a, e),
                ForkArg::Run { upto, name } => {
                    let target = match name {
                        Some(n) => n.to_string(),
                        None => next_fork_name(&a, &self.hub.names()),
                    };
                    let changed_after: Vec<String> = match upto {
                        Some(i) => {
                            let after = {
                                let msgs = lock(&m.msgs);
                                (i < msgs.len()).then(|| msgs[..i].iter().filter(|x| context::role(x) == "user").count())
                            };
                            after.map(|t| lock(&m.turn).ckpt.files_since(t)).unwrap_or_default()
                        }
                        None => vec![],
                    };
                    match self.hub.fork(&a, &target, upto) {
                        Ok(forked) => {
                            self.load_view(&target);
                            self.set_active(&target);
                            let cwd = forked.cwd();
                            let mut msg = format!("forked from {a} into {target} (shares {})", cwd.display());
                            if !changed_after.is_empty() {
                                let names: Vec<String> = changed_after.iter().map(|p| {
                                    let path = std::path::Path::new(p);
                                    path.strip_prefix(&cwd).or_else(|_| path.strip_prefix(&forked.root))
                                        .unwrap_or(path).display().to_string()
                                }).collect();
                                msg += &format!("\nnote: files changed on disk after this point: {}; use /undo in {target} (or {a}) if you want them back", names.join(", "));
                            }
                            self.note(&target, msg);
                        }
                        Err(e) => self.err(&a, e),
                    }
                }
            },
            "/worktree" => {
                if let Some(w) = crate::worktree::info(&m.cwd()) {
                    return self.note(&a, format!("{a} already works in {} on {}", w.path.display(), w.branch()));
                }
                if busy {
                    return self.err(&a, "wait for this tab's turn to finish (Esc interrupts)");
                }
                let n = if arg.is_empty() { a.clone() } else { arg.to_string() };
                match crate::worktree::create(&m.cwd(), &n) {
                    Ok(w) => {
                        let msg = format!("{a} now works in {} on {}; /merge brings it back", w.path.display(), w.branch());
                        *lock(&m.cwd) = w.path;
                        self.hub.save();
                        self.note(&a, msg);
                    }
                    Err(e) => self.err(&a, e),
                }
            }
            "/merge" => {
                let Some(w) = crate::worktree::info(&m.cwd()) else {
                    return self.err(&a, "this tab isn't in a worktree (/new --worktree or /worktree)");
                };
                if busy {
                    return self.err(&a, "wait for this tab's turn to finish (Esc interrupts)");
                }
                match arg {
                    "" => match crate::worktree::summary(&w) {
                        Ok(s) => {
                            let base = crate::worktree::base(&w);
                            self.note(&a, s);
                            let all = vec![("confirm".to_string(), format!("yes: commit and merge {} into {base}", w.branch())),
                                           ("cancel".to_string(), "no, keep working".to_string())];
                            self.picker = Some(picker("merge this worktree?", "/merge", all));
                        }
                        Err(e) => self.err(&a, e),
                    },
                    "--discard" => {
                        let s = crate::worktree::summary(&w).unwrap_or_default();
                        self.note(&a, s);
                        let all = vec![("discard-confirm".to_string(), format!("yes: delete {} and branch {}", w.path.display(), w.branch())),
                                       ("cancel".to_string(), "no, keep it".to_string())];
                        self.picker = Some(picker("throw this worktree away?", "/merge", all));
                    }
                    "cancel" => {}
                    "confirm" => {
                        let last = self.views.get(&a).and_then(|v| v.items.iter().rev().find_map(|i| match i {
                            Item::Reply(t) => t.lines().map(str::trim).find(|l| !l.is_empty()).map(|l| l.trim_start_matches('#').trim().to_string()),
                            _ => None,
                        }));
                        let msg = last.filter(|l| !l.is_empty()).map(|l| clip(&l, 72)).unwrap_or_else(|| format!("qh: {}", w.name));
                        match crate::worktree::merge(&w, &msg) {
                            Ok(r) => self.note(&a, r),
                            Err(e) => self.err(&a, e),
                        }
                    }
                    "discard-confirm" => match crate::worktree::discard(&w) {
                        Ok(r) => {
                            *lock(&m.cwd) = w.main.clone();
                            self.hub.save();
                            self.note(&a, format!("{r}\n{a} now works in {}", w.main.display()));
                        }
                        Err(e) => self.err(&a, e),
                    },
                    _ => self.err(&a, "usage: /merge  ·  /merge --discard"),
                }
            }
            "/stop" => {
                if arg.is_empty() || self.hub.get(arg).is_none() {
                    return self.err(&a, "usage: /stop <worker>  (Ctrl+X picks one)");
                }
                self.hub.interrupt(arg);
                self.note(&a, format!("stopping {arg}"));
            }
            "/close" => {
                if self.hub.names().len() == 1 {
                    return self.err(&a, "can't close the last session; Ctrl+Q quits");
                }
                if self.side.as_ref().is_some_and(|s| s.tab == a) {
                    self.close_side();
                }
                let names = self.tabs();
                let i = names.iter().position(|n| *n == a).unwrap_or(0);
                self.hub.close(&a);
                self.views.remove(&a);
                self.recent.retain(|n| *n != a);
                let names = self.tabs();
                let next = self.recent.iter().find(|n| names.contains(n)).cloned()
                    .unwrap_or_else(|| names[i.min(names.len().saturating_sub(1))].clone());
                self.set_active(&next);
            }
            "/msg" => {
                let (to, text) = arg.split_once(' ').unwrap_or((arg, ""));
                if text.is_empty() || !self.hub.send(to, text, "user", 0, None) {
                    return self.err(&a, format!("usage: /msg <{}> <text>", self.hub.names().join("|")));
                }
                self.view(to).push(Item::User(text.into()));
                self.note(&a, format!("sent to {to}"));
            }
            "/layout" => match arg {
                "tabs" | "grid" => self.grid = arg == "grid",
                _ => self.err(&a, "usage: /layout tabs|grid"),
            },
            "/release" => self.hub.release(&a),
            "/pause" | "/resume" => {
                self.hub.pause(cmd == "/pause");
                self.note(&a, if cmd == "/pause" { "messaging paused" } else { "messaging resumed" });
            }
            "/think" => {
                let mut s = lock(&m.set);
                match arg {
                    "" => s.think = !s.think,
                    "on" => (s.think, s.effort) = (true, String::new()),
                    "off" => s.think = false,
                    "low" | "medium" | "high" => (s.think, s.effort) = (true, arg.to_string()),
                    _ => { drop(s); self.err(&a, "usage: /think [on|off|low|medium|high]"); return; }
                }
                let msg = match (s.think, s.effort.as_str()) {
                    (false, _) => "thinking off".to_string(),
                    (true, "") => "thinking on (the model's default effort)".to_string(),
                    (true, e) => format!("thinking on, {e} effort (models without levels just think)"),
                };
                drop(s);
                self.note(&a, msg);
            }
            "/tokens" => {
                self.note(&a, self.hub.tokens_text(&m));
            }
            "/ask-other" => {
                let (model, q) = crate::route::parse_ask_other(arg);
                let ctx = crate::route::subject(&m.cwd(), &lock(&m.msgs));
                if ctx.is_empty() && q.is_empty() {
                    return self.err(&a, "nothing to review yet: no diff and no answer. Usage: /ask-other [model] [question]");
                }
                self.note(&a, format!("asking {} for a second opinion…", model.as_deref().unwrap_or("the second model")));
                let (hub, m) = (self.hub.clone(), m.clone());
                std::thread::spawn(move || {
                    let r = engine::ask_other(&hub, &m, model.as_deref().unwrap_or(""), &q, &ctx);
                    hub.emit(&m.name, Event::Notice(r));
                    hub.changed();
                });
            }
            "/compact" if busy =>self.err(&a, "busy: wait for the turn to end or press Esc"),
            "/compact" => {
                let (hub, m) = (self.hub.clone(), m.clone());
                std::thread::spawn(move || {
                    if let Err(e) = engine::compact(&hub, &m, true) {
                        hub.emit(&m.name, Event::Notice(format!("compact failed: {e}")));
                    }
                    // compacting called the model outside a turn, which marked the tab working
                    m.thinking.store(false, std::sync::atomic::Ordering::Relaxed);
                    engine::settle(&hub, &m);
                    hub.changed();
                });
            }
            "/clear" | "/profile" if busy => self.err(&a, "busy: wait for the turn to end or press Esc"),
            "/clear" => {
                if self.side.as_ref().is_some_and(|s| s.tab == a) {
                    self.close_side();
                }
                self.hub.reset(&m, None);
                self.views.insert(a.clone(), View::default());
                self.note(&a, "new session");
            }
            "/profile" => {
                if !arg.is_empty() {
                    if !tools::PROFILES.contains(&arg) {
                        return self.err(&a, format!("unknown profile, choose: {}", tools::PROFILES.join(", ")));
                    }
                    if self.side.as_ref().is_some_and(|s| s.tab == a) {
                        self.close_side();
                    }
                    self.hub.reset(&m, Some(arg));
                    self.views.insert(a.clone(), View::default());
                }
                let s = lock(&m.set);
                let names: Vec<&str> = s.tools.iter().filter_map(|t| t["function"]["name"].as_str()).collect();
                let msg = format!("profile {}: {}", s.profile, names.join(", "));
                drop(s);
                self.note(&a, msg);
            }
            "/model" => {
                // `/model` opens the picker, `/model text` searches it; a single match, an exact
                // name, or a name nothing matches is selected. `/model default X` sets new tabs' model.
                if let Some(d) = arg.strip_prefix("default") {
                    let d = d.trim();
                    if d.is_empty() {
                        let (p, mo) = self.hub.default_model();
                        return self.note(&a, format!("new tabs start on {}", crate::providers::display(&p, &mo)));
                    }
                    let (p, mo) = crate::providers::parse_model(d);
                    self.hub.set_default_model(&p, &mo);
                    return self.note(&a, format!("new tabs start on {}", crate::providers::display(&p, &mo)));
                }
                let mut pick = arg.to_string();
                let mut note = String::new();
                if arg != "local" {
                    let all = model_list(&self.hub);
                    let exact = all.iter().any(|(v, _, _)| v == arg);
                    let words: Vec<String> = arg.to_lowercase().split_whitespace().map(String::from).collect();
                    let hits: Vec<&(String, String, String)> = all.iter()
                        .filter(|(v, _, _)| words.iter().all(|w| v.to_lowercase().contains(w.as_str()))).collect();
                    if !exact && (arg.is_empty() || hits.len() > 1) {
                        let cur = { let s = lock(&m.set); crate::providers::display(&s.provider, &s.model) };
                        let sel = if arg.is_empty() { all.iter().position(|(v, _, _)| *v == cur).unwrap_or(0) } else { 0 };
                        self.picker = Some(Picker { title: "model", cmd: "/model".into(), all, filter: arg.to_string(), sel, cur });
                        return;
                    }
                    match hits.as_slice() {
                        [one] if !exact => pick = one.0.clone(),
                        [] => note = " (not in the model list, using it as typed)".into(),
                        _ => {}
                    }
                }
                {
                    let mut s = lock(&m.set);
                    (s.provider, s.model) = if pick == "local" {
                        (String::new(), self.hub.cfg.model.clone())
                    } else {
                        crate::providers::parse_model(&pick)
                    };
                }
                let (p, mo) = { let s = lock(&m.set); (s.provider.clone(), s.model.clone()) };
                self.hub.used_model(&p, &mo);
                crate::hub::set_project_model(&m.root, &p, &mo);
                let (c, _) = self.hub.ctx_for(&m, true);
                let where_ = if crate::providers::is_local(&p, &mo) { "local GPU, takes turns" } else { "cloud, runs in parallel" };
                self.note(&a, format!("model {}{note} · {}k context · {where_}", crate::providers::display(&p, &mo), c / 1024));
                self.hub.save();
            }
            "/provider" | "/providers" => {
                let mut w = arg.split_whitespace();
                match (w.next(), w.next(), w.next()) {
                    (Some("add"), Some(name), key) => {
                        if crate::providers::get(name).is_none() {
                            return self.err(&a, format!("no provider {name}. Built in: {}. Others need a [providers.{name}] table (kind, base_url) in config",
                                crate::providers::all().iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(", ")));
                        }
                        if let Some(k) = key {
                            self.input = k.chars().collect();
                            self.secret = Some(name.into());
                            return self.key(KeyEvent::new(KeyCode::Enter, Mods::NONE));
                        }
                        self.secret = Some(name.into());
                        self.note(&a, format!("paste the API key for {name} and press Enter (hidden; Esc cancels)"));
                    }
                    (Some("connect"), Some(name), _) => {
                        let Some(p) = crate::providers::get(name) else { return self.err(&a, format!("no provider {name}")) };
                        if p.kind == crate::providers::Kind::ChatGPT {
                            if crate::chatgpt::signed_in() {
                                let all = vec![("test chatgpt".to_string(), "test the sign-in (lists your plan's models)".to_string()),
                                               ("signin chatgpt".to_string(), "sign in again".to_string()),
                                               ("signout chatgpt".to_string(), "sign out".to_string())];
                                self.picker = Some(picker("ChatGPT", "/provider", all));
                            } else {
                                self.command("/provider signin chatgpt");
                            }
                        } else if p.local {
                            self.command(&format!("/provider test {name}"));
                        } else if p.key.is_empty() {
                            self.command(&format!("/provider add {name}"));
                        } else {
                            let all = vec![(format!("test {name}"), "test the key".to_string()),
                                           (format!("add {name}"), "replace the key".to_string()),
                                           (format!("remove {name}"), "remove the key".to_string())];
                            self.picker = Some(picker("provider", "/provider", all));
                        }
                    }
                    (Some("signin"), Some("chatgpt"), _) => {
                        // the browser round trip blocks, so it runs off the UI thread and reports back as notes
                        let (hub, a2) = (self.hub.clone(), a.clone());
                        self.note(&a, "signing in with ChatGPT…");
                        std::thread::spawn(move || {
                            let say = |s: &str| hub.emit(&a2, Event::Notice(s.to_string()));
                            let r = crate::chatgpt::login(&say);
                            crate::providers::init(&crate::config::load());
                            say(&match r {
                                Ok(e) => format!("✓ signed in with ChatGPT as {e}. /model chatgpt to pick a model"),
                                Err(e) => format!("✗ ChatGPT sign-in: {e}"),
                            });
                        });
                    }
                    (Some("signout"), Some("chatgpt"), _) => {
                        crate::chatgpt::sign_out();
                        crate::providers::init(&crate::config::load());
                        self.note(&a, "signed out of ChatGPT");
                    }
                    (Some("remove"), Some(name), _) => match crate::providers::remove_key(name) {
                        Ok(()) => self.note(&a, format!("removed the key for {name}")),
                        Err(e) => self.err(&a, e),
                    },
                    (Some("test"), Some(name), _) => match crate::providers::test(name) {
                        Ok(n) => self.note(&a, format!("✓ {name}: {n} models")),
                        Err(e) => self.err(&a, format!("✗ {name}: {e}")),
                    },
                    _ => {
                        let all: Vec<(String, String)> = crate::providers::all().iter().map(|p| {
                            let state = match (p.kind == crate::providers::Kind::ChatGPT, p.local, p.key.is_empty()) {
                                (true, _, true) => "sign in with your ChatGPT plan".to_string(),
                                (true, _, false) => format!("✓ signed in {}", crate::chatgpt::account().unwrap_or_default()),
                                (_, true, _) => "local".into(),
                                (_, _, true) => "add a key".into(),
                                _ => "✓ key set".into(),
                            };
                            (p.name.clone(), format!("{:<14}{state}", p.name))
                        }).collect();
                        self.picker = Some(picker("providers", "/provider connect", all));
                    }
                }
            }
            "/btw" => {
                if let Some(s) = self.side.as_mut() {
                    s.focused = true;
                    return;
                }
                match parse_btw(arg) {
                    BtwArg::Pick => self.open_btw_picker(),
                    BtwArg::Index(n) => {
                        let Some(text) = self.views.get(&a).and_then(|v| v.items.get(n)).and_then(|i| match i {
                            Item::User(s) | Item::Reply(s) => Some(s.clone()),
                            _ => None,
                        }) else {
                            return self.err(&a, "no such message for side chat");
                        };
                        self.open_side(text, None);
                    }
                    BtwArg::Ask(q) => {
                        let text = self.views.get(&a).and_then(|v| {
                            v.items.iter().rev().find_map(|i| match i {
                                Item::Reply(s) if !s.trim().is_empty() => Some(s.clone()),
                                _ => None,
                            }).or_else(|| v.items.iter().rev().find_map(|i| match i {
                                Item::User(s) if !s.trim().is_empty() => Some(s.clone()),
                                _ => None,
                            }))
                        }).unwrap_or_default();
                        self.open_side(text, Some(q));
                    }
                }
            }
            "/map" => self.map = Some(crate::map::Map::default()),
            "/context" | "/ctx" => {
                let (provider, model) = { let s = lock(&m.set); (s.provider.clone(), s.model.clone()) };
                let shown = crate::providers::display(&provider, &model);
                let limit = match arg {
                    "" => {
                        let (c, at) = self.hub.ctx_for(&m, true);
                        let how = if crate::hub::ctx_limit(&provider, &model).is_some() { "set with /context" } else { "automatic" };
                        return self.note(&a, format!("{shown}: {}k context ({how}), compacts at {}k\n/context <size> to change it (e.g. 64k), /context auto to undo", c / 1024, at / 1024));
                    }
                    "auto" | "reset" | "off" => None,
                    _ => match crate::hub::parse_ctx(arg) {
                        Some(n) => Some(n),
                        None => return self.err(&a, "usage: /context <size> (e.g. 32k, 128k, 200000; at least 2k) or /context auto"),
                    },
                };
                if let Err(e) = crate::hub::set_ctx_limit(&provider, &model, limit) {
                    return self.err(&a, format!("couldn't save the limit: {e}"));
                }
                let (c, at) = self.hub.ctx_for(&m, true);
                let mut msg = match limit {
                    Some(_) => format!("{shown}: context limited to {}k (compacts at {}k), for every tab on this model; /context auto undoes it", c / 1024, at / 1024),
                    None => format!("{shown}: back to automatic, {}k context", c / 1024),
                };
                if let (Some(n), Some(k)) = (limit, crate::providers::info(&provider, &model).and_then(|i| i.ctx)) {
                    if n > k {
                        msg += &format!("\nheads up: the model says its window is {}k, so requests past that will fail", k / 1024);
                    }
                }
                if limit.is_some() && crate::providers::is_local(&provider, &model) {
                    msg += "\na local model loads this window into the GPU: bigger needs more VRAM";
                }
                self.note(&a, msg);
            }
            "/tier" => {
                let (provider, model) = { let s = lock(&m.set); (s.provider.clone(), s.model.clone()) };
                let shown = crate::providers::display(&provider, &model);
                if crate::providers::is_local(&provider, &model) {
                    let ctx = self.hub.cfg.ctx;
                    let src = if self.hub.cfg.ctx_set { "set in config" } else { "sized to the GPU at start" };
                    let live = match (crate::tier::vram(), crate::tier::detect(&self.hub.cfg.host, &model)) {
                        (_, Some(d)) => d.why,
                        (None, None) => crate::tier::NO_GPU.into(),
                        (Some(_), None) => format!("Ollama didn't describe {model} (is it running, and is the model pulled?)"),
                    };
                    self.note(&a, format!("{shown}: {}k window (tier {}, {src})\nright now: {live}", ctx / 1024, crate::tier::tier(ctx)));
                } else {
                    // a cloud model: its own window, unless cloud_ctx caps it
                    let (ctx, _) = self.hub.ctx_for(&m, true);
                    let cap = self.hub.cfg.cloud_ctx;
                    let why = match crate::providers::info(&provider, &model).and_then(|i| i.ctx) {
                        Some(k) if cap > 0 && k > cap => format!("{shown} takes {}k; qh keeps {}k (cloud_ctx in config.toml), since every request resends the whole conversation", k / 1024, cap / 1024),
                        Some(_) => format!("{shown}'s whole window; every request resends the conversation, so long sessions use more of your plan (cap it with cloud_ctx)"),
                        None => format!("{} doesn't publish {shown}'s window, so qh assumes 32k", provider),
                    };
                    self.note(&a, format!("{shown}: {}k window (tier {}), a cloud model: no GPU needed\n{why}", ctx / 1024, crate::tier::tier(ctx)));
                }
            }
            "/cwd" | "/cd" => {
                if !arg.is_empty() {
                    let p = tools::resolve(&m.cwd(), arg);
                    if !p.is_dir() {
                        return self.err(&a, format!("no such folder: {}", p.display()));
                    }
                    *lock(&m.cwd) = p;
                    self.hub.save();
                    self.hub.adopt_cwd(&m);
                }
                let msg = format!("{} works in {}", a, m.cwd().display());
                self.note(&a, msg);
            }
            "/add-dir" => {
                if arg.is_empty() {
                    let dirs = m.extra_dirs();
                    let msg = if dirs.is_empty() {
                        format!("no extra folders on {a} (project root: {}); /add-dir <path> adds one", m.root.display())
                    } else {
                        let list: Vec<String> = dirs.iter().map(|d| format!("  {}", d.display())).collect();
                        format!("extra writable folders on {a}:\n{}", list.join("\n"))
                    };
                    return self.note(&a, msg);
                }
                let (sub, rest) = arg.split_once(char::is_whitespace).map(|(x, y)| (x, y.trim())).unwrap_or((arg, ""));
                if sub == "remove" {
                    let p = rest.trim_matches(|c| c == '\'' || c == '"');
                    if p.is_empty() {
                        return self.err(&a, "usage: /add-dir remove <path>");
                    }
                    match self.hub.remove_dir(&m, std::path::Path::new(p)) {
                        Ok(d) => self.note(&a, format!("removed writable folder: {}", d.display())),
                        Err(e) => self.err(&a, e),
                    }
                } else {
                    let p = arg.trim_matches(|c| c == '\'' || c == '"');
                    match self.hub.add_dir(&m, std::path::Path::new(p)) {
                        Ok(d) if d == m.root => self.note(&a, format!("{} is already this tab's project folder", d.display())),
                        Ok(d) => self.note(&a, format!("added writable folder: {} (/sandbox shows the full policy)", d.display())),
                        Err(e) => self.err(&a, e),
                    }
                }
            }
            "/review" => {
                let what = review_target(arg);
                self.send_as(&format!("/review {arg}").trim().to_string(), &format!(
                    "Review {what}. Read the changed code and enough around it to judge it. Don't edit any files.\n\
                     Report findings ranked by severity (bug, risk, nit), each with file:line, what is wrong and a concrete fix. \
                     Check correctness first: logic errors, edge cases, error handling, security (secrets, injection, unsafe input), \
                     races, and tests that don't cover the change. Skip style points a formatter would fix. \
                     If nothing is wrong, say so in one line."));
            }
            "/init" => {
                self.send_as("/init", "Read this repository (layout, manifests, build and test scripts, CI config, existing docs) \
                    and write AGENTS.md at the project root for coding agents: what the project is in two lines, how to build, \
                    run, test and lint (exact commands), the layout of the main folders, conventions you can see in the code, \
                    and anything easy to get wrong. Keep it short and factual; no guesses. If AGENTS.md or CLAUDE.md already \
                    exists, update it in place, keeping what is still true.");
            }
            "/rewind" => {
                if arg.is_empty() {
                    return self.open_rewind_picker();
                }
                if m.status() != "idle" {
                    return self.err(&a, "stop the turn first (Esc), then /rewind");
                }
                let mut words = arg.split_whitespace();
                let Some(turn) = words.next().and_then(|t| t.parse::<usize>().ok()) else {
                    return self.err(&a, "/rewind [N] [chat|files]: N is your Nth message, from 0; no N opens a picker");
                };
                let only = words.next().unwrap_or("");
                let files = if only == "chat" { vec![] } else { lock(&m.turn).ckpt.rewind(turn) };
                let mut prompt = String::new();
                if only != "files" {
                    let mut msgs = lock(&m.msgs);
                    if let Some(i) = msgs.iter().enumerate().filter(|(_, x)| context::role(x) == "user").nth(turn).map(|(i, _)| i) {
                        prompt = typed(context::content(&msgs[i])).to_string();
                        msgs.truncate(i);
                        crate::session::save(&lock(&m.session), &msgs);
                        m.touched(&msgs);
                    }
                    drop(msgs);
                    self.hub.save();
                    self.views.remove(&a);
                    self.load_view(&a);
                }
                // your message comes back to the input, to edit and send again
                if !prompt.is_empty() && self.input.is_empty() {
                    self.input = prompt.chars().collect();
                    self.cur = self.input.len();
                }
                let what = match (only, files.is_empty()) {
                    ("chat", _) => "chat rewound".to_string(),
                    (_, true) => if only == "files" { "no file changes to undo".into() } else { "chat rewound; no file changes to undo".into() },
                    (_, false) => format!("{}restored {}", if only == "files" { "" } else { "chat rewound; " }, files.join(", ")),
                };
                self.note(&a, what);
            }
            "/export" => {
                let md = export_md(&a, &lock(&m.msgs));
                if arg == "copy" {
                    let how = copy_text(&md);
                    return self.note(&a, format!("copied the session as Markdown ({} characters){how}", md.chars().count()));
                }
                let stamp = chrono_stamp();
                let path = if arg.is_empty() { m.cwd().join(format!("qh-{a}-{stamp}.md")) } else { tools::resolve(&m.cwd(), arg) };
                match std::fs::write(&path, &md) {
                    Ok(()) => self.note(&a, format!("exported to {}", path.display())),
                    Err(e) => self.err(&a, format!("couldn't write {}: {e}", path.display())),
                }
            }
            "/undo" => {
                let r = lock(&m.turn).ckpt.undo();
                self.note(&a, r);
            }
            "/diff" => {
                let r = lock(&m.turn).ckpt.diff();
                self.note(&a, r);
            }
            "/allow" => {
                let mut s = lock(&m.set);
                // a web address (localhost:3000, http://127.0.0.1:8080/x, dev.lan) is for the browser
                let rules = crate::browser::allow_rules(arg).unwrap_or_else(|| vec![arg.to_string()]);
                if let Some(first) = rules.first().and_then(|r| r.strip_prefix("browse:")) {
                    self.note(&a, format!("the browser may open {first} in this tab's session"));
                }
                for r in rules.into_iter().filter(|r| !r.is_empty()) {
                    if !s.allow.contains(&r) { s.allow.push(r) }
                }
                let msg = format!("auto-approve: {}", if s.allow.is_empty() { "none".into() } else { s.allow.join(", ") });
                drop(s);
                self.note(&a, msg);
            }
            "/memory" => {
                if !self.hub.cfg.memory {
                    return self.note(&a, "memory is off (memory = false in config.toml)");
                }
                let team = crate::team::running_here(&m.root).then(|| crate::team::team_notes(&m.root)).flatten();
                let (sub, rest) = arg.split_once(' ').map(|(x, y)| (x, y.trim())).unwrap_or((arg, ""));
                match sub {
                    "" | "list" => self.note(&a, crate::memory::overview(&m.root, team.as_deref())),
                    "open" | "edit" | "forget" => {
                        let Some(mem) = crate::memory::locate(&m.root, rest) else {
                            return self.err(&a, format!("no memory named {rest:?}; /memory lists them"));
                        };
                        match sub {
                            "open" => self.note(&a, format!("{}\n{}", mem.file.display(), std::fs::read_to_string(&mem.file).unwrap_or_default())),
                            "edit" => self.outside = Some(vec!["edit".into(), mem.file.to_string_lossy().into()]),
                            _ => match crate::memory::forget(mem.file.parent().unwrap_or(std::path::Path::new(".")), &mem.name) {
                                Ok(_) => self.note(&a, format!("forgot: {}", mem.name)),
                                Err(e) => self.err(&a, e),
                            },
                        }
                    }
                    _ => self.err(&a, "usage: /memory [open|edit|forget <name>]"),
                }
            }
            "/tasks" => {
                let d = match arg.strip_prefix("stop").map(str::trim) {
                    Some(id) if !id.is_empty() => crate::bg::stop(&m.name, id).unwrap_or_else(|e| e),
                    Some(_) => return self.err(&a, "usage: /tasks stop <id>"),
                    None => crate::bg::list(&m.name),
                };
                self.note(&a, d);
            }
            #[cfg(windows)]
            "/sandbox" if matches!(arg, "setup" | "remove") => {
                self.note(&a, if arg == "setup" { "setting up the sandbox users: Windows asks for admin…" } else { "removing the sandbox users: Windows asks for admin…" });
                match if arg == "setup" { crate::sandbox_windows::setup() } else { crate::sandbox_windows::remove() } {
                    Ok(s) => self.note(&a, s),
                    Err(e) => self.err(&a, format!("sandbox {arg}: {e}")),
                }
            }
            "/sandbox" => {
                let d = crate::sandbox::describe(&m.sandbox_now(), &self.hub.cfg);
                self.note(&a, d);
            }
            "/sessions" => self.note(&a, session::list(10)),
            "/image" => self.attach(&a, &m.cwd(), arg),
            "/mode" => {
                if !arg.is_empty() && !self.hub.set_mode(arg) {
                    return self.err(&a, "usage: /mode ask|auto-edit|auto|plan (Shift+Tab cycles)");
                }
                let m = self.hub.mode_name();
                self.note(&a, format!("mode: {m} — {}", crate::hub::mode_help(m)));
            }
            "/role" => {
                if !arg.is_empty() {
                    self.hub.set_role(&m, arg);
                }
                let r = lock(&m.purpose).clone();
                self.note(&a, if r.is_empty() { "no role yet: it is named from your first real request, or set one with /role <text>".into() } else { format!("role: {r}") });
            }
            "/mcp" => self.note(&a, crate::mcp::status()),
            "/relay" => match arg {
                "" => {
                    let now = crate::config::load().relay;
                    let dflt = match crate::link::DEFAULT_RELAY {
                        Some(_) => "default  the qh project's relay: works with no setup".to_string(),
                        None => "default  the qh project's relay (none running yet: same as none)".to_string(),
                    };
                    let all = vec![
                        ("default".to_string(), dflt),
                        ("none".to_string(), "none     direct lines and teammates only; strict networks fall back to git".to_string()),
                        ("custom".to_string(), "your own the line `qh relay` printed on your server".to_string()),
                    ];
                    let mut p = picker("relay server", "/relay", all);
                    p.cur = if ["default", "none"].contains(&now.as_str()) { now } else { "custom".into() };
                    self.picker = Some(p);
                }
                "custom" => {
                    self.input = "/relay ".chars().collect();
                    self.cur = self.input.len();
                    self.note(&a, "paste host:port#key from `qh relay` on your server (several: comma-separated), then Enter");
                }
                v => {
                    let ok = matches!(v, "default" | "none") || v.split(',').all(|spec| {
                        let (host, key) = spec.trim().split_once('#').map_or((spec.trim(), None), |(h, k)| (h, Some(k)));
                        !host.is_empty() && !host.contains(' ') && key.is_none_or(|k| crate::oauth::b64url_decode(k).len() == 32)
                    });
                    if !ok {
                        return self.err(&a, "that doesn't look like a relay: host:port#key (the key is the 43 characters `qh relay` printed)");
                    }
                    match crate::config::set("relay", v) {
                        Ok(path) => {
                            crate::team::set_relays(v);
                            self.note(&a, format!("relay: {v} (saved in {}; teammates learn it with your addresses)", path.display()))
                        }
                        Err(e) => self.err(&a, format!("couldn't save the setting: {e}")),
                    }
                }
            },
            "/project" | "/projects" => {
                if let Some(p) = arg.strip_prefix("browse ") {
                    self.picker = Some(project_browser(std::path::Path::new(p)));
                } else if let Some(p) = arg.strip_prefix("open ") {
                    let p = tools::resolve(&m.cwd(), p.trim());
                    if !p.is_dir() { return self.err(&a, format!("no such folder: {}", p.display())) }
                    self.open_project(&p);
                } else {
                    self.picker = Some(self.project_picker());
                }
            }
            "/anyway" => {
                crate::team::allow_anyway(&a);
                self.note(&a, "going ahead: this tab may edit what teammates are changing for the next 10 minutes (they'll see a note)");
                if m.status() == "idle" {
                    let text = "The user says go ahead anyway: retry the edit you were paused on.";
                    self.view(&a).push(Item::User(text.into()));
                    self.hub.send(&a, text, "user", 0, None);
                }
            }
            "/review-request" => {
                // the owners' agents answer within a minute or so: wait off the UI thread, report as notes
                let (hub, a2, cwd, wait) = (self.hub.clone(), a.clone(), m.cwd(), self.hub.cfg.review_wait.max(60));
                match crate::review::request(&a, &cwd) {
                    Err(e) => self.err(&a, e),
                    Ok((ids, line)) => {
                        self.note(&a, format!("{line} · their answers show here and in the team room"));
                        std::thread::spawn(move || {
                            let got = crate::review::wait_for(&ids, std::time::Duration::from_secs(wait), &|| false);
                            hub.emit(&a2, Event::Notice(crate::review::summary(&got)));
                        });
                    }
                }
            }
            "/promise" => match crate::team::promise(&a, arg) {
                Ok(t) => self.note(&a, t),
                Err(e) => self.err(&a, e),
            },
            "/dm" => match arg.split_once(' ') {
                Some((who, text)) if !text.trim().is_empty() => match crate::team::dm_send(who, text.trim()) {
                    Ok(m) => self.note(&a, m),
                    Err(e) => self.err(&a, e),
                },
                _ => self.err(&a, "usage: /dm <login> <text> (private: only the two of you can read it)"),
            },
            "/answers" if arg.is_empty() => match crate::team::answers_mode() {
                Some(mode) => self.note(&a, format!("teammates' agents asking yours: {mode} · /answers auto|ask|off")),
                None => self.err(&a, "team mode is off"),
            },
            "/answers" => match crate::team::set_answers(arg) {
                Ok(t) => self.note(&a, t),
                Err(e) => self.err(&a, e),
            },
            "/update" => {
                // the download blocks, so it runs off the UI thread and reports back as notes
                let (hub, a2) = (self.hub.clone(), a.clone());
                self.note(&a, format!("looking for a newer qh (this is {})…", crate::update::VERSION));
                std::thread::spawn(move || {
                    let say = |s: &str| hub.emit(&a2, Event::Notice(s.to_string()));
                    say(&match crate::update::run(&say) {
                        Ok(m) => m,
                        Err(e) => format!("✗ update: {e}"),
                    });
                });
            }
            "/docs" => {
                crate::platform::open_url(crate::platform::DOCS);
                self.note(&a, format!("opening the docs: {}", crate::platform::DOCS));
            }
            "/roles" => {
                let Some((_, repo)) = crate::team::github_repo(&m.cwd()) else {
                    return self.err(&a, "this folder isn't on GitHub, so it has no team");
                };
                match crate::team::roles(&repo, arg) {
                    Ok(msg) => self.note(&a, msg),
                    Err(e) => self.err(&a, e),
                }
            }
            "/team" => match arg {
                "on" if crate::team::github_repo(&m.cwd()).is_none() => self.note(&a,
                    "This folder isn't on GitHub yet, so there's nowhere to meet your team.\n\
Type /team create to put it on GitHub (private) and invite friends by their GitHub username."),
                "on" => match self.start_team() {
                    Ok(s) => self.note(&a, s),
                    Err(e) => self.err(&a, e),
                },
                "private" => match crate::teamsetup::set_visibility(&m.cwd(), true) {
                    Ok(s) => self.note(&a, s),
                    Err(e) => self.err(&a, e),
                },
                "public" => {
                    // "no" first: a stray Enter must never publish someone's code
                    let all = vec![("status".to_string(), "no, keep it as it is".to_string()),
                                   ("public confirm".to_string(), "yes, make it public: anyone on the internet can see the code".to_string())];
                    self.picker = Some(picker("make this repo public?", "/team", all));
                }
                "public confirm" => match crate::teamsetup::set_visibility(&m.cwd(), false) {
                    Ok(s) => self.note(&a, s),
                    Err(e) => self.err(&a, e),
                },
                "remove" => self.err(&a, "usage: /team remove <github-username>"),
                _ if arg.starts_with("remove confirm ") => {
                    let who = arg[15..].trim().trim_start_matches('@').to_string();
                    let Some((_, repo)) = crate::team::github_repo(&m.cwd()) else {
                        return self.err(&a, "this folder isn't on GitHub, so it has no team");
                    };
                    let (hub, a2) = (self.hub.clone(), a.clone());
                    self.note(&a, format!("removing {who}…"));
                    std::thread::spawn(move || {
                        let r = crate::team::remove(&repo, &who).unwrap_or_else(|e| format!("✗ {e}"));
                        hub.emit(&a2, Event::Notice(r));
                    });
                }
                _ if arg.starts_with("remove ") => {
                    // "no" first: a stray Enter must never throw someone out
                    let who = arg[7..].trim().trim_start_matches('@').to_string();
                    let all = vec![("status".to_string(), "no, keep them".to_string()),
                                   (format!("remove confirm {who}"), format!("yes: new team key without {who}, and remove their access to the repo"))];
                    self.picker = Some(picker("remove them from the team?", "/team", all));
                }
                "invite" => self.err(&a, "usage: /team invite <github-username> [more…] [viewer|member|trusted]"),
                _ if arg.starts_with("invite ") => {
                    let mut users: Vec<String> = arg[7..].split_whitespace().map(|u| u.trim_start_matches('@').to_string()).collect();
                    let role = match users.last() {
                        Some(r) if crate::team::ROLES.contains(&r.as_str()) => users.pop().unwrap(),
                        _ => "member".to_string(),
                    };
                    if users.is_empty() {
                        return self.err(&a, "usage: /team invite <github-username> [more…] [viewer|member|trusted]");
                    }
                    let (hub, a2, cwd) = (self.hub.clone(), a.clone(), m.cwd());
                    self.note(&a, format!("inviting {} as {role}…", users.join(", ")));
                    std::thread::spawn(move || {
                        let mut r = crate::teamsetup::invite(&cwd, &users).unwrap_or_else(|e| format!("✗ {e}"));
                        if let Some((_, repo)) = crate::team::github_repo(&cwd) {
                            for u in &users {
                                if let Ok(m) = crate::team::set_role(&repo, u, &role) { r = format!("{r}\n{m}") }
                            }
                        }
                        hub.emit(&a2, Event::Notice(r));
                    });
                }
                "role" => {
                    // pick a person, then a role
                    // everyone in the team, online or not, sessions open or not
                    let all: Vec<(String, String)> = crate::team::people().into_iter()
                        .map(|(w, online, seen, _, role)| (format!("role {w}"), format!("{} {w:<20} {role:<8} {seen}", if online { "●" } else { "○" })))
                        .collect();
                    if all.is_empty() {
                        return self.err(&a, "usage: /team role <github-username> viewer|member|trusted");
                    }
                    self.picker = Some(picker("whose role?", "/team", all));
                }
                _ if arg.starts_with("role ") => {
                    let w: Vec<&str> = arg[5..].split_whitespace().collect();
                    let Some((_, repo)) = crate::team::github_repo(&m.cwd()) else {
                        return self.err(&a, "this folder isn't on GitHub, so it has no team");
                    };
                    match w.as_slice() {
                        [who] => {
                            let all = crate::team::ROLES.iter().map(|r| (format!("role {who} {r}"), format!("{r:<8} {}", crate::team::role_help(r)))).collect();
                            self.picker = Some(picker("role", "/team", all));
                        }
                        [who, role] => match crate::team::set_role(&repo, who.trim_start_matches('@'), role) {
                            Ok(msg) => self.note(&a, msg),
                            Err(e) => self.err(&a, e),
                        },
                        _ => self.err(&a, "usage: /team role <github-username> viewer|member|trusted"),
                    }
                }
                // folder browser: start the team in an existing folder or a new one
                "create" => {
                    let start = m.cwd();
                    let start = if crate::teamsetup::not_a_project(&start).is_ok() { start } else { crate::platform::home() };
                    self.picker = Some(folder_picker(&start));
                }
                _ if arg.starts_with("browse ") => self.picker = Some(folder_picker(std::path::Path::new(&arg[7..]))),
                _ if arg.starts_with("new-in ") => {
                    // picked "new folder": the user types the name after the path
                    self.input = format!("/team create-new {}{}", arg[7..].trim_end_matches(['/', '\\']), std::path::MAIN_SEPARATOR).chars().collect();
                    self.cur = self.input.len();
                    self.note(&a, "type the new folder's name, then Enter");
                }
                _ if arg.starts_with("create-new ") || arg.starts_with("create-at ") => {
                    let (new, path) = if let Some(p) = arg.strip_prefix("create-new ") { (true, p) } else { (false, &arg[10..]) };
                    let p = tools::resolve(&m.cwd(), path.trim());
                    if new {
                        if p.exists() {
                            return self.err(&a, format!("{} already exists: pick it from /team create instead", p.display()));
                        }
                        if let Err(e) = std::fs::create_dir_all(&p) {
                            return self.err(&a, format!("couldn't make {}: {e}", p.display()));
                        }
                    }
                    if let Err(e) = crate::teamsetup::not_a_project(&p) {
                        return self.err(&a, e);
                    }
                    *lock(&m.cwd) = p.clone();
                    self.hub.save();
                    self.note(&a, format!("{a} now works in {}", p.display()));
                    self.outside = Some(vec!["create".into()]);
                }
                _ if arg.starts_with("create ") => {
                    self.outside = Some(std::iter::once("create".to_string()).chain(arg.split_whitespace().skip(1).map(String::from)).collect());
                }
                "off" => {
                    if let Some((_, repo)) = crate::team::github_repo(&m.cwd()) { crate::team::remember(&repo, false) }
                    crate::team::stop();
                    self.note(&a, "team presence off (teammates see you go offline)");
                }
                "status" => self.note(&a, crate::team::report()),
                _ if arg.starts_with("open ") => {
                    let mut w = arg[5..].split_whitespace();
                    match (w.next(), w.next()) {
                        (Some(who), Some(s)) => match crate::team::transcript(who, s) {
                            Ok(t) => self.note(&a, t),
                            Err(e) => self.err(&a, e),
                        },
                        _ => self.err(&a, "usage: /team open <who> <session>"),
                    }
                }
                "sent" => self.note(&a, crate::team::list_outgoing(None)),
                _ if arg.starts_with("sent ") => self.note(&a, crate::team::list_outgoing(Some(arg[5..].trim()))),
                "amend" => self.err(&a, "usage: /team amend <id> <text>"),
                _ if arg.starts_with("amend ") => {
                    let mut w = arg[6..].trim().splitn(2, char::is_whitespace);
                    match (w.next().and_then(|x| x.trim_start_matches('#').parse::<u64>().ok()), w.next().map(str::trim)) {
                        (Some(id), Some(text)) if !text.is_empty() => match crate::team::amend(id, text, None) {
                            Ok(msg) => self.note(&a, msg),
                            Err(e) => self.err(&a, e),
                        },
                        _ => self.err(&a, "usage: /team amend <id> <text>"),
                    }
                }
                "withdraw" => {
                    let all: Vec<(String, String)> = crate::team::outgoing().into_iter().filter(|o| o.status().is_open())
                        .map(|o| (format!("withdraw {}", o.id), format!("#{} {} · {}: {}", o.id, o.to, o.status().as_str(), o.text.chars().take(60).collect::<String>())))
                        .collect();
                    if all.is_empty() { return self.note(&a, "nothing of yours is waiting to withdraw"); }
                    self.picker = Some(picker("take back which request?", "/team", all));
                }
                _ if arg.starts_with("withdraw ") => match arg[9..].trim().trim_start_matches('#').parse::<u64>() {
                    Ok(id) => match crate::team::withdraw(id) {
                        Ok(()) => self.note(&a, "withdrawn: it leaves their list"),
                        Err(e) => self.err(&a, e),
                    },
                    Err(_) => self.err(&a, "usage: /team withdraw (pick from the list)"),
                },
                _ if arg.starts_with("send ") => {
                    let mut w = arg[5..].splitn(3, ' ');
                    match (w.next(), w.next(), w.next()) {
                        (Some(who), Some(s), Some(text)) if !text.trim().is_empty() => match crate::team::send(who, s, text.trim()) {
                            Ok(m) => self.note(&a, m),
                            Err(e) => self.err(&a, e),
                        },
                        (Some(who), Some(s), _) => {
                            // picked from the list: put the command in the input box to type the message
                            self.input = format!("/team send {who} {s} ").chars().collect();
                            self.cur = self.input.len();
                        }
                        _ => self.err(&a, "usage: /team send <who> <session> <text>"),
                    }
                }
                "link" => self.note(&a, crate::team::link_report()),
                "group" => {
                    let g = crate::team::groups();
                    self.note(&a, if g.is_empty() { "no groups yet: /team group <name> <login> <login>…".to_string() } else {
                        g.iter().map(|(n, m)| format!("+ {n}: {}", m.join(", "))).collect::<Vec<_>>().join("\n")
                    });
                }
                _ if arg.starts_with("group ") => {
                    let w: Vec<String> = arg[6..].split_whitespace().map(String::from).collect();
                    match w.split_first() {
                        Some((name, logins)) if !logins.is_empty() => match crate::team::group_create(name, logins) {
                            Ok(m) => self.note(&a, format!("{m}. Its channel is in the team room's Chat tab (Ctrl+T)")),
                            Err(e) => self.err(&a, e),
                        },
                        _ => self.err(&a, "usage: /team group <name> <login> <login>…"),
                    }
                }
                _ if arg.starts_with("answer ") => {
                    let w: Vec<&str> = arg.split_whitespace().collect();
                    let (Some(from), Some(id), Some(ans)) = (w.get(1), w.get(2).and_then(|x| x.parse::<u64>().ok()), w.get(3)) else {
                        return self.err(&a, "usage: /team answer <who> <id> once|always|deny");
                    };
                    match crate::team::decide(from, id, ans) {
                        Some((session, note)) if session.is_empty() => self.note(&a, note),
                        Some((session, text)) => {
                            let to = if self.hub.get(&session).is_some() { session } else { a.clone() };
                            self.hub.send(&to, &text, "user", 0, None);
                            self.note(&a, format!("accepted: delivered to {to}"));
                        }
                        None if *ans == "deny" => self.note(&a, format!("declined {from}'s request")),
                        None => self.err(&a, "that message isn't waiting any more"),
                    }
                }
                "join" => {
                    self.input = "/team join ".chars().collect();
                    self.cur = self.input.len();
                    self.note(&a, "paste the line your friend sent (owner/repo and the code), then Enter");
                }
                _ if arg.starts_with("join ") => self.outside = Some(std::iter::once("join".to_string()).chain(arg[5..].split_whitespace().map(String::from)).collect()),
                "invite-ask" => {
                    self.input = "/team invite ".chars().collect();
                    self.cur = self.input.len();
                    self.note(&a, "type your friend's GitHub username, then Enter");
                }
                "overview" => self.open_map(),
                "settings" => {
                    let all = vec![
                        ("private".to_string(), "Only the team can see the code".to_string()),
                        ("public".to_string(), "Everyone can see the code (asks first)".to_string()),
                        ("off".to_string(), "Go offline".to_string()),
                    ];
                    self.picker = Some(picker("team settings", "/team", all));
                }
                _ if arg.starts_with("person ") => {
                    let who = match crate::team::resolve_name(arg[7..].trim()) {
                        Ok(w) => w,
                        Err(e) => return self.err(&a, e),
                    };
                    let Some((_, _, _, sessions, role)) = crate::team::people().into_iter().find(|p| p.0 == who) else {
                        return self.err(&a, format!("no teammate {who}"));
                    };
                    let mut all: Vec<(String, String, String)> = vec![];
                    for s in &sessions {
                        all.push((format!("open {who} {s}"), format!("Read {s}"), String::new()));
                    }
                    for s in &sessions {
                        all.push((format!("send {who} {s}"), format!("Send a message to {s}"), String::new()));
                    }
                    if sessions.is_empty() {
                        all.push(("status".into(), format!("{who} has no sessions open"), String::new()));
                    }
                    all.push(if role == "viewer" {
                        (format!("role {who} member"), format!("Let {who} send me messages"), String::new())
                    } else {
                        (format!("role {who} viewer"), format!("View only: {who} can't send me messages"), String::new())
                    });
                    self.picker = Some(Picker { title: "teammate", cmd: "/team".into(), all, filter: String::new(), sel: 0, cur: String::new() });
                }
                _ => {
                    // one menu for everything; what's in it depends on where you are
                    let mut all: Vec<(String, String, String)> = vec![];
                    if !crate::team::running() {
                        let cwd = m.cwd();
                        if crate::team::github_repo(&cwd).is_some() {
                            all.push(("on".into(), "Connect to this project's team".into(), String::new()));
                        } else if crate::teamsetup::not_a_project(&cwd).is_ok() {
                            all.push((format!("create-at {}", cwd.display()), "Start a team in this folder".into(), String::new()));
                        }
                        all.push(("create".into(), "Start a team in another folder…".into(), String::new()));
                        all.push(("join".into(), "Join a friend's team…".into(), String::new()));
                        self.picker = Some(picker_g("team", all));
                        return;
                    }
                    // in a team: everything happens in the room
                    if arg.is_empty() {
                        self.team_view = Some(crate::teamview::TeamView::open(&m.cwd()));
                        return;
                    }
                    for i in crate::team::pending() {
                        if i.question.is_some() {
                            let g = format!("{}'s agent asks your {}: \"{}\"", i.from, i.session, clip(&i.text, 50));
                            all.push((format!("answer {} {} once", i.from, i.id), "Answer (read-only copy)".into(), g.clone()));
                            all.push((format!("answer {} {} always", i.from, i.id), format!("Always answer {}'s questions", i.from), g.clone()));
                            all.push((format!("answer {} {} deny", i.from, i.id), "Decline".into(), g));
                        } else {
                            let g = format!("{} requests work in your {}: \"{}\"", i.from, i.session, clip(&i.text, 50));
                            all.push((format!("answer {} {} once", i.from, i.id), "Accept: it goes into your session".into(), g.clone()));
                            all.push((format!("answer {} {} deny", i.from, i.id), "Decline (they're told)".into(), g));
                        }
                    }
                    let team = format!("team · {}", crate::team::repo().unwrap_or_default());
                    for (who, online, seen, sessions, role) in crate::team::people() {
                        let n = sessions.len();
                        all.push((format!("person {who}"), format!("{} {who}   {seen} · {n} session{}{}", if online { "●" } else { "○" },
                            if n == 1 { "" } else { "s" }, if role == "viewer" { " · view only" } else { "" }), team.clone()));
                    }
                    if crate::team::people().is_empty() {
                        all.push(("status".into(), "Nobody else is here yet: invite a friend".into(), team.clone()));
                    }
                    all.push(("overview".into(), "Overview: who's working on what (Ctrl+T)".into(), team.clone()));
                    all.push(("invite-ask".into(), "+ Invite a friend".into(), team.clone()));
                    all.push(("settings".into(), "Settings (who sees the code, go offline)".into(), team));
                    self.picker = Some(picker_g("team", all));
                }
            },
            "/agents" => {
                let cwd = m.cwd();
                let list = crate::agents::find(&cwd);
                match arg {
                    "" => {
                        if list.is_empty() {
                            return self.note(&a, "no custom agents: add <name>.md to .qh/agents/ (project) or ~/.config/qh/agents/ \
(optional frontmatter: name, description, model, tools; body is the prompt)");
                        }
                        let all: Vec<(String, String)> = list.iter().map(|ag| {
                            let mut label = ag.name.clone();
                            if let Some(mo) = &ag.model {
                                label += &format!(" [{mo}]");
                            }
                            if !ag.description.is_empty() {
                                label += &format!(" - {}", clip(&ag.description, 60));
                            }
                            (ag.name.clone(), label)
                        }).collect();
                        self.picker = Some(picker("agents", "/agents", all));
                    }
                    "list" => {
                        if list.is_empty() {
                            return self.note(&a, "no custom agents: add <name>.md to .qh/agents/ (project) or ~/.config/qh/agents/");
                        }
                        let rows: Vec<String> = list.iter().map(|ag| {
                            let model = ag.model.as_deref().unwrap_or("(default)");
                            let desc = if ag.description.is_empty() { String::new() } else { format!(" - {}", ag.description) };
                            format!("{}{desc}  [{model}]  {}", ag.name, ag.path.display())
                        }).collect();
                        self.note(&a, rows.join("\n"));
                    }
                    name => {
                        let Some(ag) = list.iter().find(|x| x.name == name).cloned() else {
                            let known: Vec<&str> = list.iter().map(|x| x.name.as_str()).collect();
                            return self.err(&a, if known.is_empty() {
                                format!("no agent {name} (add <name>.md to .qh/agents/ or ~/.config/qh/agents/)")
                            } else {
                                format!("no agent {name}. Known: {}", known.join(", "))
                            });
                        };
                        let base: String = ag.name.chars().map(|c| if c.is_whitespace() { '-' } else { c }).collect();
                        let base = if base.is_empty() { "agent".to_string() } else { base };
                        let names = self.hub.names();
                        let tab = std::iter::once(base.clone()).chain((2..).map(|i| format!("{base}-{i}")))
                            .find(|n| !names.contains(n)).unwrap();
                        match self.hub.add(&tab, None, "", "", None, false, Some(cwd)) {
                            Ok(w) => {
                                self.hub.apply_agent(&w, &ag);
                                if !self.views.contains_key(&tab) {
                                    self.load_view(&tab);
                                }
                                self.set_active(&tab);
                                let (p, mo, n_tools) = {
                                    let s = lock(&w.set);
                                    (s.provider.clone(), s.model.clone(), s.tools.len())
                                };
                                let desc = if ag.description.is_empty() { String::new() } else { format!(" - {}", ag.description) };
                                self.note(&tab, format!("agent {}{desc} · {} · {n_tools} tools", ag.name, crate::providers::display(&p, &mo)));
                            }
                            Err(e) => self.err(&a, e),
                        }
                    }
                }
            }
            "/commands" => {
                let list = custom_commands(&m.cwd());
                self.note(&a, if list.is_empty() {
                    "no custom commands: add <name>.md to .qh/commands/ (project) or ~/.config/qh/commands/; \
$ARGUMENTS is replaced by what you type after the command".into()
                } else {
                    list.iter().map(|(n, p)| format!("/{n}  {}", p.display())).collect::<Vec<_>>().join("\n")
                });
            }
            _ => match custom_commands(&m.cwd()).into_iter().find(|(n, _)| *n == cmd[1..]) {
                Some((_, path)) => {
                    let body = std::fs::read_to_string(&path).unwrap_or_default();
                    let text = if body.contains("$ARGUMENTS") { body.replace("$ARGUMENTS", arg) }
                               else if arg.is_empty() { body } else { format!("{body}\n\n{arg}") };
                    self.hub.send(&a, &expand_mentions(text.trim()), "user", 0, None);
                }
                None => self.err(&a, format!("unknown command {cmd}, try /help or /commands")),
            },
        }
    }

    // ---- drawing ----------------------------------------------------------

    /// Commands matching what's typed, while a bare `/word` is being typed.
    fn suggestions(&self) -> Vec<(String, String)> {
        let typed: String = self.input.iter().collect();
        if self.secret.is_some() || !typed.starts_with('/') {
            return vec![];
        }
        // after a command (or on an exact one): its subcommands, until you type past the word
        let cmd = typed.split(' ').next().unwrap_or("");
        let cmd = if cmd == "/providers" { "/provider" } else if cmd == "/cd" { "/cwd" } else { cmd };
        let rest = typed.split_once(' ').map(|(_, r)| r).unwrap_or("");
        let subs: Vec<(String, String)> = SUBCOMMANDS.iter()
            .filter(|(c, _)| {
                let (head, tail) = c.split_once(' ').unwrap_or((c, ""));
                let fixed = tail.split('<').next().unwrap_or("");
                head == cmd && fixed.starts_with(rest) && !(rest == fixed && tail.len() > fixed.len())
            })
            .map(|(c, d)| (c.to_string(), d.to_string())).collect();
        if typed.contains(' ') {
            // what's typed exactly, highlighted first: Enter on `/mode auto` runs auto, not auto-edit
            let mut subs = subs;
            subs.sort_by_key(|(c, _)| *c != typed);
            return subs;
        }
        let cwd = self.hub.get(&self.active).map(|m| m.cwd()).unwrap_or_default();
        let mut out: Vec<(String, String)> = COMMANDS.iter().filter(|(c, _)| c.starts_with(&typed))
            .map(|(c, d)| (c.to_string(), d.to_string())).collect();
        for (n, p) in custom_commands(&cwd) {
            let c = format!("/{n}");
            if c.starts_with(&typed) && !out.iter().any(|(x, _)| *x == c) {
                out.push((c, format!("custom · {}", p.file_name().unwrap_or_default().to_string_lossy())));
            }
        }
        out.sort_by_key(|(c, _)| *c != typed); // an exact match first, so it's the highlighted one
        if out.first().is_some_and(|(c, _)| *c == typed) {
            out.extend(subs);
        }
        out
    }

    fn draw(&mut self, f: &mut Frame) {
        self.draw_ui(f);
        if let Some((a, b)) = self.sel {
            let buf = f.buffer_mut();
            for (x, y) in sel_cells(a, b, buf.area) {
                if let Some(c) = buf.cell_mut((x, y)) {
                    c.set_style(Style::new().add_modifier(Modifier::REVERSED));
                }
            }
            self.screen = Some(buf.clone());
        }
    }

    fn draw_ui(&mut self, f: &mut Frame) {
        let [tabs, body, input_box, status, foot] = Layout::vertical([
            Constraint::Length(1), Constraint::Min(1), Constraint::Length(3), Constraint::Length(1), Constraint::Length(1),
        ]).areas(f.area());
        self.tab_hits = self.draw_tabs(f, tabs);
        self.body = body;
        let (panes, side_area) = if self.side.is_some() && self.team_view.is_none() && self.map.is_none() {
            let [p, s] = Layout::horizontal([Constraint::Percentage(58), Constraint::Percentage(42)]).areas(body);
            (p, Some(s))
        } else if self.show_log {
            let [p, l] = Layout::horizontal([Constraint::Percentage(62), Constraint::Percentage(38)]).areas(body);
            let block = Block::bordered().title(" message log ").border_style(Style::new().fg(theme::dim()));
            let inner = block.inner(l);
            f.render_widget(block, l);
            let lines: Vec<Line> = self.log.iter().map(|s| Line::raw(s.as_str())).collect();
            let skip = lines.len().saturating_sub(inner.height as usize);
            f.render_widget(Paragraph::new(lines[skip..].to_vec()).wrap(ratatui::widgets::Wrap { trim: false }), inner);
            (p, None)
        } else {
            (body, None)
        };
        self.side_rect = side_area.unwrap_or_default();
        let shown = self.shown();
        if let Some(mut tv) = self.team_view.take() {
            let cwd = self.hub.get(&self.active).map(|m| m.cwd()).unwrap_or_default();
            tv.draw(f, panes, &self.hub, &cwd);
            self.team_view = Some(tv);
        } else if let Some(mut map) = self.map.take() {
            map.draw(f, panes, &self.hub);
            self.map = Some(map);
        } else if self.grid && shown.len() > 1 {
            let rows = if shown.len() > 2 { 2 } else { 1 };
            let row_areas = Layout::vertical(vec![Constraint::Fill(1); rows]).split(panes);
            for (i, name) in shown.iter().enumerate() {
                let r = row_areas[if rows == 2 { i / 2 } else { 0 }];
                let in_row = if rows == 2 { if i / 2 == 0 { 2 } else { shown.len() - 2 } } else { shown.len() };
                let cells = Layout::horizontal(vec![Constraint::Fill(1); in_row]).split(r);
                let cell = cells[if rows == 2 { i % 2 } else { i }];
                self.draw_pane(f, name, cell);
            }
        } else {
            let a = self.active.clone();
            self.draw_pane(f, &a, panes);
        }
        if let Some(area) = side_area {
            self.draw_side(f, area);
        }
        f.render_widget(Paragraph::new(self.status_line()).style(Style::new().fg(theme::dim())), status);
        let side_focused = side_area.is_some() && self.side.as_ref().is_some_and(|s| s.focused);
        let prompt = "› ";
        let pc = if side_focused { theme::dim() } else if self.in_team_space() { theme::ink() } else { theme::orange() };
        let text_st = if side_focused { Style::new().fg(theme::dim()) } else { Style::new() };
        // what the active session is doing, on the input box where the eye already is
        // the chat's own spinner says what the active tab does; the box only flags a hidden pane's work
        let doing: Option<&str> = None;
        let mut input_block = Block::new().borders(Borders::TOP | Borders::BOTTOM).border_style(theme::fg(theme::line()));
        if let Some(d) = doing {
            input_block = input_block.title(Span::styled(d, Style::new().fg(if side_focused { theme::dim() } else { theme::orange() })));
        }
        let input = input_block.inner(input_box);
        // an API key being typed is never drawn
        let text: String = if self.secret.is_some() { "•".repeat(self.input.len()) } else { self.input.iter().collect() };
        let before: usize = self.input[..self.cur].iter().map(|c| c.width().unwrap_or(0)).sum();
        let w = input.width.saturating_sub(3) as usize;
        let (shown_text, cx) = if before > w {
            let skip = before - w;
            let mut acc = 0;
            let s: String = text.chars().skip_while(|c| { acc += c.width().unwrap_or(0); acc <= skip }).collect();
            (s, w)
        } else {
            (text, before)
        };
        let chips: String = self.chips.iter().enumerate()
            .map(|(i, c)| format!("[image {}: {}] ", i + 1, crate::image::size(crate::image::bytes_of(c)))).collect();
        let cx = cx + chips.len();
        let line = if !chips.is_empty() {
            Line::from(vec![Span::styled(prompt, Style::new().fg(pc)), Span::styled(chips, Style::new().fg(if side_focused { theme::dim() } else { theme::orange() })), Span::styled(shown_text, text_st)])
        } else if self.input.is_empty() {
            let tip = self.suggestion().filter(|_| self.secret.is_none());
            Line::from(vec![Span::styled(prompt, Style::new().fg(pc)), Span::styled(match (&self.secret, &tip) {
                (Some(p), _) => format!("API key for {p} (hidden, Esc cancels)"),
                (None, Some(t)) => format!("{t}   (Tab)"),
                (None, None) => "message, /help, @file to attach".into(),
            }, Style::new().fg(theme::dim()).add_modifier(if tip.is_some() { Modifier::ITALIC } else { Modifier::empty() }))])
        } else {
            Line::from(vec![Span::styled(prompt, Style::new().fg(pc)), Span::styled(shown_text, text_st)])
        };
        // keys go to the team screen while it's open: a prompt and cursor would say they don't
        if self.team_view.is_none() { f.render_widget(Paragraph::new(line), input) }
        f.render_widget(input_block, input_box);
        if self.team_view.is_none() && !side_focused { f.set_cursor_position((input.x + 2 + cx as u16, input.y)) }
        // three hints for the moment; ⌃K has everything else
        let working = self.hub.get(&self.active).is_some_and(|m| matches!(m.status(), "working" | "waiting-model"));
        let hints = if working {
            format!("Esc stop   {} replies only   {} everything", ctrl_key('R'), ctrl_key('K'))
        } else if self.hub.names().len() > 1 {
            format!("{} tabs   {} mode   {} everything", shift_key("←/→"), shift_key("Tab"), ctrl_key('K'))
        } else {
            format!("{} mode   {} projects   {} everything", shift_key("Tab"), ctrl_key('P'), ctrl_key('K'))
        };
        // a newer qh: a standing notice at the right end of the bottom line, over the hints
        let foot = match crate::update::available() {
            Some(v) => {
                let note = format!(" Update available ({v})! Run: {} ", crate::update::how());
                let w = (note.chars().count() as u16).min(foot.width);
                let [rest, right] = Layout::horizontal([Constraint::Min(0), Constraint::Length(w)]).areas(foot);
                f.render_widget(Paragraph::new(note).style(Style::new().fg(theme::orange())), right);
                rest
            }
            None => foot,
        };
        f.render_widget(Paragraph::new(hints).style(Style::new().fg(theme::dim())), foot);
        let sugg = if side_focused { vec![] } else { self.suggestions() };
        if !sugg.is_empty() && self.picker.is_none() {
            let rows = sugg.len().min(12) as u16;
            let pad = sugg.iter().map(|(c, _)| c.chars().count()).max().unwrap_or(14).max(14);
            let wide = sugg.iter().map(|(_, d)| pad + d.chars().count() + 4).max().unwrap_or(70) as u16;
            let r = Rect { x: input.x, y: input.y.saturating_sub(rows + 2), width: input.width.min(wide.max(40)), height: rows + 2 };
            let top = self.sugg_sel.saturating_sub(rows as usize - 1);
            let lines: Vec<Line> = sugg.iter().enumerate().skip(top).take(rows as usize).map(|(i, (c, d))| {
                let st = if i == self.sugg_sel { Style::new().add_modifier(Modifier::REVERSED) } else { Style::new() };
                Line::from(vec![Span::styled(format!("{c:<pad$}"), st.fg(theme::ink()).add_modifier(Modifier::BOLD)), Span::styled(format!(" {d}"), st.fg(theme::dim()))])
            }).collect();
            f.render_widget(Clear, r);
            f.render_widget(Paragraph::new(lines).block(Block::bordered().border_style(Style::new().fg(theme::dim()))
                .title_bottom(Line::styled(" ↑↓ · Tab fill · Enter run ", Style::new().fg(theme::dim())))), r);
        }
        self.picker_rows = self.picker.as_ref().map(|p| draw_picker(f, p));
        if let Some(c) = self.confirms.front() {
            draw_confirm(f, c, self.confirms.len());
        }
    }

    fn draw_tabs(&self, f: &mut Frame, area: Rect) -> Vec<(u16, u16, String)> {
        let team = self.in_team_space();
        let accent = if team { theme::ink() } else { theme::orange() };
        // which space you're in, always in the corner
        let chip = if !team_ui() {
            String::new()
        } else if team {
            format!(" ◆ {} ", crate::team::repo().unwrap_or_default().rsplit('/').next().unwrap_or("team"))
        } else {
            let waiting = crate::team::needs_you().then_some(());
            format!(" ◇ personal{} ", if waiting.is_some() { " · team needs you ^Space" } else { "" })
        };
        // the q-eye: what the session you're looking at is doing, at a glance
        let st = self.hub.get(&self.active).map(|m| m.status()).unwrap_or("idle");
        f.render_widget(Paragraph::new(eye_mark(st)), Rect { width: 4.min(area.width), ..area });
        let area = Rect { x: area.x + 4, width: area.width.saturating_sub(4), ..area };
        let chip_w = if chip.is_empty() { 0 } else { chip.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>() as u16 + 1 };
        f.render_widget(Paragraph::new(Line::styled(chip.as_str(), if team {
            theme::inverted()
        } else { Style::new().fg(theme::dim()) })), Rect { width: chip_w.min(area.width), ..area });
        let area = Rect { x: area.x + chip_w, width: area.width.saturating_sub(chip_w), ..area };
        let mut names = self.tabs();
        if team { names.insert(0, MAP_TAB.to_string()) }
        let labels: Vec<(String, bool, bool)> = names.iter().map(|n| {
            if n == MAP_TAB { return (" map ".to_string(), self.team_view.is_some(), false) }
            let st = self.hub.get(n).map(|m| m.status()).unwrap_or("idle");
            let unread = self.views.get(n).is_some_and(|v| v.unread) && *n != self.active;
            (format!(" {n}{}{} ", icon(st), if unread { " ●" } else { "" }), *n == self.active && !(team && self.team_view.is_some()), unread)
        }).collect();
        let widths: Vec<usize> = labels.iter().map(|l| l.0.chars().map(|c| c.width().unwrap_or(0)).sum::<usize>() + 1).collect();
        // scroll the strip so the active tab is always visible
        let act = labels.iter().position(|l| l.1).unwrap_or(0);
        let mut start = 0;
        while start < act && widths[start..=act].iter().sum::<usize>() > area.width as usize {
            start += 1;
        }
        let mut spans = vec![];
        let mut hits = vec![];
        let mut x = area.x;
        if start > 0 {
            spans.push(Span::styled("‹", Style::new().fg(theme::dim())));
            x += 1;
        }
        for (i, (label, active, unread)) in labels[start..].iter().enumerate() {
            let w = widths[start + i] as u16;
            hits.push((x, x + w, names[start + i].clone()));
            x += w;
            let st = if *active {
                Style::new().fg(Color::Black).bg(accent).add_modifier(Modifier::BOLD)
            } else if *unread {
                Style::new().fg(accent)
            } else {
                Style::new().fg(theme::dim())
            };
            spans.push(Span::styled(label.as_str(), st));
            spans.push(Span::raw(" "));
        }
        f.render_widget(Paragraph::new(Line::from(spans)), area);
        hits
    }

    /// Wheel scrolls the chat (or the picker), clicks pick tabs, picker rows and map nodes.
    fn mouse(&mut self, ev: event::MouseEvent) {
        use event::{MouseButton, MouseEventKind as K};
        let (col, row) = (ev.column, ev.row);
        match ev.kind {
            K::ScrollUp | K::ScrollDown => {
                let up = matches!(ev.kind, K::ScrollUp);
                if let Some(p) = self.picker.as_mut() {
                    p.sel = if up { p.sel.saturating_sub(1) } else { (p.sel + 1).min(p.hits().len().saturating_sub(1)) };
                } else if self.team_view.is_some() {
                    // the wheel moves through the team screen, not the chat hidden behind it
                    self.key(KeyEvent::new(if up { KeyCode::Up } else { KeyCode::Down }, Mods::NONE));
                } else if self.map.is_none() {
                    let in_side = self.side_rect.width > 0
                        && col >= self.side_rect.x && col < self.side_rect.right()
                        && row >= self.side_rect.y && row < self.side_rect.bottom();
                    if in_side {
                        if let Some(s) = self.side.as_mut() {
                            s.view.scroll = if up { s.view.scroll + 3 } else { s.view.scroll.saturating_sub(3) };
                        }
                    } else {
                        let a = self.active.clone();
                        let v = self.view(&a);
                        v.scroll = if up { v.scroll + 3 } else { v.scroll.saturating_sub(3) };
                    }
                }
            }
            // drag to select, like a terminal without mouse capture: lifting the button copies it
            K::Drag(MouseButton::Left) if self.picker.is_none() && self.map.is_none() => {
                let start = self.sel.map(|(a, _)| a).unwrap_or((col, row));
                self.sel = Some((start, (col, row)));
            }
            K::Up(MouseButton::Left) => {
                if let (Some((a, b)), Some(buf)) = (self.sel.take(), self.screen.take()) {
                    if a != b {
                        let text = sel_text(&buf, a, b);
                        if !text.trim().is_empty() {
                            let how = copy_text(&text);
                            let a = self.active.clone();
                            self.note(&a, format!("copied {} characters{how}", text.chars().count()));
                        }
                    }
                }
                self.sel = None;
            }
            K::Down(MouseButton::Left) if self.picker.is_none() && self.team_view.as_mut().is_some_and(|tv| tv.click(col, row)) => {}
            K::Down(MouseButton::Left) => {
                self.sel = (self.picker.is_none() && self.map.is_none() && row > 0).then_some(((col, row), (col, row)));
                self.screen = None;
                if let Some(p) = self.picker.as_mut() {
                    if let Some((r, top)) = self.picker_rows {
                        if row >= r.y && row < r.y + r.height && col >= r.x && col < r.x + r.width {
                            let i = p.rows().get(top + (row - r.y) as usize).and_then(|x| x.0).unwrap_or(usize::MAX);
                            if i < p.hits().len() {
                                if p.sel == i {
                                    return self.key(KeyEvent::new(KeyCode::Enter, Mods::NONE));
                                }
                                p.sel = i;
                            }
                        }
                    }
                    return;
                }
                if let Some(map) = self.map.as_mut() {
                    if let Some(id) = map.hit(self.body, col, row) {
                        let ids = map.ids(&self.hub);
                        let i = ids.iter().position(|x| *x == id).unwrap_or(0);
                        if map.sel == i && self.hub.get(&id).is_some() {
                            self.map = None;
                            return self.set_active(&id);
                        }
                        map.sel = i;
                    }
                    return;
                }
                if row == 0 {
                    if let Some((_, _, n)) = self.tab_hits.iter().find(|(a, b, _)| col >= *a && col < *b).cloned() {
                        if n == MAP_TAB { self.open_map() } else { self.team_view = None; self.set_active(&n) }
                    }
                } else if self.side_rect.width > 0 {
                    let in_side = col >= self.side_rect.x && col < self.side_rect.right()
                        && row >= self.side_rect.y && row < self.side_rect.bottom();
                    if let Some(s) = self.side.as_mut() {
                        s.focused = in_side;
                    }
                }
            }
            _ => {}
        }
    }

    /// Every project you've used: the ones with open tabs, then recent ones.
    fn project_picker(&self) -> Picker {
        let mut roots: Vec<std::path::PathBuf> = vec![];
        for n in self.hub.names() {
            if let Some(m) = self.hub.get(&n) {
                let r = crate::teamview::project_root(&m.cwd());
                if !roots.contains(&r) { roots.push(r) }
            }
        }
        let recent = recent_projects();
        for (p, _) in &recent {
            if !roots.contains(p) && p.is_dir() { roots.push(p.clone()) }
        }
        let used = |p: &std::path::Path| recent.iter().find(|(r, _)| r == p).map(|(_, t)| *t).unwrap_or(0);
        roots.sort_by_key(|p| (*p != self.project, std::cmp::Reverse(used(p))));
        let mut team = vec![];
        let mut personal = vec![];
        for r in roots {
            let name = r.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| r.display().to_string());
            let tabs = self.hub.names().into_iter().filter(|n| self.hub.get(n).is_some_and(|m| crate::teamview::project_root(&m.cwd()) == r)).count();
            let here = if r == self.project { "  ◂ here" } else { "" };
            let repo = crate::team::github_repo(&r).map(|(_, x)| x).filter(|x| crate::team::enabled(x));
            match repo {
                Some(repo) => {
                    let what = match crate::team::glance(&repo) {
                        Some((on, waiting)) => format!("{}{}",
                            if on.is_empty() { "nobody else online".to_string() } else { format!("● {}", on.join(", ")) },
                            if waiting > 0 { format!(" · {waiting} waiting") } else { String::new() }),
                        None => "○ not connected".into(),
                    };
                    team.push((format!("open {}", r.display()), format!("{name:<20} {what}{here}"), "Team".to_string()));
                }
                None => {
                    let when = match used(&r) { 0 => String::new(), t => format!(" · {}", ago(t)) };
                    let n = if tabs == 0 { "closed".to_string() } else { format!("{tabs} session{}", if tabs == 1 { "" } else { "s" }) };
                    personal.push((format!("open {}", r.display()), format!("{name:<20} {n}{when}{here}"), "Personal".to_string()));
                }
            }
        }
        let mut all = team;
        all.extend(personal);
        all.push((format!("browse {}", crate::config::home().display()), "+ Open another folder…".into(), String::new()));
        Picker { title: "projects (Ctrl+P)", cmd: "/project".into(), all, filter: String::new(), sel: 0, cur: String::new() }
    }

    fn in_team_space(&self) -> bool {
        team_ui() && crate::team::running() && crate::team::enabled_for(&self.project)
    }

    fn open_map(&mut self) {
        if !team_ui() { let a = self.active.clone(); return self.note(&a, TEAM_ELSEWHERE) }
        let cwd = self.hub.get(&self.active).map(|m| m.cwd()).unwrap_or_default();
        self.team_view = Some(crate::teamview::TeamView::open(&cwd));
    }

    /// Ctrl+Space: from your own work to the team's and back, instantly. Both keep running.
    fn flip_space(&mut self) {
        let a = self.active.clone();
        if !team_ui() { return self.note(&a, TEAM_ELSEWHERE) }
        if self.in_team_space() || crate::team::enabled_for(&self.project) {
            self.map_was_open = self.team_view.is_some();
            self.team_view = None;
            // a project can turn into a team one after it was noted as personal
            let ok = |p: &std::path::Path| !p.as_os_str().is_empty() && !crate::team::enabled_for(p);
            if !ok(&self.last_personal) {
                match recent_projects().into_iter().map(|(p, _)| p).find(|p| ok(p) && *p != self.project) {
                    Some(p) => self.last_personal = p,
                    None => return self.note(&a, "no personal project yet: Ctrl+P opens one, then Ctrl+Space or Ctrl+] flips between them"),
                }
            }
            let p = self.last_personal.clone();
            self.open_project(&p);
        } else {
            if self.last_team.as_os_str().is_empty() || !crate::team::enabled_for(&self.last_team) {
                // a team project used before, if any
                match recent_projects().into_iter().map(|(p, _)| p).find(|p| crate::team::enabled_for(p)) {
                    Some(p) => self.last_team = p,
                    None => return self.note(&a, "no team project yet: /team starts one or joins a friend's"),
                }
            }
            let p = self.last_team.clone();
            self.open_project(&p);
            if self.map_was_open || self.team_view.is_none() && crate::team::running() { self.open_map() }
        }
    }

    /// Show a project: its last-used tab, or a new session there. Its team connects if it's a
    /// team project; everything else keeps running in the background.
    fn open_project(&mut self, dir: &std::path::Path) {
        let root = crate::teamview::project_root(dir);
        let mine: Vec<String> = self.hub.names().into_iter()
            .filter(|n| self.hub.get(n).is_some_and(|m| crate::teamview::project_root(&m.cwd()) == root)).collect();
        let pick = self.recent.iter().find(|n| mine.contains(n)).cloned().or_else(|| mine.first().cloned());
        let name = match pick {
            Some(n) => n,
            None => {
                let base: String = root.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or("project".into())
                    .chars().map(|c| if c.is_whitespace() { '-' } else { c }).collect();
                let names = self.hub.names();
                let name = std::iter::once(base.clone()).chain((2..).map(|i| format!("{base}-{i}"))).find(|n| !names.contains(n)).unwrap();
                if let Err(e) = self.hub.add(&name, None, "", "", None, false, Some(root.clone())) {
                    let a = self.active.clone();
                    return self.err(&a, e);
                }
                self.load_view(&name);
                name
            }
        };
        self.set_active(&name);
        if crate::team::enabled_for(&root) && !crate::team::github_repo(&root).is_some_and(|(_, r)| crate::team::running_for(&r)) {
            match self.start_team_in(&name) {
                Ok(s) => self.note(&name, s),
                Err(e) => self.err(&name, format!("team: {e}")),
            }
        }
        self.hub.save();
    }

    /// Issue #n in its own branch and folder (a git worktree next to the project) with its own
    /// session, so it never collides with anyone's work on main. Returns the new tab's name.
    fn start_task(&mut self, cwd: &std::path::Path, n: u64, title: &str) -> Result<String, String> {
        let (root, _) = crate::team::github_repo(cwd).ok_or("this folder isn't a GitHub project")?;
        let slug: String = title.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect::<String>()
            .split('-').filter(|w| !w.is_empty()).take(5).collect::<Vec<_>>().join("-");
        let branch = format!("qh/{n}-{slug}");
        let dir = crate::teamview::tasks_dir(&root).join(n.to_string());
        let git = |args: &[&str]| crate::platform::git().current_dir(&root).args(args)
            .stdin(std::process::Stdio::null()).output().map_err(|e| e.to_string())
            .and_then(|o| if o.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&o.stderr).trim().to_string()) });
        if !dir.exists() {
            let _ = std::fs::create_dir_all(dir.parent().unwrap_or(&dir));
            let d = dir.to_string_lossy().to_string();
            git(&["worktree", "add", "-q", "-b", &branch, &d]).or_else(|_| git(&["worktree", "add", "-q", &d, &branch]))
                .map_err(|e| format!("couldn't make a folder for #{n}: {e}"))?;
        }
        let name = format!("issue{n}");
        if self.hub.get(&name).is_none() {
            self.hub.add(&name, None, "", "", None, false, Some(dir.clone()))?;
        }
        let m = self.hub.get(&name).ok_or("couldn't open the session")?;
        self.hub.set_role(&m, &format!("#{n} {title}"));
        let text = format!(
            "You're working on GitHub issue #{n}: {title}\n\
You're in your own folder on branch {branch}, so other sessions and teammates aren't affected.\n\
Read the issue with `gh issue view {n}`, fix it, run the tests and commit.\n\
When it's done, tell me what you changed. Don't push or open a pull request until I say so; \
then it's `git push -u origin {branch}` and `gh pr create --fill`.");
        self.view(&name).push(Item::User(text.clone()));
        self.hub.send(&name, &text, "user", 0, None);
        crate::team::log(&format!("you started #{n} in {name} (branch {branch})"));
        Ok(name)
    }

    /// Share this hub's sessions as presence on the active tab's repo.
    fn start_team(&self) -> Result<String, String> {
        self.start_team_in(&self.active.clone())
    }

    /// Connect the team of the project `tab` is in (its notes go to that tab).
    fn start_team_in(&self, tab: &str) -> Result<String, String> {
        self.start_team_at(self.hub.get(tab).map(|m| m.cwd()).unwrap_or_default(), tab, false)
    }

    /// Connect the team of the project at `cwd`, which needn't have a tab open (its notes go to `tab`).
    fn start_team_at(&self, cwd: std::path::PathBuf, tab: &str, background: bool) -> Result<String, String> {
        let (hub, a) = (self.hub.clone(), tab.to_string());
        let root = crate::team::github_repo(&cwd).map(|(r, _)| r).unwrap_or_else(|| cwd.clone());
        let (root2, root6) = (root.clone(), root.clone());
        let summary = Box::new(move || {
            // only this project's sessions: other projects are none of this team's business
            let members: Vec<_> = lock(&hub.members).iter().filter(|m| crate::teamview::in_project(&m.cwd(), &root)).cloned().collect();
            let sessions: Vec<Value> = members.iter().map(|m| {
                let (topic, now, files) = crate::teamview::session_info(&hub, m, &root);
                serde_json::json!({"name": m.name, "status": m.status(), "role": lock(&m.purpose).clone(),
                                   "topic": topic, "now": now, "files": files, "branch": crate::teamview::branch(&m.cwd())})
            }).collect();
            // the recent conversation of each session, text only, so teammates can follow along
            let mut transcripts = serde_json::Map::new();
            for m in &members {
                let msgs = lock(&m.msgs);
                let rows: Vec<Value> = msgs.iter().filter(|x| matches!(context::role(x), "user" | "assistant"))
                    .filter(|x| !context::content(x).trim().is_empty())
                    .rev().take(30).collect::<Vec<_>>().into_iter().rev()
                    .map(|x| serde_json::json!([context::role(x), context::content(x).chars().take(1500).collect::<String>()])).collect();
                transcripts.insert(m.name.clone(), rows.into());
            }
            // paths relative to the project, so the same file matches on everyone's machine
            let files: Vec<String> = hub.claimed_files().into_iter().filter(|f| crate::teamview::in_project(std::path::Path::new(f), &root))
                .map(|f| crate::teamview::rel(&root, &f)).collect();
            serde_json::json!({"sessions": sessions, "files": files, "transcripts": transcripts})
        });
        let (h1, h2, h3, h4, a1, a2) = (self.hub.clone(), self.hub.clone(), self.hub.clone(), self.hub.clone(), a.clone(), a.clone());
        let (h5, h6, h7) = (self.hub.clone(), self.hub.clone(), self.hub.clone());
        let notify_cfg = self.hub.cfg.notify.clone();
        let hooks = crate::team::Hooks {
            answer: std::sync::Arc::new(move |q: crate::team::Question| {
                // a read-only copy of the asked session answers; the session itself carries on
                let hub = h5.clone();
                std::thread::spawn(move || {
                    let who = if q.from_session.is_empty() { q.from.clone() } else { format!("{}/{}", q.from, q.from_session) };
                    let Some(m) = hub.get(&q.session).or_else(|| hub.names().first().and_then(|n| hub.get(n))) else {
                        crate::team::reply(&q, "(not answered: that session is closed)", &[], false);
                        return;
                    };
                    let (text, relied, promise) = crate::engine::answer_question(&hub, &m, &who, &q.text);
                    if team_ui() { hub.emit(&m.name, Event::Notice(format!("answered {who}: {}", text.lines().next().unwrap_or("").chars().take(100).collect::<String>()))); }
                    crate::team::reply(&q, &text, &relied, promise);
                });
            }),
            answered: Box::new(move |session: &str, text: &str| {
                // busy: it reads the answer before its next model call; idle: it's woken with it
                // (ctl held while queueing: the turn's end takes the queue under the same lock)
                // a decision kept over a restart may name a tab that isn't open now: it waits for
                // a session in this project's next turn, never wakes one that didn't ask (or one
                // in another project, which would act on it in the wrong checkout)
                let (m, asked) = match h6.get(session) {
                    Some(m) => (m, true),
                    None => match fallback_session(&h6, &root6) { Some(m) => (m, false), None => return },
                };
                let c = lock(&m.ctl);
                if c.running || !asked {
                    crate::team::queue_answer(&m.name, text);
                } else {
                    drop(c);
                    h6.send(&m.name, text, "user", 0, None);
                }
            }),
            say: Box::new(move |s: String| if team_ui() { h1.emit(&a1, Event::Notice(s)) }),
            deliver: Box::new(move |session: &str, text: &str| {
                // accepted work runs where it was sent, else in a session of this project: never
                // in another project's tab, which would do it in the wrong checkout
                let Some(m) = h2.get(session).or_else(|| fallback_session(&h2, &root2)) else {
                    crate::team::log(&format!("accepted work for your {session} not started: no session of this project is open"));
                    return;
                };
                h2.send(&m.name, text, "user", 0, None);
            }),
            ask: Box::new(move |i: &crate::team::Incoming| {
                if crate::team::focusing().is_some() { return } // held: focus ending says what waited
                let what = format!("{} {} your {}: \"{}\"", i.from, if i.question.is_some() { "asks" } else { "sent a request for" }, i.session,
                                   i.text.chars().filter(|c| !c.is_control()).take(200).collect::<String>());
                if team_ui() {
                    h3.emit(&a2, Event::Notice(format!("⚑ {what} · nothing runs until you accept: {} → Requests", ctrl_key('T'))))
                } else {
                    // solo: the one thing that crosses over, outside the terminal
                    crate::notify::send(crate::notify::mode(&notify_cfg), &format!("qh team: {what} · open `qh team` to answer"))
                }
            }),
            refresh: Box::new(move || h4.emit("", Event::Changed)),
            changed: Box::new(move |_| h7.emit("", Event::Changed)),
        };
        let started = crate::team::start(&cwd, summary, hooks, background);
        // not through `say`, which only reaches the screen in `qh team`, nor in what we return, which
        // several callers don't show: plain qh, qh serve and the desktop app must see this too
        if started.is_ok() {
            if let Some(w) = crate::team::github_repo(&cwd).and_then(|(_, r)| crate::team::store_warning(&r)) {
                self.hub.emit(tab, Event::Notice(w));
            }
        }
        started
    }

    fn status_line(&self) -> String {
        let Some(m) = self.hub.get(&self.active) else { return String::new() };
        let s = lock(&m.set);
        let (profile, think) = (s.profile.clone(), match (s.think, s.effort.as_str()) {
            (false, _) => String::new(),
            (true, "") => " · think".to_string(),
            (true, e) => format!(" · think:{e}"),
        });
        drop(s);
        let live = m.live_tokens();
        let ctx = self.hub.ctx_for(&m, false).0 as u64;
        let bar = (20 * live / ctx.max(1)).min(20) as usize;
        let tps = lock(&m.turn).tps;
        let busy = self.hub.names().iter().filter(|n| **n != self.active)
            .filter(|n| self.hub.get(n).is_some_and(|m| m.status() != "idle")).count();
        let holder = lock(&self.hub.holder).clone();
        let mode = self.hub.mode_name();
        let cwd = m.cwd();
        let home = crate::config::home();
        let dir = cwd.strip_prefix(&home).map(|r| format!("~/{}", r.display())).unwrap_or_else(|_| cwd.display().to_string());
        let dir = if dir.chars().count() > 28 {
            let parts: Vec<&str> = dir.rsplit(['/', '\\']).take(2).collect();
            format!("…/{}/{}", parts.get(1).unwrap_or(&""), parts[0])
        } else { dir };
        let profile = if profile == self.hub.cfg.profile { String::new() } else { format!(" · {profile}") };
        // name, role and model are in the pane's title
        let mut out = format!(" {dir} · [{mode}]{profile}{think} · [{}{}] {live}/{ctx}",
                              "█".repeat(bar), "░".repeat(20 - bar));
        let (usage, pct) = { let t = lock(&m.turn); (t.usage, t.plan_pct) };
        out += &usage.status();
        if let Some(p) = pct { out += &format!(" · plan {p:.0}%") }
        if tps > 0.0 { out += &format!(" · {tps} tok/s") }
        if !holder.is_empty() { out += &format!(" · model: {holder}") }
        if busy > 0 { out += &format!(" · {busy} other busy") }
        let bg = crate::bg::running(&m.name);
        if bg > 0 { out += &format!(" · {bg} bg") }
        if self.hub.paused.load(std::sync::atomic::Ordering::Relaxed) { out += " · PAUSED" }
        if m.status() == "held" { out += &format!(" · held (> {MAX_HOPS} hops): /release") }
        if team_ui() { if let Some(t) = crate::team::status_line() { out += &format!(" · {t}") } }
        out
    }

    /// Wrap only as many items as fit, walking up from the newest.
    /// A session's chat in a bordered pane titled with its name, role, status and model;
    /// the active one's border is the accent colour.
    fn draw_pane(&mut self, f: &mut Frame, name: &str, area: Rect) {
        let title = self.hub.get(name).map(|m| {
            let role = lock(&m.purpose).clone();
            let role = if role.is_empty() { String::new() } else { format!(" · {role}") };
            let model = { let s = lock(&m.set); crate::providers::display(&s.provider, &s.model) };
            let status = if m.status() == "working" && m.thinking.load(std::sync::atomic::Ordering::Relaxed) { "thinking" } else { m.status() };
            let br = crate::worktree::branch(&m.cwd()).map(|b| format!(" · ⎇ {b}")).unwrap_or_default();
            format!(" {}{}{role}{br} · {status} · {model} ", name, icon(m.status()))
        }).unwrap_or_default();
        // no box: a hairline on top carries the title, bold ink on the pane you're in
        let tst = if name == self.active { theme::bold(theme::ink()) } else { theme::fg(theme::dim()) };
        let block = Block::new().borders(Borders::TOP).border_style(theme::fg(theme::line())).title(Span::styled(title, tst));
        let inner = block.inner(area);
        f.render_widget(block, area);
        self.draw_chat(f, name, inner);
    }

    fn draw_chat(&mut self, f: &mut Frame, name: &str, area: Rect) {
        let replies = self.replies;
        let spin = self.spinner(name);
        // stopped without a Done (Esc): nothing will flush the queue but this
        if spin.is_none() && self.queued.contains_key(name) && self.hub.get(name).is_some_and(|m| !lock(&m.ctl).running) {
            self.flush_queued(name);
        }
        let head = self.welcome(name, area.width.saturating_sub(2) as usize);
        let pinned: Vec<Line<'static>> = self.queued.get(name).into_iter().flatten().map(|q| {
            let w = area.width.saturating_sub(14) as usize;
            Line::from(vec![Span::styled("› ", theme::fg(theme::dim())), Span::styled(clip(&first_line(q), w), theme::fg(theme::ink2())),
                            Span::styled("  queued", theme::fg(theme::dim()))])
        }).collect();
        let area = if !pinned.is_empty() && area.height > pinned.len() as u16 + 4 {
            let n = pinned.len() as u16;
            let [chat, rows] = Layout::vertical([Constraint::Min(1), Constraint::Length(n)]).areas(area);
            f.render_widget(Paragraph::new(pinned), Rect { x: rows.x + 1, width: rows.width.saturating_sub(1), ..rows });
            chat
        } else { area };
        let panel = self.worker_panel(name, area.width.saturating_sub(2) as usize);
        let area = if !panel.is_empty() && area.height > panel.len() as u16 + 6 {
            let n = panel.len() as u16;
            let [chat, rows] = Layout::vertical([Constraint::Min(1), Constraint::Length(n)]).areas(area);
            f.render_widget(Paragraph::new(panel), Rect { x: rows.x + 1, width: rows.width.saturating_sub(1), ..rows });
            chat
        } else { area };
        let v = self.views.entry(name.to_string()).or_default();
        let area = match spin {
            Some(line) if area.height > 4 => {
                let [chat, gap, row] = Layout::vertical([Constraint::Min(1), Constraint::Length(1), Constraint::Length(1)]).areas(area);
                let _ = gap;
                f.render_widget(Paragraph::new(line), Rect { x: row.x + 1, width: row.width.saturating_sub(1), ..row });
                chat
            }
            _ => area,
        };
        draw_view(f, v, area, replies, head);
    }

    /// Turn clocks follow the session's events: started by the first sign of work, ended by Done
    /// (which leaves a "worked for" line under the turn).
    fn tick_clock(&mut self, name: &str, ev: &Event) {
        let verb = match ev {
            Event::Token(_) => "Writing",
            Event::ToolCall { name: t, .. } => tool_verb(t),
            Event::Done { .. } => {
                if let Some(c) = self.clocks.remove(name) {
                    let secs = c.start.elapsed().as_secs();
                    if secs >= 2 {
                        let tok = if c.chars >= 400 { format!(" · ↓ {} tokens", short_num(c.chars / 4)) } else { String::new() };
                        self.view(name).push(Item::Foot(format!("✻ Worked for {}{tok}", dur(secs))));
                    }
                }
                return;
            }
            _ => return,
        };
        let c = self.clocks.entry(name.to_string()).or_insert_with(|| Clock { start: Instant::now(), chars: 0, verb });
        c.verb = verb;
        if let Event::Token(t) = ev { c.chars += t.len() }
    }

    /// Some tab on screen is working: its spinner needs frames even when nothing arrives.
    fn busy(&self) -> bool {
        self.shown().iter().any(|n| self.hub.get(n).is_some_and(|m| matches!(m.status(), "working" | "waiting-model")))
    }

    /// The turn ended: what you queued goes into the chat as your message(s), and its clock starts.
    /// After a turn you started ends, guess your next message in the background.
    fn make_suggestion(&mut self, name: &str) {
        lock(&self.suggested).remove(name);
        if !self.hub.cfg.suggestions || self.side.is_some() {
            return;
        }
        let Some(m) = self.hub.get(name) else { return };
        if lock(&m.ctl).running {
            return;
        }
        let msgs = lock(&m.msgs).clone();
        let n = msgs.len();
        let Some(last) = msgs.last() else { return };
        if context::role(last) != "assistant" || context::content(last).trim().is_empty() {
            return;
        }
        // your own last message, not one qh added ([harness] reminders, helper results)
        let Some(asked) = msgs.iter().rev().find(|x| context::role(x) == "user" && !context::content(x).starts_with('[')).map(|x| typed(context::content(x)).to_string()) else { return };
        let reply = context::content(last).to_string();
        let (hub, out, name) = (self.hub.clone(), self.suggested.clone(), name.to_string());
        std::thread::spawn(move || {
            if let Some(t) = crate::engine::suggest(&hub, &m, &asked, &reply) {
                lock(&out).insert(name, (n, t));
                hub.changed();
            }
        });
    }

    /// The active tab's suggestion, while it still fits: the tab is idle and nothing was said since.
    fn suggestion(&self) -> Option<String> {
        let m = self.hub.get(&self.active)?;
        if m.status() != "idle" {
            return None;
        }
        let n = lock(&m.msgs).len();
        lock(&self.suggested).get(&self.active).filter(|(at, _)| *at == n).map(|(_, t)| t.clone())
    }

    fn flush_queued(&mut self, name: &str) {
        let Some(q) = self.queued.remove(name) else { return };
        for line in q {
            self.view(name).push(Item::User(line));
        }
        self.start_clock(name);
    }

    /// Start a turn's clock now: you just sent something, and waiting for the model counts too.
    fn start_clock(&mut self, name: &str) {
        self.clocks.entry(name.to_string()).or_insert_with(|| Clock { start: Instant::now(), chars: 0, verb: "Thinking" });
    }

    /// `✻ Reading… (12s · ↓ 1.2k tokens · esc to stop)`, animated, while the session works.
    fn spinner(&mut self, name: &str) -> Option<Line<'static>> {
        let m = self.hub.get(name)?;
        let working = matches!(m.status(), "working" | "waiting-model");
        if !working {
            self.clocks.remove(name);
            return None;
        }
        let thinking = m.thinking.load(std::sync::atomic::Ordering::Relaxed);
        let c = self.clocks.entry(name.to_string()).or_insert_with(|| Clock { start: Instant::now(), chars: 0, verb: "Thinking" });
        let verb = if thinking { "Thinking" } else if m.status() == "waiting-model" { "Waiting for the model" } else { c.verb };
        let ms = c.start.elapsed().as_millis();
        const FRAMES: [&str; 10] = ["·", "✢", "✳", "✶", "✻", "✽", "✻", "✶", "✳", "✢"];
        let glyph = FRAMES[(ms / 120 % FRAMES.len() as u128) as usize];
        let tok = if c.chars > 0 { format!(" · ↓ {} tokens", short_num(c.chars / 4)) } else { String::new() };
        // a soft pulse on the verb, so a long wait still looks alive
        let hot = (ms / 600) % 2 == 0;
        Some(Line::from(vec![
            Span::styled(format!("{glyph} "), theme::fg(theme::orange())),
            Span::styled(format!("{verb}…"), if hot { theme::fg(theme::orange()) } else { theme::fg(theme::ink2()) }),
            Span::styled(format!(" ({}{tok} · esc to stop)", dur(c.start.elapsed().as_secs())), theme::fg(theme::dim())),
        ]))
    }

    /// Workers `parent` spawned: (name, working, last step, seconds). Finished ones stay 30 s.
    fn workers(&mut self, parent: &str) -> Vec<(String, bool, String, u64)> {
        let mut out = vec![];
        for n in self.hub.names() {
            let Some(m) = self.hub.get(&n) else { continue };
            if m.spawner != parent || n == parent { continue }
            let working = matches!(m.status(), "working" | "waiting-model" | "confirm" | "held");
            let end = self.worker_end.entry(n.clone()).or_insert(None);
            if working { *end = None } else if end.is_none() { *end = Some(Instant::now()) }
            let gone = end.is_some_and(|t| t.elapsed() >= Duration::from_secs(30));
            if gone { continue }
            let step = self.views.get(&n).and_then(|v| v.items.iter().rev().find_map(|i| match i {
                Item::Tool { title, .. } => Some(title.clone()),
                Item::Reply(r) if !working => Some(first_line(r)),
                _ => None,
            })).unwrap_or_else(|| if m.status() == "confirm" { "waiting for your yes".into() } else { "starting".into() });
            let secs = self.clocks.get(&n).map_or(0, |c| c.start.elapsed().as_secs());
            out.push((n, working, step, secs));
        }
        out
    }

    /// The live worker panel under a tab's chat: one line per worker it spawned.
    fn worker_panel(&mut self, parent: &str, w: usize) -> Vec<Line<'static>> {
        let ws = self.workers(parent);
        if ws.is_empty() { return vec![] }
        const FRAMES: [&str; 10] = ["·", "✢", "✳", "✶", "✻", "✽", "✻", "✶", "✳", "✢"];
        let ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis());
        let running = ws.iter().filter(|x| x.1).count();
        let mut lines = vec![Line::styled(format!("workers · {running} running{}", if running > 0 { " · Ctrl+X stops one" } else { "" }), theme::fg(theme::dim()))];
        for (i, (n, working, step, secs)) in ws.iter().enumerate() {
            let glyph = if *working { FRAMES[((ms / 120) as usize + i * 3) % FRAMES.len()] } else { "✓" };
            let time = if *working { format!(" · {}", dur(*secs)) } else { " · done".to_string() };
            let room = w.saturating_sub(n.chars().count() + time.chars().count() + 6);
            lines.push(Line::from(vec![
                Span::styled(format!("  {glyph} "), theme::fg(if *working { theme::orange() } else { theme::dim() })),
                Span::styled(n.clone(), theme::bold(if *working { theme::ink() } else { theme::ink2() })),
                Span::styled(format!("  {}", clip(&step.replace('\n', " "), room)), theme::fg(theme::ink2())),
                Span::styled(time, theme::fg(theme::dim())),
            ]));
        }
        lines
    }

    /// The box at the top of a fresh tab: what this is, where, and three ways in.
    fn welcome(&self, name: &str, w: usize) -> Vec<Line<'static>> {
        let Some(m) = self.hub.get(name) else { return vec![] };
        let model = { let s = lock(&m.set); crate::providers::display(&s.provider, &s.model) };
        let home = crate::config::home();
        let cwd = m.cwd();
        let cwd = cwd.strip_prefix(&home).map(|r| format!("~/{}", r.display())).unwrap_or_else(|_| cwd.display().to_string());
        let rows = [
            vec![Span::styled("✻ ", theme::fg(theme::orange())), Span::styled(format!("qh {}", crate::update::VERSION), theme::bold(theme::ink()))],
            vec![Span::styled(format!("  {model} · {cwd}"), theme::fg(theme::ink2()))],
            vec![Span::raw("")],
            vec![Span::styled("  /help commands · Shift+Tab mode · @file attach · Ctrl+K everything", theme::fg(theme::dim()))],
        ];
        let inner = rows.iter().map(|r| r.iter().map(|s| tw(&s.content)).sum::<usize>()).max().unwrap_or(0) + 2;
        let inner = inner.min(w.saturating_sub(2)).max(10);
        let b = theme::fg(theme::line());
        let mut v = vec![Line::styled(format!("╭{}╮", "─".repeat(inner)), b)];
        for r in rows {
            let used: usize = r.iter().map(|s| tw(&s.content)).sum();
            let mut spans = vec![Span::styled("│ ", b)];
            spans.extend(r);
            spans.push(Span::raw(" ".repeat(inner.saturating_sub(used + 1))));
            spans.push(Span::styled("│", b));
            v.push(Line::from(spans));
        }
        v.push(Line::styled(format!("╰{}╯", "─".repeat(inner)), b));
        v.push(Line::raw(""));
        v
    }

    fn draw_side(&mut self, f: &mut Frame, area: Rect) {
        let Some(s) = self.side.as_mut() else { return };
        let status = if s.waiting { "waiting for GPU…" } else if s.running { "working…" } else { "idle" };
        let avail = (area.width as usize).saturating_sub(status.chars().count() + 12).clamp(6, 40);
        let anchor = if s.anchor.is_empty() { "chat".into() } else { clip(&s.anchor, avail) };
        let title = format!(" btw · {anchor} · {status} ");
        let tst = if s.focused { theme::bold(theme::ink()) } else { theme::fg(theme::dim()) };
        let block = Block::new().borders(Borders::TOP | Borders::LEFT)
            .border_style(theme::fg(theme::line()))
            .title(Span::styled(title, tst));
        let inner = block.inner(area);
        f.render_widget(block, area);
        if inner.height < 5 || inner.width < 4 {
            return;
        }
        let [chat, input_box, hint] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(3),
            Constraint::Length(1),
        ]).areas(inner);
        draw_view(f, &mut s.view, chat, false, vec![]);
        let doing = if s.waiting {
            Some(" … waiting for GPU ")
        } else if s.running {
            Some(" … working ")
        } else {
            None
        };
        let mut ib = Block::new().borders(Borders::TOP | Borders::BOTTOM).border_style(theme::fg(theme::line()));
        if let Some(d) = doing {
            ib = ib.title(Span::styled(d, Style::new().fg(if s.focused { theme::orange() } else { theme::dim() })));
        }
        let input = ib.inner(input_box);
        let pc = if s.focused { theme::orange() } else { theme::dim() };
        let text_st = if s.focused { Style::new() } else { Style::new().fg(theme::dim()) };
        let text: String = s.input.iter().collect();
        let before: usize = s.input[..s.cur].iter().map(|c| c.width().unwrap_or(0)).sum();
        let w = input.width.saturating_sub(3) as usize;
        let (shown_text, cx) = if before > w {
            let skip = before - w;
            let mut acc = 0;
            let t: String = text.chars().skip_while(|c| { acc += c.width().unwrap_or(0); acc <= skip }).collect();
            (t, w)
        } else {
            (text, before)
        };
        let line = if s.input.is_empty() {
            Line::from(vec![
                Span::styled("› ", Style::new().fg(pc)),
                Span::styled("ask about this message…", Style::new().fg(theme::dim())),
            ])
        } else {
            Line::from(vec![
                Span::styled("› ", Style::new().fg(pc)),
                Span::styled(shown_text, text_st),
            ])
        };
        f.render_widget(Paragraph::new(line), input);
        f.render_widget(ib, input_box);
        if s.focused && input.width > 2 {
            let cur_x = (input.x + 2 + cx as u16).min(input.right().saturating_sub(1));
            f.set_cursor_position((cur_x, input.y));
        }
        f.render_widget(
            Paragraph::new("Ctrl+Y switch · Esc close · Ctrl+F keep in main").style(Style::new().fg(theme::dim())),
            hint,
        );
    }
}

fn draw_view(f: &mut Frame, v: &mut View, area: Rect, replies: bool, head: Vec<Line<'static>>) {
    if area.height == 0 || area.width < 3 {
        return;
    }
    // use the whole pane, like Claude Code; a cap left a wide screen mostly empty
    let width = area.width.saturating_sub(2).max(1) as usize;
    let h = area.height as usize;
    let need = h + v.scroll;
    let mut lines: Vec<Line<'static>> = vec![];
    let mut steps = 0; // tool calls folded away since the last item shown
    // a run of two or more finished reads and searches shows as one row, like Claude Code's
    let kinds: Vec<Option<Look>> = v.items.iter().map(look_kind).collect();
    let mut grouped: HashMap<usize, Vec<Look>> = HashMap::new(); // last index of a run -> its kinds
    let mut skip = vec![false; kinds.len()];
    let mut k = 0;
    while k < kinds.len() {
        let run = kinds[k..].iter().take_while(|x| x.is_some()).count();
        if run >= 2 {
            for s in skip.iter_mut().skip(k).take(run - 1) { *s = true }
            grouped.insert(k + run - 1, kinds[k..k + run].iter().flatten().copied().collect());
        }
        k += run.max(1);
    }
    for (i, it) in v.items.iter().enumerate().rev() {
        if !replies && skip[i] {
            continue;
        }
        if let (false, Some(g)) = (replies, grouped.get(&i)) {
            let mut ls = vec![look_row(g, width)];
            ls.append(&mut lines);
            lines = ls;
            if lines.len() >= need { break }
            continue;
        }
        if replies && matches!(it, Item::Tool { .. }) {
            steps += 1;
            if i > 0 {
                continue;
            }
        }
        let mut ls = if replies && matches!(it, Item::Tool { .. }) { vec![] } else { item_lines(it, width, need - lines.len()) };
        // a reply after tool rows or notes gets air above it, so it doesn't read as one more row
        if matches!(it, Item::Reply(_)) && i > 0 && !matches!(v.items[i - 1], Item::User(_)) && !ls.is_empty() {
            ls.insert(0, Line::raw(""));
        }
        if steps > 0 {
            let s = if steps == 1 { "" } else { "s" };
            ls.push(Line::styled(format!("  · {steps} step{s}"), Style::new().fg(theme::dim())));
            steps = 0;
        }
        ls.append(&mut lines);
        lines = ls;
        if lines.len() >= need {
            break;
        }
    }
    // a fresh tab opens on the welcome box; it scrolls away with the first exchange
    if lines.len() < need && !v.items.iter().any(|i| matches!(i, Item::User(_) | Item::Reply(_))) {
        let mut h = head;
        h.append(&mut lines);
        lines = h;
    }
    let total = lines.len();
    v.scroll = v.scroll.min(total.saturating_sub(h));
    let end = total - v.scroll;
    let start = end.saturating_sub(h);
    let inner = Rect { x: area.x + 1, width: area.width.saturating_sub(2), ..area };
    f.render_widget(Paragraph::new(lines[start..end].to_vec()), inner);
    if v.scroll > 0 {
        let tag = format!(" ↓ {} more ", v.scroll);
        let tw = (tag.chars().count() as u16).min(area.width);
        let r = Rect { x: area.right().saturating_sub(tw + 1).max(area.x), y: area.bottom() - 1, width: tw, height: 1 };
        f.render_widget(Paragraph::new(tag).style(Style::new().fg(Color::Black).bg(theme::dim())), r);
    }
}

const USER_ROWS: usize = 6; // a longer message of yours shows this many rows, then "… N more"

/// Rows for an item; a long reply is wrapped from its end and stops after `need` rows.
fn item_lines(it: &Item, w: usize, need: usize) -> Vec<Line<'static>> {
    let styled = |text: &str, st: Style, indent: usize| -> Vec<Line<'static>> {
        wrap(text, w.saturating_sub(indent)).into_iter()
            .map(|l| Line::from(Span::styled(" ".repeat(indent) + &l, st))).collect()
    };
    match it {
        // your turn: a bar down the left, plain text, a long paste folded to its first rows
        Item::User(s) => {
            let rows = wrap(s, w.saturating_sub(2));
            let shown = if rows.len() > USER_ROWS + 2 { USER_ROWS } else { rows.len() };
            // a band behind your words, as wide as the longest row, like Claude Code's
            let band = Style::new().bg(theme::band());
            let wide = rows[..shown].iter().map(|l| tw(l)).max().unwrap_or(0) + 3;
            let row = |k: usize, l: &str, st: Style| {
                let lead = if k == 0 { Span::styled("› ", band.fg(theme::dim())) } else { Span::styled("  ", band) };
                Line::from(vec![lead, Span::styled(format!("{l}{}", " ".repeat(wide.saturating_sub(tw(l) + 2))), band.patch(st))])
            };
            let mut v = vec![Line::raw("")];
            v.extend(rows[..shown].iter().enumerate().map(|(k, l)| row(k, l, Style::new().fg(theme::ink()))));
            if shown < rows.len() {
                v.push(row(1, &format!("… {} more lines", rows.len() - shown), Style::new().fg(theme::dim())));
            }
            v.push(Line::raw(""));
            v
        }
        Item::Reply(s) => {
            // whole blocks from the end until the screen is full: wrapping is the costly part
            let mut rows = vec![];
            let mut whole = true;
            for b in md_blocks(s).into_iter().rev() {
                if rows.len() >= need {
                    whole = false;
                    break;
                }
                let mut ls = md_block(&b, w.saturating_sub(2));
                ls.append(&mut rows);
                rows = ls;
            }
            // the model's words: a dot on the first row, the rest indented under it
            for (k, l) in rows.iter_mut().enumerate() {
                let lead = if k == 0 && whole { Span::styled("● ", Style::new().fg(theme::orange())) } else { Span::raw("  ") };
                l.spans.insert(0, lead);
            }
            rows
        }
        Item::Note(s) => styled(s, Style::new().fg(theme::ink2()), 0),
        Item::Cmd(s) => styled(&format!("› {s}"), Style::new().fg(theme::dim()), 0),
        Item::Err(s) => styled(s, theme::bold(theme::orange()), 0),
        // `● edit main.py (+1 line)` then `  ⎿  done`: a dot that says running, done or failed
        Item::Tool { title, args, result, open } => {
            let n = result.lines().count();
            let (head, hint) = title.split_once(HINT).map_or((title.as_str(), None), |(h, x)| (h, Some(x)));
            let dot = if result.is_empty() {
                let on = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() / 500 % 2 == 0).unwrap_or(true);
                Span::styled("● ", theme::fg(if on { theme::ink2() } else { theme::line() }))
            } else if failed(result) {
                Span::styled("● ", theme::fg(theme::removed()))
            } else {
                Span::styled("● ", theme::fg(theme::added()))
            };
            let mut first = vec![dot];
            first.extend(tool_head(head));
            let mut v = vec![clip_line(Line::from(first), w)];
            if let Some(h) = hint {
                let size = if *open || n < 2 { String::new() } else { format!(" · {n} lines") };
                v.extend(styled(&format!("{h}{size}"), Style::new().fg(theme::dim()), 5).into_iter().enumerate().map(|(k, mut l)| {
                    if k == 0 { l.spans[0].content = format!("  ⎿  {}", l.spans[0].content.trim_start()).into() }
                    l
                }));
            }
            if *open {
                let a: Value = serde_json::from_str(args).unwrap_or_default();
                let at = a["_line"].as_u64().map(|x| x as usize);
                if let (Some(old), Some(new)) = (a["old"].as_str(), a["new"].as_str()) {
                    v.extend(diff_lines(old, new, w, at));
                } else if let (Some(_), Some(c)) = (a["path"].as_str(), a["content"].as_str()) {
                    v.extend(diff_lines("", c, w, Some(1)));
                } else {
                    v.extend(styled(args, Style::new().fg(theme::dim()), 5));
                    let body: Vec<&str> = result.lines().take(40).collect();
                    v.extend(styled(&body.join("\n"), Style::new(), 5));
                }
            }
            v
        }
        Item::Foot(s) => {
            let mut v = vec![Line::raw("")];
            v.extend(styled(s, Style::new().fg(theme::dim()), 0));
            v
        }
        Item::Side { title, body, open } => {
            let n = body.lines().count();
            let size = if *open || n < 2 { String::new() } else { format!(" · {n} lines") };
            let mut v = styled(&format!("{} {title}{size}", if *open { "▾" } else { "▸" }), Style::new().fg(theme::dim()), 0);
            if *open {
                v.extend(styled(body, Style::new(), 2));
            }
            v
        }
    }
}

/// A reply cut into what renders as a unit: a fenced code block, a table, or one line.
enum Md<'a> {
    Code(&'a str, Vec<&'a str>),
    Table(Vec<&'a str>),
    Line(&'a str),
}

/// Only slices, no wrapping: cheap enough to redo for every streamed token.
fn md_blocks(s: &str) -> Vec<Md<'_>> {
    let ls: Vec<&str> = s.lines().collect();
    let fence = |l: &str| l.trim_start().starts_with("```");
    let row = |l: &str| l.trim_start().starts_with('|');
    let rule = |l: &str| row(l) && l.contains('-') && l.chars().all(|c| matches!(c, '|' | '-' | ':' | ' '));
    let (mut v, mut i) = (vec![], 0);
    while i < ls.len() {
        let l = ls[i];
        if fence(l) {
            // an unclosed fence is code to the end: the reply is still streaming
            let end = ls[i + 1..].iter().position(|l| fence(l)).map_or(ls.len(), |p| i + 1 + p);
            v.push(Md::Code(l.trim_start()[3..].trim(), ls[i + 1..end].to_vec()));
            i = end + 1;
        } else if row(l) && ls.get(i + 1).is_some_and(|n| rule(n)) {
            let end = ls[i..].iter().position(|l| !row(l)).map_or(ls.len(), |p| i + p);
            v.push(Md::Table(ls[i..end].to_vec()));
            i = end;
        } else {
            v.push(Md::Line(l));
            i += 1;
        }
    }
    v
}

fn tw(s: &str) -> usize {
    s.chars().map(|c| c.width().unwrap_or(0)).sum()
}

fn md_block(b: &Md, w: usize) -> Vec<Line<'static>> {
    let dim = Style::new().fg(theme::dim());
    let pad = |n: usize| Span::raw(" ".repeat(n));
    match b {
        Md::Code(lang, ls) => {
            let mut v = vec![Line::styled(format!("╭─ {lang}").trim_end().to_string(), dim)];
            for l in ls {
                v.extend(fill(code_spans(&clean(l)), w, Span::styled("│ ", dim), Span::styled("│ ", dim), false));
            }
            v.push(Line::styled("╰─", dim));
            v
        }
        Md::Table(ls) => {
            let rows: Vec<Vec<Vec<(String, Style)>>> = ls.iter().enumerate().filter(|(i, _)| *i != 1).map(|(i, l)| {
                let t = clean(l);
                let t = t.trim().trim_start_matches('|');
                let t = t.strip_suffix('|').unwrap_or(t);
                let st = if i == 0 { Style::new().add_modifier(Modifier::BOLD) } else { Style::new() };
                t.split('|').map(|c| inline(c.trim(), st)).collect()
            }).collect();
            let cw_of = |c: &Vec<(String, Style)>| c.iter().map(|(s, _)| tw(s)).sum::<usize>();
            let mut cw: Vec<usize> = vec![];
            for r in &rows {
                for (i, c) in r.iter().enumerate() {
                    if i >= cw.len() { cw.push(0) }
                    cw[i] = cw[i].max(cw_of(c));
                }
            }
            if cw.iter().sum::<usize>() + 3 * cw.len().saturating_sub(1) > w {
                return ls.iter().flat_map(|l| fill(vec![(clean(l), Style::new())], w, pad(0), pad(0), true)).collect();
            }
            let mut v = vec![];
            for (ri, r) in rows.iter().enumerate() {
                let mut spans = vec![];
                for (i, &width) in cw.iter().enumerate() {
                    if i > 0 { spans.push(Span::styled(" │ ", dim)) }
                    let c = r.get(i).cloned().unwrap_or_default();
                    let n = cw_of(&c);
                    spans.extend(c.into_iter().map(|(s, st)| Span::styled(s, st)));
                    if i + 1 < cw.len() { spans.push(pad(width - n)) }
                }
                v.push(Line::from(spans));
                if ri == 0 {
                    let rule: Vec<String> = cw.iter().map(|&n| "─".repeat(n)).collect();
                    v.push(Line::styled(rule.join("─┼─"), dim));
                }
            }
            v
        }
        Md::Line(l) => {
            let l = clean(l);
            let t = l.trim_start();
            let ind = l.len() - t.len();
            let h = t.chars().take_while(|&c| c == '#').count();
            let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
            if t.is_empty() {
                vec![Line::raw("")]
            } else if (1..=6).contains(&h) && t[h..].starts_with(' ') {
                fill(inline(t[h..].trim(), theme::bold(theme::ink())), w, pad(0), pad(0), true)
            } else if let Some(q) = t.strip_prefix('>') {
                fill(inline(q.trim_start(), Style::new().add_modifier(Modifier::ITALIC)), w, Span::styled("│ ", dim), Span::styled("│ ", dim), true)
            } else if ["- ", "* ", "+ "].iter().any(|m| t.starts_with(m)) {
                // wrapped rows hang under the text, not the bullet
                fill(inline(&t[2..], Style::new()), w, Span::raw(" ".repeat(ind) + "• "), pad(ind + 2), true)
            } else if digits > 0 && (t[digits..].starts_with(". ") || t[digits..].starts_with(") ")) {
                let m = &t[..digits + 2];
                fill(inline(&t[digits + 2..], Style::new()), w, Span::raw(" ".repeat(ind) + m), pad(ind + m.len()), true)
            } else if t.len() >= 3 && (t.chars().all(|c| c == '-') || t.chars().all(|c| c == '*')) {
                vec![Line::styled("─".repeat(w.min(40)), dim)]
            } else {
                fill(inline(&l, Style::new()), w, pad(0), pad(0), true)
            }
        }
    }
}

/// `code`, **bold** and *italic* within a line; a bold or italic not yet closed runs to the end.
fn inline(s: &str, base: Style) -> Vec<(String, Style)> {
    let cs: Vec<char> = s.chars().collect();
    let (mut v, mut cur, mut b, mut it, mut i) = (vec![], String::new(), false, false, 0);
    let st = |b: bool, it: bool| {
        let s = if b { base.add_modifier(Modifier::BOLD) } else { base };
        if it { s.add_modifier(Modifier::ITALIC) } else { s }
    };
    while i < cs.len() {
        let c = cs[i];
        let mark = if c == '`' {
            cs[i + 1..].iter().position(|&c| c == '`').map(|p| {
                v.push((std::mem::take(&mut cur), st(b, it)));
                v.push((cs[i + 1..i + 1 + p].iter().collect(), Style::new().fg(theme::ink2())));
                p + 2
            })
        } else if c == '*' && cs.get(i + 1) == Some(&'*') {
            v.push((std::mem::take(&mut cur), st(b, it)));
            b = !b;
            Some(2)
        } else if c == '*' && (it || cs.get(i + 1).is_some_and(|n| !n.is_whitespace())) {
            v.push((std::mem::take(&mut cur), st(b, it)));
            it = !it;
            Some(1)
        } else {
            None
        };
        match mark {
            Some(n) => i += n,
            None => {
                cur.push(c);
                i += 1;
            }
        }
    }
    v.push((cur, st(b, it)));
    v.retain(|(s, _)| !s.is_empty());
    v
}

const KEYWORDS: &[&str] = &[
    "fn", "let", "mut", "pub", "use", "impl", "struct", "enum", "match", "if", "else", "for", "while", "loop",
    "return", "in", "def", "class", "import", "from", "const", "var", "function", "async", "await", "self",
    "true", "false", "None", "null", "static", "type", "mod", "trait", "where", "as", "func", "package",
];

/// Just enough colour to read code: keywords, strings, comments.
fn code_spans(l: &str) -> Vec<(String, Style)> {
    let cs: Vec<char> = l.chars().collect();
    let mut v: Vec<(String, Style)> = vec![];
    let mut put = |s: String, st: Style| match v.last_mut() {
        Some((p, ps)) if *ps == st => p.push_str(&s),
        _ => v.push((s, st)),
    };
    let mut i = 0;
    while i < cs.len() {
        let c = cs[i];
        if (c == '/' && cs.get(i + 1) == Some(&'/')) || (c == '#' && cs[..i].iter().all(|c| c.is_whitespace())) {
            put(cs[i..].iter().collect(), Style::new().fg(theme::dim()));
            break;
        } else if c == '"' {
            let mut j = i + 1;
            while j < cs.len() && cs[j] != c {
                j += if cs[j] == '\\' { 2 } else { 1 };
            }
            let j = (j + 1).min(cs.len());
            put(cs[i..j].iter().collect(), Style::new().fg(theme::ink2()));
            i = j;
        } else if c.is_alphanumeric() || c == '_' {
            let j = cs[i..].iter().position(|c| !(c.is_alphanumeric() || *c == '_')).map_or(cs.len(), |p| i + p);
            let word: String = cs[i..j].iter().collect();
            let st = if KEYWORDS.contains(&word.as_str()) { theme::bold(theme::ink()) } else { Style::new().fg(theme::ink2()) };
            put(word, st);
            i = j;
        } else {
            put(c.to_string(), Style::new().fg(theme::ink2()));
            i += 1;
        }
    }
    v
}

/// Wraps styled text into rows `w` wide; `lead` starts the first row, `hang` the rest.
/// `words` breaks between words, else hard at the edge (code).
fn fill(spans: Vec<(String, Style)>, w: usize, lead: Span<'static>, hang: Span<'static>, words: bool) -> Vec<Line<'static>> {
    let room = w.saturating_sub(lead.width()).max(1);
    let (mut out, mut row, mut rw): (Vec<Vec<Span<'static>>>, Vec<Span<'static>>, usize) = (vec![], vec![], 0);
    for (t, st) in &spans {
        let parts: Vec<&str> = if words { t.split_inclusive(' ').collect() } else { vec![t] };
        for p in parts {
            if words && rw > 0 && rw + tw(p.trim_end()) > room {
                out.push(std::mem::take(&mut row));
                rw = 0;
            }
            let mut cur = String::new();
            for c in p.chars() {
                let cw = c.width().unwrap_or(0);
                if words && c == ' ' && (rw + cw > room || rw == 0 && !out.is_empty()) {
                    continue; // spaces at a break vanish
                }
                if rw + cw > room {
                    if !cur.is_empty() { row.push(Span::styled(std::mem::take(&mut cur), *st)) }
                    out.push(std::mem::take(&mut row));
                    rw = 0;
                }
                cur.push(c);
                rw += cw;
            }
            if !cur.is_empty() { row.push(Span::styled(cur, *st)) }
        }
    }
    out.push(row);
    out.into_iter().enumerate().map(|(i, mut r)| {
        if let Some(last) = r.last_mut() {
            last.content = last.content.trim_end().to_string().into();
        }
        r.insert(0, if i == 0 { lead.clone() } else { hang.clone() });
        Line::from(r)
    }).collect()
}

const DIFF_ROWS: usize = 40; // an edit longer than this shows its start, then "… N more"

/// An edit as Claude Code shows it: unchanged lines around it dim, removed red, added green.
/// A plain line diff: the common start and end are context, the middle is what changed.
/// Lines an edit removes and adds, not counting the unchanged lines around it (same cut as diff_lines).
fn edit_counts(old: &str, new: &str) -> (usize, usize) {
    let (o, n): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let pre = o.iter().zip(&n).take_while(|(a, b)| a == b).count();
    let suf = o[pre..].iter().rev().zip(n[pre..].iter().rev()).take_while(|(a, b)| a == b).count();
    (o.len() - pre - suf, n.len() - pre - suf)
}

/// What a finished tool adds to its row: the first line of its result, minus what the row
/// already says (an edit's own path) and the line-number gutter of a read.
fn result_hint(tool: &str, result: &str) -> String {
    let first = result.lines().next().unwrap_or("");
    match tool {
        "edit_file" | "write_file" if first.starts_with("edited ") || first.starts_with("wrote ") || first.starts_with("created ") => {
            // keep any warning after the path (a syntax check, an LSP note); drop the path
            let rest: Vec<&str> = result.lines().skip(1).filter(|l| !l.trim().is_empty()).collect();
            if rest.is_empty() { "done".into() } else { clip(rest[0], 100) }
        }
        "read_file" => {
            let body = first.split_once('\t').filter(|(n, _)| n.trim().parse::<usize>().is_ok()).map_or(first, |(_, b)| b);
            clip(body.trim(), 100)
        }
        _ => clip(first, 100),
    }
}

fn diff_lines(old: &str, new: &str, w: usize, at: Option<usize>) -> Vec<Line<'static>> {
    let (o, n): (Vec<&str>, Vec<&str>) = (old.lines().collect(), new.lines().collect());
    let pre = o.iter().zip(&n).take_while(|(a, b)| a == b).count();
    let suf = o[pre..].iter().rev().zip(n[pre..].iter().rev()).take_while(|(a, b)| a == b).count();
    // `at` is the file line the edit starts on; numbers count from there (new file's numbering)
    let num = |k: usize| at.map(|a| format!("{:>4} ", a + k)).unwrap_or_else(|| "     ".into());
    let row = |no: String, mark: &str, l: &str, st: Style, bg: Option<Color>| {
        let body: String = format!("{mark} {l}").chars().take(w.saturating_sub(10).max(4)).collect();
        let pad = " ".repeat(w.saturating_sub(10 + tw(&body)));
        let tint = bg.map_or(Style::new(), |c| Style::new().bg(c));
        Line::from(vec![Span::raw("     "), Span::styled(no, tint.fg(theme::dim())), Span::styled(body, tint.patch(st)), Span::styled(pad, tint)])
    };
    let (dim, red, green) = (Style::new().fg(theme::ink2()), Style::new().fg(theme::removed()), Style::new().fg(theme::added()));
    let mut v: Vec<Line<'static>> = vec![];
    let ctx0 = pre.saturating_sub(2);
    v.extend(o[ctx0..pre].iter().enumerate().map(|(i, l)| row(num(ctx0 + i), " ", l, dim, None)));
    v.extend(o[pre..o.len() - suf].iter().enumerate().map(|(i, l)| row(num(pre + i), "-", l, red, Some(theme::removed_bg()))));
    v.extend(n[pre..n.len() - suf].iter().enumerate().map(|(i, l)| row(num(pre + i), "+", l, green, Some(theme::added_bg()))));
    let after = n.len() - suf;
    v.extend(o[o.len() - suf..].iter().take(2).enumerate().map(|(i, l)| row(num(after + i), " ", l, dim, None)));
    if v.len() > DIFF_ROWS {
        let more = v.len() - DIFF_ROWS;
        v.truncate(DIFF_ROWS);
        v.push(row("     ".into(), " ", &format!("… {more} more lines"), Style::new().fg(theme::dim()), None));
    }
    v
}

/// What a folded, finished look-around step was, for grouping a run of them into one row.
#[derive(Clone, Copy, PartialEq)]
enum Look { File, Pattern, Web }

fn look_kind(it: &Item) -> Option<Look> {
    let Item::Tool { title, result, open: false, .. } = it else { return None };
    if result.is_empty() || failed(result) { return None }
    let head = title.split(HINT).next().unwrap_or("");
    let head = head.strip_prefix('[').and_then(|r| r.split_once("] ")).map_or(head, |(_, r)| r);
    if head.starts_with("▤ read ") { Some(Look::File) }
    else if head.starts_with("⌕ grep ") || head.starts_with("⌕ references ") { Some(Look::Pattern) }
    else if head.starts_with("⌕ search ") { Some(Look::Web) }
    else { None }
}

/// `● Read 3 files, searched 2 patterns`
fn look_row(g: &[Look], w: usize) -> Line<'static> {
    let n = |k: Look| g.iter().filter(|x| **x == k).count();
    let pl = |c: usize, one: &str, many: &str| format!("{c} {}", if c == 1 { one } else { many });
    let mut parts = vec![];
    if n(Look::File) > 0 { parts.push(format!("read {}", pl(n(Look::File), "file", "files"))) }
    if n(Look::Pattern) > 0 { parts.push(format!("searched {}", pl(n(Look::Pattern), "pattern", "patterns"))) }
    if n(Look::Web) > 0 { parts.push(format!("searched the web {}", pl(n(Look::Web), "time", "times"))) }
    let mut text = parts.join(", ");
    if let Some(c) = text.get(..1) { text = c.to_uppercase() + &text[1..] }
    clip_line(Line::from(vec![Span::styled("● ", theme::fg(theme::added())), Span::styled(text, theme::fg(theme::ink2()))]), w)
}

/// What /review reviews: the working changes, a PR (number or URL) or a branch/commit range.
fn review_target(arg: &str) -> String {
    let t = arg.trim();
    if t.is_empty() {
        "the uncommitted changes in this repository (`git diff HEAD` and untracked files from `git status`)".into()
    } else if t.trim_start_matches('#').chars().all(|c| c.is_ascii_digit()) || t.contains("/pull/") {
        format!("GitHub pull request {t} (read it with `gh pr view {t}` and `gh pr diff {t}`)")
    } else {
        format!("the changes in `{t}` compared with where it branched (`git diff $(git merge-base HEAD {t})...{t}`, or `git show {t}` for one commit)")
    }
}

/// The session as Markdown: your messages, replies, and one line per tool call.
fn export_md(name: &str, msgs: &[Value]) -> String {
    let mut out = format!("# qh session: {name}\n\n");
    for x in msgs {
        match context::role(x) {
            "user" => {
                let t = context::content(x).trim();
                if !t.is_empty() { out += &format!("## You\n\n{t}\n\n") }
            }
            "assistant" => {
                for c in x["tool_calls"].as_array().into_iter().flatten() {
                    let f = &c["function"];
                    let args: Value = f["arguments"].as_str().and_then(|a| serde_json::from_str(a).ok()).unwrap_or_else(|| f["arguments"].clone());
                    let title = tool_title(f["name"].as_str().unwrap_or(""), &args);
                    out += &format!("- `{}`\n", title.replace('`', "'"));
                }
                let t = context::content(x).trim();
                if !t.is_empty() { out += &format!("\n{t}\n\n") }
            }
            _ => {}
        }
    }
    out
}

/// 20261204-1402, local time, for file names.
fn chrono_stamp() -> String {
    let out = std::process::Command::new("date").arg("+%Y%m%d-%H%M").output().ok()
        .and_then(|o| String::from_utf8(o.stdout).ok()).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    out.unwrap_or_else(|| std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs().to_string()).unwrap_or_default())
}

/// Joins a tool row's title and its result hint; the row draws them on two lines.
const HINT: &str = "\u{1f}";

/// A turn in progress: when it started, what it's doing, how much text it has streamed.
struct Clock {
    start: Instant,
    chars: usize,
    verb: &'static str,
}

/// The spinner's word for what a tool call is doing.
fn tool_verb(tool: &str) -> &'static str {
    match tool {
        "read_file" | "list_files" | "grep" | "glob" | "find_references" | "goto_definition" | "hover" | "past_sessions" => "Reading",
        "edit_file" | "write_file" | "rename_symbol" => "Editing",
        "bash" | "task_output" => "Running",
        "web_search" | "web_fetch" | "browse" | "fetch" | "click" | "type" | "select" | "scroll" | "snapshot" | "screenshot" => "Browsing",
        "spawn" | "ask" | "send_message" | "tell_team" | "ask_model" => "Delegating",
        "todo" => "Planning",
        "remember" | "forget" => "Remembering",
        _ => "Working",
    }
}

/// 12s, 2m 5s, 1h 3m.
fn dur(secs: u64) -> String {
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, secs / 60 % 60),
    }
}

/// 950, 1.2k, 34k.
fn short_num(n: usize) -> String {
    match n {
        0..=999 => n.to_string(),
        1000..=9999 => format!("{:.1}k", n as f64 / 1000.0),
        _ => format!("{}k", n / 1000),
    }
}

/// Whether a tool's result reads as a failure: an error, a refusal, a non-zero exit.
fn failed(result: &str) -> bool {
    let f = result.trim_start().lines().next().unwrap_or("").to_lowercase();
    f.starts_with("error") || f.starts_with("refused") || f.starts_with("denied") || f.starts_with("blocked")
        || (f.starts_with("exit ") && !f.starts_with("exit 0"))
}

/// A tool title as spans: the leading symbol goes, the verb is bold, the rest plain.
fn tool_head(title: &str) -> Vec<Span<'static>> {
    let t = title.trim_start();
    // routing prefix "[model] " stays dim in front
    let (route, t) = match t.strip_prefix('[').and_then(|r| r.split_once("] ")) {
        Some((m, rest)) => (Some(format!("[{m}] ")), rest),
        None => (None, t),
    };
    let mut out = vec![];
    if let Some(r) = route { out.push(Span::styled(r, theme::fg(theme::dim()))) }
    let (sym, rest) = t.split_once(' ').unwrap_or(("", t));
    let symbolic = !sym.is_empty() && !sym.chars().any(|c| c.is_alphanumeric());
    let rest = if symbolic { rest } else { t };
    // a shell command reads as `run <cmd>`
    let (verb, tail) = if sym == "❯" { ("run", rest) } else { rest.split_once(' ').unwrap_or((rest, "")) };
    out.push(Span::styled(verb.to_string(), theme::bold(theme::ink())));
    if !tail.is_empty() {
        out.push(Span::styled(format!(" {tail}"), theme::fg(theme::ink2())));
    }
    out
}

/// One row cut to `w` columns.
fn clip_line(l: Line<'static>, w: usize) -> Line<'static> {
    let mut left = w;
    let mut spans = vec![];
    for s in l.spans {
        if left == 0 { break }
        let n = tw(&s.content);
        if n <= left {
            left -= n;
            spans.push(s);
        } else {
            let mut cut = String::new();
            let mut used = 0;
            for c in s.content.chars() {
                let cw = c.width().unwrap_or(0);
                if used + cw + 1 > left { break }
                used += cw;
                cut.push(c);
            }
            cut.push('…');
            spans.push(Span::styled(cut, s.style));
            left = 0;
        }
    }
    Line::from(spans)
}

/// "Added 2 lines", "Removed 1 line", "Changed 3 lines" for an edit that went through.
fn edit_summary(args: &str) -> String {
    let a: Value = serde_json::from_str(args).unwrap_or_default();
    let (o, n) = edit_counts(a["old"].as_str().unwrap_or(""), a["new"].as_str().unwrap_or(""));
    let lines = |k: usize| format!("{k} line{}", if k == 1 { "" } else { "s" });
    match (o, n) {
        (0, 0) => "done".into(),
        (0, n) => format!("Added {}", lines(n)),
        (o, 0) => format!("Removed {}", lines(o)),
        (o, n) if o == n => format!("Changed {}", lines(o)),
        (o, n) => format!("Removed {}, added {}", lines(o), lines(n)),
    }
}

/// Where an edit landed, for the diff's line numbers: the result's "line N", else found in the file.
fn edit_line(args: &mut String, result: &str) {
    let Ok(mut a) = serde_json::from_str::<Value>(args) else { return };
    let from_result = result.split("line ").nth(1).and_then(|r| r.split(|c: char| !c.is_ascii_digit()).next()).and_then(|d| d.parse::<u64>().ok());
    let found = || {
        let new = a["new"].as_str()?;
        let text = std::fs::read_to_string(a["path"].as_str()?).ok()?;
        let i = text.find(new.lines().next().filter(|l| !l.trim().is_empty())?)?;
        Some(text[..i].matches('\n').count() as u64 + 1)
    };
    // the result's number is where the old text started; the diff starts at its first line too
    if let Some(n) = from_result.or_else(found) {
        a["_line"] = n.into();
        *args = a.to_string();
    }
}

/// The start of the word before `cur`, for Alt+b (Option+← in macOS Terminal).
fn word_left(input: &[char], cur: usize) -> usize {
    let mut i = cur.min(input.len());
    while i > 0 && !input[i - 1].is_alphanumeric() { i -= 1 }
    while i > 0 && input[i - 1].is_alphanumeric() { i -= 1 }
    i
}

/// The end of the word after `cur`, for Alt+f (Option+→).
fn word_right(input: &[char], cur: usize) -> usize {
    let mut i = cur.min(input.len());
    while i < input.len() && !input[i].is_alphanumeric() { i += 1 }
    while i < input.len() && input[i].is_alphanumeric() { i += 1 }
    i
}

/// Word wrap by display width; overlong words are broken hard.
pub fn wrap(text: &str, w: usize) -> Vec<String> {
    let text = &clean(text);
    let w = w.max(1);
    let mut out = vec![];
    for para in text.split('\n') {
        let mut line = String::new();
        let mut lw = 0;
        for word in para.split_inclusive(' ') {
            let ww: usize = word.chars().map(|c| c.width().unwrap_or(0)).sum();
            if lw + ww > w && lw > 0 {
                out.push(std::mem::take(&mut line).trim_end().to_string());
                lw = 0;
            }
            for c in word.chars() {
                let cw = c.width().unwrap_or(0);
                if lw + cw > w {
                    out.push(std::mem::take(&mut line));
                    lw = 0;
                }
                line.push(c);
                lw += cw;
            }
        }
        out.push(line);
    }
    out
}

/// Returns the list rows' area and the index of the first visible row, for mouse clicks.
fn draw_picker(f: &mut Frame, p: &Picker) -> (Rect, usize) {
    let hits = p.hits();
    let area = f.area();
    let w = area.width.saturating_sub(4).min(80);
    // group headings take rows too: size by rows, not hits, or the last group's items fall off
    let h = (p.rows().len() as u16 + 3).clamp(6, area.height.saturating_sub(4).max(6)).min(area.height);
    let r = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h };
    f.render_widget(Clear, r);
    let block = Block::bordered().border_style(Style::new().fg(theme::line()))
        .title(Line::styled(format!(" {} ", p.title), theme::bold(theme::ink()))).title_bottom(Line::styled(" ↑↓ move · type to filter · Enter pick · Esc close ", Style::new().fg(theme::dim())));
    let inner = block.inner(r);
    f.render_widget(block, r);
    let mut lines = vec![Line::from(vec![Span::styled("search: ", Style::new().fg(theme::dim())), Span::raw(p.filter.clone()), Span::styled("▏", Style::new().fg(theme::orange()))])];
    let rows = inner.height.saturating_sub(1) as usize;
    let all_rows = p.rows();
    let at = all_rows.iter().position(|(i, _)| *i == Some(p.sel)).unwrap_or(0);
    // keep the selection's heading in view when scrolling back up to a group's first item
    let at = if at > 0 && all_rows[at - 1].0.is_none() { at - 1 } else { at };
    let top = at.saturating_sub(rows.saturating_sub(1)).min(at);
    if hits.is_empty() {
        lines.push(Line::styled("no match", Style::new().fg(theme::dim())));
    }
    for (i, label) in all_rows.iter().skip(top).take(rows) {
        match i {
            None => lines.push(Line::styled(label.to_string(), theme::bold(theme::ink()))),
            Some(i) => {
                let mark = if hits[*i].0 == p.cur { "● " } else { "  " };
                let st = if *i == p.sel { Style::new().add_modifier(Modifier::REVERSED) } else { Style::new() };
                let indent = if hits[*i].2.is_empty() { "" } else { "  " };
                lines.push(Line::styled(format!("{indent}{mark}{}", clip(label, (w as usize).saturating_sub(6))), st));
            }
        }
    }
    f.render_widget(Paragraph::new(lines), inner);
    (Rect { y: inner.y + 1, height: inner.height.saturating_sub(1), ..inner }, top)
}

fn draw_confirm(f: &mut Frame, c: &Confirm, queued: usize) {
    let a = &c.args;
    let s = |k: &str| a[k].as_str().unwrap_or("").to_string();
    let (summary, detail, danger): (String, Vec<Line>, bool) = match c.tool.as_str() {
        "bash" => {
            let cmd = s("cmd");
            let d = tools::dangerous(&cmd);
            (format!("in {}", c.cwd.display()),
             cmd.lines().map(|l| Line::styled(l.to_string(), Style::new().fg(theme::ink()))).collect(), d)
        }
        "edit_file" => {
            let mut v: Vec<Line> = s("old").lines().map(|l| Line::styled(format!("- {l}"), Style::new().fg(theme::removed()))).collect();
            v.extend(s("new").lines().map(|l| Line::styled(format!("+ {l}"), Style::new().fg(theme::added()))));
            (s("path"), v, false)
        }
        "write_file" => {
            let (path, body) = (s("path"), s("content"));
            let exists = std::path::Path::new(&path).exists();
            (format!("{} {path}  {} lines", if exists { "overwrite" } else { "create" }, body.lines().count()),
             body.lines().take(200).enumerate().map(|(i, l)| Line::raw(format!("{:>4} {l}", i + 1))).collect(), exists)
        }
        "rename_symbol" => (format!("{} → {} across the project", s("old"), s("new")), vec![], false),
        "review_hold" => (format!("{} asked for changes: push anyway?", s("owners")),
            s("text").lines().map(|l| Line::raw(l.to_string())).collect(), true),
        "team_note" => ("add to the team notes?".into(), vec![Line::styled(s("text"), Style::new().fg(theme::ink()))], false),
        "network" => (format!("{}:{}", s("host"), a["port"]), vec![Line::raw("a sandboxed command is connecting to a host that isn't on the allowlist")], true),
        _ => (clip(&a.to_string(), 80), vec![Line::raw(a.to_string())], false),
    };
    let area = f.area();
    let w = area.width.saturating_sub(4).min(90);
    // rows a line takes once wrapped inside the border, so the keys line never falls off the bottom
    let iw = w.saturating_sub(2).max(1);
    let rows = |l: &Line| Paragraph::new(l.clone()).wrap(ratatui::widgets::Wrap { trim: false }).line_count(iw).max(1) as u16;
    let mut head = vec![Line::styled(summary, Style::new().fg(theme::dim()))];
    if !c.warn.is_empty() {
        head.push(Line::styled(format!("! {}", c.warn), theme::bold(theme::orange())));
    }
    head.push(Line::raw(""));
    let mut foot = vec![Line::raw("")];
    if !c.rule.is_empty() && c.tool != "review_hold" {
        foot.push(Line::from(vec![Span::styled("always = auto-approve ", Style::new().fg(theme::dim())), Span::styled(c.rule.clone(), Style::new().add_modifier(Modifier::BOLD))]));
    }
    let keys = if c.tool == "review_hold" { "[y] push anyway   [h] hand to them in team chat   [n] hold and fix".to_string() }
        else if c.rule.is_empty() { "[y] allow   [n] deny".to_string() } else { "[y] allow   [a] always   [n] deny".to_string() };
    foot.push(Line::styled(keys, Style::new().add_modifier(Modifier::BOLD)));
    let fixed: u16 = head.iter().chain(&foot).map(&rows).sum::<u16>() + 2;
    let budget = area.height.saturating_sub(5).saturating_sub(fixed);
    let (mut body_h, mut body) = (0u16, vec![]);
    for l in detail {
        let r = rows(&l);
        if body_h + r > budget { break }
        body_h += r;
        body.push(l);
    }
    let h = (fixed + body_h).min(area.height);
    let r = Rect { x: area.x + (area.width - w) / 2, y: area.y + (area.height - h) / 2, width: w, height: h };
    f.render_widget(Clear, r);
    let color = if danger || !c.warn.is_empty() { theme::orange() } else { theme::ink2() };
    let more = if queued > 1 { format!(" (+{} waiting) ", queued - 1) } else { String::new() };
    let block = Block::bordered().border_style(Style::new().fg(color))
        .title(Line::from(vec![Span::styled(format!(" {} ", c.tool), Style::new().add_modifier(Modifier::REVERSED | Modifier::BOLD)),
                               Span::raw(format!("  {}  wants to run{more}", c.session))]));
    let inner = block.inner(r);
    f.render_widget(block, r);
    let lines: Vec<Line> = head.into_iter().chain(body).chain(foot).collect();
    f.render_widget(Paragraph::new(lines).wrap(ratatui::widgets::Wrap { trim: false }), inner);
}

/// An open session in the project at `root`, for a team answer whose own session is closed.
fn fallback_session(hub: &Hub, root: &std::path::Path) -> Option<std::sync::Arc<crate::hub::Member>> {
    hub.names().iter().filter_map(|n| hub.get(n)).find(|m| crate::teamview::in_project(&m.cwd(), root))
}

pub fn channel_pair() -> (Sender<Ui>, Receiver<Ui>) {
    channel()
}

#[cfg(test)]
mod diff_tests {
    use super::diff_lines;

    fn text(old: &str, new: &str, at: Option<usize>) -> Vec<String> {
        diff_lines(old, new, 80, at).iter().map(|l| l.to_string().trim_end().to_string()).collect()
    }

    #[test]
    fn only_the_changed_middle_is_marked_and_numbered_from_the_edit() {
        assert_eq!(text("a\nb\nc\nd", "a\nb\nX\nd", Some(1)),
                   ["        1   a", "        2   b", "        3 - c", "        3 + X", "        4   d"]);
        assert_eq!(text("a\nb", "a\nX", Some(40))[1], "       41 - b", "numbers start where the edit landed");
        assert_eq!(text("a\nb", "a\nX", None)[2], "          + X", "no line known: no numbers");
    }

    #[test]
    fn a_new_file_is_all_added_and_long_ones_are_cut() {
        let big: String = (0..100).map(|i| format!("{i}\n")).collect();
        let v = text("", &big, Some(1));
        assert_eq!(v[0], "        1 + 0");
        assert_eq!(v.len(), super::DIFF_ROWS + 1);
        assert!(v.last().unwrap().contains("60 more lines"));
    }
}

#[cfg(test)]
mod alive_tests {
    use super::*;

    #[test]
    fn tool_rows_read_like_claude_code() {
        let t = |s: &str| tool_head(s).iter().map(|x| x.content.to_string()).collect::<String>();
        assert_eq!(t("✎ edit main.py (+1 line)"), "edit main.py (+1 line)");
        assert_eq!(t("❯ cargo test"), "run cargo test");
        assert_eq!(t("[gpt] ▤ read a.rs"), "[gpt] read a.rs");
        assert!(tool_head("❯ ls")[0].style.add_modifier.contains(ratatui::style::Modifier::BOLD), "the verb is bold");
        assert!(failed("exit 2\nls: nope") && failed("error: no such file") && !failed("exit 0") && !failed("def add():"));
        assert_eq!((dur(12), dur(125), dur(3725)), ("12s".into(), "2m 5s".into(), "1h 2m".into()));
        assert_eq!((short_num(950), short_num(1234), short_num(34567)), ("950".into(), "1.2k".into(), "34k".into()));
    }

    #[test]
    fn an_edit_finds_its_line_from_the_result_or_the_file() {
        let mut a = serde_json::json!({"path": "/nonexistent/x", "old": "a", "new": "b"}).to_string();
        edit_line(&mut a, "edited x (occurrence 1 of 2, line 17)");
        assert!(a.contains("\"_line\":17"));
        let dir = std::env::temp_dir().join(format!("qh-edit-line-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("m.py");
        std::fs::write(&f, "one\ntwo\nthree\n").unwrap();
        let mut a = serde_json::json!({"path": f.display().to_string(), "old": "x", "new": "three"}).to_string();
        edit_line(&mut a, "edited m.py");
        assert!(a.contains("\"_line\":3"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_and_searches_group_into_one_row() {
        let t = |title: &str, result: &str| Item::Tool { title: format!("{title}{HINT}x"), args: "{}".into(), result: result.into(), open: false };
        let g: Vec<Look> = [t("▤ read a.rs", "1"), t("⌕ grep foo src", "2"), t("▤ read b.rs", "3")].iter().filter_map(look_kind).collect();
        assert_eq!(look_row(&g, 80).to_string(), "● Read 2 files, searched 1 pattern");
        assert!(look_kind(&t("▤ read a.rs", "")).is_none(), "still running");
        assert!(look_kind(&t("▤ read a.rs", "error: no such file")).is_none(), "failures stay on their own row");
        assert!(look_kind(&t("✎ edit a.rs (+1 line)", "edited")).is_none(), "edits always show");
    }

    #[test]
    fn review_knows_prs_branches_and_the_working_tree() {
        assert!(review_target("").contains("git diff HEAD"));
        assert!(review_target("42").contains("gh pr diff 42"));
        assert!(review_target("#42").contains("pull request #42"));
        assert!(review_target("https://github.com/o/r/pull/7").contains("gh pr view"));
        assert!(review_target("feature/x").contains("merge-base HEAD feature/x"));
    }

    #[test]
    fn export_writes_you_replies_and_one_line_per_tool() {
        let msgs = vec![
            serde_json::json!({"role": "system", "content": "secret system prompt"}),
            serde_json::json!({"role": "user", "content": "fix it"}),
            serde_json::json!({"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "bash", "arguments": "{\"cmd\":\"cargo test\"}"}}]}),
            serde_json::json!({"role": "tool", "content": "ok"}),
            serde_json::json!({"role": "assistant", "content": "Fixed."}),
        ];
        let md = export_md("main", &msgs);
        assert!(md.starts_with("# qh session: main"));
        assert!(md.contains("## You\n\nfix it") && md.contains("- `❯ cargo test`") && md.contains("Fixed."));
        assert!(!md.contains("secret system prompt"), "the system prompt stays out");
    }

    #[test]
    fn an_edit_says_what_it_changed() {
        let s = |o: &str, n: &str| edit_summary(&serde_json::json!({"old": o, "new": n}).to_string());
        assert_eq!(s("a\nb", "a\nX\nb"), "Added 1 line");
        assert_eq!(s("a\nb\nc", "a"), "Removed 2 lines");
        assert_eq!(s("a", "b"), "Changed 1 line");
    }

    #[test]
    fn a_long_title_is_cut_with_an_ellipsis() {
        let l = clip_line(Line::from(vec![Span::raw("● "), Span::raw("run a-very-long-command")]), 10);
        assert_eq!(l.to_string(), "● run a-v…");
    }
}

#[cfg(test)]
mod md_tests {
    use ratatui::style::{Modifier, Style};

    fn text(s: &str, w: usize) -> Vec<String> {
        super::md_blocks(s).iter().flat_map(|b| super::md_block(b, w)).map(|l| l.to_string()).collect()
    }

    #[test]
    fn headings_lose_their_hashes() {
        assert_eq!(text("## Plan\n#include", 40), ["Plan", "#include"]);
    }

    #[test]
    fn list_items_hang_under_their_text() {
        assert_eq!(text("- one two three four\n  2. alpha beta gamma", 12), ["• one two", "  three four", "  2. alpha", "     beta", "     gamma"]);
    }

    #[test]
    fn fences_keep_indentation_and_an_unclosed_one_runs_to_the_end() {
        assert_eq!(text("```rs\n    let x = \"a\"; // c\n```\nafter", 40), ["╭─ rs", "│     let x = \"a\"; // c", "╰─", "after"]);
        assert_eq!(text("```\nfn a()\n**not bold**", 40), ["╭─", "│ fn a()", "│ **not bold**", "╰─"]);
    }

    #[test]
    fn inline_marks_are_styled_and_dropped() {
        let v = super::inline("use `a*b` **now** or *later", Style::new());
        let t: Vec<&str> = v.iter().map(|(s, _)| s.as_str()).collect();
        assert_eq!(t, ["use ", "a*b", " ", "now", " or ", "later"]);
        assert!(v[3].1.add_modifier.contains(Modifier::BOLD));
        assert!(v[5].1.add_modifier.contains(Modifier::ITALIC));
        assert_eq!(text("a * b", 40), ["a * b"]);
    }

    #[test]
    fn tables_align_and_fall_back_when_too_wide() {
        assert_eq!(text("| a | bb |\n|---|---|\n| ccc | d |", 40), ["a   │ bb", "────┼───", "ccc │ d"]);
        assert_eq!(text("| a | bb |\n|---|---|", 5), ["| a |", "bb |", "|---|", "---|"]);
    }
}

/// The TUI's input without a terminal, for `qh serve` clients: a line goes through the same
/// `/command` code and the same send (images, @mentions, queueing) as typing it in the TUI, so
/// the Mac app has every command. What the TUI would draw comes back as JSON events.
pub struct Remote(App);

impl Remote {
    pub fn new(hub: Arc<Hub>) -> Remote {
        Remote(App::blank(hub))
    }

    /// Team presence on, as the TUI does at start, when this project has a team. Returns what it says.
    pub fn start_team(&mut self) -> Option<Result<String, String>> {
        let app = &mut self.0;
        let n = app.hub.names().first()?.clone();
        let cwd = app.hub.get(&n)?.cwd();
        if !crate::team::enabled_for(&cwd) { return None }
        app.set_active(&n);
        Some(app.start_team_in(&n))
    }

    /// The commands and descriptions `/` offers in `tab`, custom ones included.
    pub fn commands(&self, tab: &str) -> Vec<Value> {
        let cwd = self.0.hub.get(tab).map(|m| m.cwd()).unwrap_or_default();
        COMMANDS.iter().map(|(c, d)| json!({"cmd": c, "about": d}))
            .chain(custom_commands(&cwd).into_iter().map(|(n, p)| json!({"cmd": format!("/{n}"), "about": p.display().to_string()})))
            .chain(SUBCOMMANDS.iter().map(|(c, d)| json!({"cmd": c, "about": d, "sub": true})))
            .collect()
    }

    pub fn input(&mut self, tab: &str, line: &str, images: Vec<String>) -> Vec<Value> {
        let app = &mut self.0;
        if app.hub.get(tab).is_some() && app.active != tab {
            app.set_active(tab);
        }
        for v in app.views.values_mut() {
            v.items.clear();
        }
        let line = line.trim();
        if let Some(name) = app.secret.take().filter(|_| !line.starts_with('/')) {
            // the line is the API key a command asked for: never echoed, never kept
            let msg = match crate::providers::set_key(&name, line).and_then(|_| crate::providers::test(&name)) {
                Ok(n) => format!("✓ {name}: key saved (chmod 600), {n} models available. /model {name} to pick one"),
                Err(e) => { let _ = crate::providers::remove_key(&name); format!("✗ {name}: {e} (not saved)") }
            };
            let a = app.active.clone();
            app.note(&a, msg);
        } else if line.starts_with('/') {
            app.command(line);
        } else if !line.is_empty() || !images.is_empty() {
            app.chips = images;
            app.send(if line.is_empty() { "(see the attached image)" } else { line });
        }
        let mut out = vec![];
        for (name, v) in app.views.iter_mut() {
            for it in v.items.drain(..) {
                match it {
                    Item::Note(m) => out.push(json!({"type": "notice", "tab": name, "message": m})),
                    Item::Err(m) => out.push(json!({"type": "error", "tab": name, "message": m})),
                    _ => {}
                }
            }
        }
        if let Some(p) = app.picker.take() {
            let items: Vec<Value> = p.all.iter().map(|(v, l, g)| json!({"value": v, "label": l, "group": g})).collect();
            out.push(json!({"type": "picker", "tab": app.active, "title": p.title, "cmd": p.cmd, "current": p.cur, "items": items}));
        }
        if let Some(name) = &app.secret {
            out.push(json!({"type": "secret", "tab": app.active, "provider": name}));
        }
        if let Some(step) = app.outside.take().filter(|s| s.first().is_some_and(|k| k == "edit")) {
            out.push(json!({"type": "notice", "tab": app.active, "message": format!("memory file: {}", step.last().cloned().unwrap_or_default())}));
        } else if let Some(step) = app.outside.take() {
            out.push(json!({"type": "notice", "tab": app.active,
                "message": format!("this step needs a terminal for now: run `qh team {}` in Terminal", step.join(" "))}));
        }
        if app.map.take().is_some() || app.team_view.take().is_some() {
            out.push(json!({"type": "notice", "tab": app.active, "message": "the map and team room aren't drawn in the app yet"}));
        }
        if app.side.is_some() {
            app.close_side();
            out.push(json!({"type": "notice", "tab": app.active, "message": "side chat is only in the terminal UI for now"}));
        }
        out.push(json!({"type": "active", "tab": app.active}));
        app.quit = false;
        out
    }
}

#[cfg(test)]
mod tick_tests {
    use super::*;

    #[test]
    fn an_idle_screen_is_redrawn_when_the_team_changes_and_now_and_then() {
        let (s, half, long) = (Duration::from_secs(1), Duration::from_secs(29), Duration::from_secs(30));
        for (gen, seen, running, since, want) in [
            (5, 5, false, s, false), (5, 5, true, s, false), (5, 5, true, half, false),
            (6, 5, false, s, true), (6, 5, true, s, true),
            (5, 5, true, long, true), (5, 5, false, long, false),
        ] {
            assert_eq!(tick_due(gen, seen, running, since), want, "{gen} {seen} {running} {since:?}");
        }
    }
}

#[cfg(test)]
mod paste_tests {
    use super::*;

    fn hub() -> Arc<Hub> {
        Hub::new(crate::config::load_defaults(), Some(format!("paste-{}", std::process::id())), Box::new(|_, _| {}), true)
    }

    #[test]
    fn workers_show_under_their_parent_and_ctrl_x_stops_one() {
        let _env = crate::hub::tests::ENV.lock().unwrap_or_else(|e| e.into_inner());
        let h = hub();
        h.paused.store(true, std::sync::atomic::Ordering::Relaxed);
        let cwd = std::env::temp_dir();
        h.add("lead", None, "", "user", None, false, Some(cwd.clone())).unwrap();
        h.add("rev", None, "review", "lead", None, false, Some(cwd.clone())).unwrap();
        h.add("other", None, "", "user", None, false, Some(cwd)).unwrap();
        *lock(&h.get("rev").unwrap().status) = "working";
        let mut app = App::blank(h.clone());
        app.active = "lead".into();
        app.views.entry("rev".into()).or_default().push(Item::Tool { title: "Read src/ui.rs".into(), args: String::new(), result: String::new(), open: false });
        let panel: Vec<String> = app.worker_panel("lead", 80).iter().map(|l| l.spans.iter().map(|s| s.content.to_string()).collect()).collect();
        assert!(panel[0].contains("1 running") && panel[1].contains("rev") && panel[1].contains("Read src/ui.rs"), "{panel:?}");
        assert!(app.worker_panel("other", 80).is_empty(), "only the tab that spawned it");
        app.handle(Ui::Term(TermEvent::Key(KeyEvent::new(KeyCode::Char('x'), ratatui::crossterm::event::KeyModifiers::CONTROL))));
        assert!(h.get("rev").unwrap().cancel.load(std::sync::atomic::Ordering::Relaxed), "the one running worker stops");
        // finished: still shown, marked done
        *lock(&h.get("rev").unwrap().status) = "idle";
        let panel: Vec<String> = app.worker_panel("lead", 80).iter().map(|l| l.spans.iter().map(|s| s.content.to_string()).collect()).collect();
        assert!(panel[1].contains("done"), "{panel:?}");
    }

    /// The room draws no prompt: a paste must not vanish into the buffer it no longer shows.
    #[test]
    fn a_paste_goes_to_the_room_not_the_hidden_prompt() {
        let _env = crate::hub::tests::ENV.lock().unwrap_or_else(|e| e.into_inner());
        let mut app = App::blank(hub());
        app.team_view = Some(crate::teamview::TeamView::default());
        app.input = "keep".chars().collect();
        app.cur = 4;
        app.handle(Ui::Term(TermEvent::Paste("hello".into())));
        assert_eq!(app.input.iter().collect::<String>(), "keep", "the prompt is hidden under the room, so a paste must not land in it");
        assert_eq!(app.cur, 4);
    }

    /// The attachment picker asks about the prompt's next message, so it can't open over the room.
    #[test]
    fn a_pasted_image_path_opens_no_picker_under_the_room() {
        let _env = crate::hub::tests::ENV.lock().unwrap_or_else(|e| e.into_inner());
        let shot = std::env::temp_dir().join(format!("qh-room-paste-{}.png", std::process::id()));
        std::fs::write(&shot, b"\x89PNG").unwrap();
        let mut app = App::blank(hub());
        app.team_view = Some(crate::teamview::TeamView::default());
        app.handle(Ui::Term(TermEvent::Paste(shot.to_string_lossy().to_string())));
        assert!(app.picker.is_none(), "the picker belongs to the prompt that isn't drawn");
        assert!(app.input.is_empty());
        let _ = std::fs::remove_file(&shot);
    }
}

#[cfg(test)]
mod answered_tests {
    use crate::hub::Hub;

    /// A team answer whose session is closed used to go to the first open tab, whatever project
    /// it was in.
    #[test]
    fn a_closed_sessions_answer_stays_in_its_project() {
        let _env = crate::hub::tests::ENV.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("qh-answered-{}", std::process::id()));
        let (here, other) = (base.join("here"), base.join("other"));
        std::fs::create_dir_all(&here).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let hub = Hub::new(crate::config::load_defaults(), Some(format!("answered-{}", std::process::id())), Box::new(|_, _| {}), true);
        hub.add("elsewhere", None, "", "", None, false, Some(other.clone())).unwrap();
        assert!(super::fallback_session(&hub, &here).is_none(), "another project's tab never takes it");
        hub.add("mine", None, "", "", None, false, Some(here.clone())).unwrap();
        assert_eq!(super::fallback_session(&hub, &here).map(|m| m.name.clone()).as_deref(), Some("mine"));
        let _ = std::fs::remove_dir_all(&base);
    }
}

#[cfg(test)]
mod btw_tests {
    use super::*;

    #[test]
    fn parse_btw_distinguishes_pick_index_and_question() {
        assert_eq!(parse_btw(""), BtwArg::Pick);
        assert_eq!(parse_btw("   "), BtwArg::Pick);
        assert_eq!(parse_btw("@3"), BtwArg::Index(3));
        assert_eq!(parse_btw(" @12 "), BtwArg::Index(12));
        assert_eq!(parse_btw("why?"), BtwArg::Ask("why?"));
        assert_eq!(parse_btw("  why does this work? "), BtwArg::Ask("why does this work?"));
    }

    #[test]
    fn load_view_turns_btw_message_into_collapsed_side_item() {
        let _env = crate::hub::tests::ENV.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("qh-btw-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let hub = Hub::new(crate::config::load_defaults(), Some(format!("btw-view-{}", std::process::id())), Box::new(|_, _| {}), true);
        let m = hub.add("main", None, "", "", None, false, Some(root.clone())).unwrap();
        m.push(json!({"role": "user", "content": "hello"}));
        m.push(json!({"role": "assistant", "content": "hi there"}));
        m.push(json!({
            "role": "user",
            "content": format!("{SIDE_FORK_PREFIX}Q: why?\nA: because"),
            "btw": {"title": "btw: hi there · 1 question"}
        }));
        let mut app = App::blank(hub);
        app.load_view("main");
        let items = &app.views["main"].items;
        assert_eq!(items.len(), 3);
        assert!(matches!(&items[0], Item::User(s) if s == "hello"));
        assert!(matches!(&items[1], Item::Reply(s) if s == "hi there"));
        match &items[2] {
            Item::Side { title, body, open } => {
                assert_eq!(title, "btw: hi there · 1 question");
                assert_eq!(body, "Q: why?\nA: because");
                assert!(!open);
            }
            _ => panic!("expected Item::Side"),
        }
        // Ctrl+O toggles the newest Tool or Side item
        app.set_active("main");
        app.key(KeyEvent::new(KeyCode::Char('o'), Mods::CONTROL));
        assert!(matches!(&app.views["main"].items[2], Item::Side { open: true, .. }));
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod fork_tests {
    use super::*;

    #[test]
    fn parse_fork_and_default_names() {
        assert_eq!(parse_fork(""), ForkArg::Pick);
        assert_eq!(parse_fork("alt"), ForkArg::Run { upto: None, name: Some("alt") });
        assert_eq!(parse_fork("@end"), ForkArg::Run { upto: None, name: None });
        assert_eq!(parse_fork("@4"), ForkArg::Run { upto: Some(4), name: None });
        assert_eq!(parse_fork("@4 alt"), ForkArg::Run { upto: Some(4), name: Some("alt") });
        assert!(matches!(parse_fork("@bad"), ForkArg::Err(_)));
        assert!(matches!(parse_fork("--worktree"), ForkArg::Err(_)));
        assert!(matches!(parse_fork("a b"), ForkArg::Err(_)));

        let existing = vec!["main".into()];
        assert_eq!(next_fork_name("main", &existing), "main-fork");
        let existing = vec!["main".into(), "main-fork".into()];
        assert_eq!(next_fork_name("main", &existing), "main-fork2");
        let existing = vec!["main".into(), "main-fork".into(), "main-fork2".into()];
        assert_eq!(next_fork_name("main", &existing), "main-fork3");
    }

    #[test]
    fn fork_picker_uses_msg_indices_and_command_notes_later_edits() {
        let _env = crate::hub::tests::ENV.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("qh-ui-fork-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let hub = Hub::new(crate::config::load_defaults(), Some(format!("ui-fork-{}", std::process::id())), Box::new(|_, _| {}), true);
        let m = hub.add("main", None, "", "", None, false, Some(root.clone())).unwrap();
        let f = root.join("later.txt");
        std::fs::write(&f, "v0").unwrap();
        m.push(json!({"role": "user", "content": "first question"}));          // 1
        m.push(json!({"role": "assistant", "content": "first answer"}));       // 2
        m.push(json!({"role": "user", "content": "edit later.txt"}));          // 3
        lock(&m.turn).ckpt.snapshot("write_file", &json!({"path": f.to_string_lossy()}), &root, 1, "edit later.txt");
        std::fs::write(&f, "v1").unwrap();
        m.push(json!({"role": "assistant", "content": "", "tool_calls": []})); // 4 (no text, skipped in picker)
        m.push(json!({"role": "tool", "content": "ok"}));                      // 5 (skipped)
        m.push(json!({"role": "assistant", "content": "edited later.txt"}));   // 6

        let mut app = App::blank(hub);
        app.load_view("main");
        app.set_active("main");
        app.command("/fork");
        let p = app.picker.take().expect("fork picker should open");
        assert_eq!(p.cmd, "/fork");
        assert_eq!(p.all[0].0, "@end");
        assert_eq!(p.all[0].1, "now (end of chat)");
        // values are indices into m.msgs, newest first: 6, 3, 2, 1
        let vals: Vec<&str> = p.all.iter().skip(1).map(|(v, _, _)| v.as_str()).collect();
        assert_eq!(vals, vec!["@6", "@3", "@2", "@1"]);
        assert!(!p.all[1].1.contains("changed after")); // @6: after turn 1
        assert!(p.all[3].1.contains("1 file changed after")); // @2: before turn 1's edit

        // fork at @2: switches active tab to main-fork and notes later.txt
        app.command("/fork @2");
        assert_eq!(app.active, "main-fork");
        let notes: Vec<&str> = app.views["main-fork"].items.iter().filter_map(|it| match it {
            Item::Note(s) => Some(s.as_str()),
            _ => None,
        }).collect();
        assert!(notes.iter().any(|n| n.contains("later.txt") && n.contains("/undo")), "{notes:?}");
        let _ = std::fs::remove_dir_all(&root);
    }
}

#[cfg(test)]
mod agent_cmd_tests {
    use super::*;

    struct Guard(std::path::PathBuf, Option<std::ffi::OsString>, Option<std::ffi::OsString>);
    impl Drop for Guard {
        fn drop(&mut self) {
            match &self.1 {
                Some(v) => std::env::set_var("QH_STATE_DIR", v),
                None => std::env::remove_var("QH_STATE_DIR"),
            }
            match &self.2 {
                Some(v) => std::env::set_var("QH_CONFIG", v),
                None => std::env::remove_var("QH_CONFIG"),
            }
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn agents_command_picks_lists_and_opens_agent_tab() {
        let _env = lock(&crate::hub::tests::ENV);
        let root = std::env::temp_dir().join(format!("qh-ui-agents-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let proj = root.join("proj");
        std::fs::create_dir_all(&proj).unwrap();
        let _guard = Guard(root.clone(), std::env::var_os("QH_STATE_DIR"), std::env::var_os("QH_CONFIG"));
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        std::env::set_var("QH_CONFIG", root.join("cfg/config.toml"));

        let cfg = crate::config::load_defaults();
        crate::providers::init(&cfg);
        let hub = Hub::new(cfg, Some(format!("ui-ag-{}", std::process::id())), Box::new(|_, _| {}), true);
        hub.add("main", None, "", "", None, false, Some(proj.clone())).unwrap();
        let mut app = App::blank(hub.clone());
        app.load_view("main");
        app.set_active("main");

        // no agents yet: prints setup instructions, does not open a picker
        app.command("/agents");
        assert!(app.picker.is_none());
        assert!(matches!(app.views["main"].items.back(), Some(Item::Note(s)) if s.contains(".qh/agents/")));

        // add an agent file
        std::fs::create_dir_all(proj.join(".qh/agents")).unwrap();
        std::fs::write(
            proj.join(".qh/agents/reviewer.md"),
            "---\nname: reviewer\ndescription: Check diffs\nmodel: openai:gpt-5\ntools: read_file, grep\n---\nReview strictly.\n",
        ).unwrap();

        // /agents opens picker
        app.command("/agents");
        let p = app.picker.take().expect("expected agents picker");
        assert_eq!(p.cmd, "/agents");
        assert_eq!(p.all.len(), 1);
        assert_eq!(p.all[0].0, "reviewer");

        // /agents list prints name, description, model and path
        app.command("/agents list");
        assert!(matches!(
            app.views["main"].items.back(),
            Some(Item::Note(s)) if s.contains("reviewer") && s.contains("Check diffs") && s.contains("openai:gpt-5") && s.contains("reviewer.md")
        ));

        // /agents unknown errors listing known agents
        app.command("/agents nope");
        assert!(matches!(app.views["main"].items.back(), Some(Item::Err(s)) if s.contains("no agent nope") && s.contains("reviewer")));

        // /agents reviewer opens a new active tab running that agent
        app.command("/agents reviewer");
        assert_eq!(app.active, "reviewer");
        let w = hub.get("reviewer").expect("expected reviewer tab");
        let s = lock(&w.set);
        assert_eq!((s.provider.as_str(), s.model.as_str(), s.agent.as_deref()), ("openai", "gpt-5", Some("reviewer")));
        let names: Vec<&str> = s.tools.iter().filter_map(|t| t["function"]["name"].as_str()).collect();
        assert_eq!(names, vec!["read_file", "grep"]);
    }
}

#[cfg(test)]
mod row_tests {
    use super::*;

    #[test]
    fn edit_counts_skip_the_unchanged_lines_around_it() {
        assert_eq!(edit_counts("def add(a, b):\n    return a + b", "def add(a, b):\n    \"\"\"Sum.\"\"\"\n    return a + b"), (0, 1));
        assert_eq!(edit_counts("a\nb\nc", "a\nX\nc"), (1, 1));
        assert_eq!(edit_counts("a\nb", ""), (2, 0));
    }

    #[test]
    fn result_hint_drops_what_the_row_already_says() {
        assert_eq!(result_hint("edit_file", "edited /tmp/x/main.py"), "done");
        assert_eq!(result_hint("edit_file", "edited /tmp/x/main.py\nsyntax error at line 3"), "syntax error at line 3");
        assert_eq!(result_hint("read_file", "1\tdef add(a, b):\n2\t    return a"), "def add(a, b):");
        assert_eq!(result_hint("edit_file", "error: old text not found"), "error: old text not found");
        assert_eq!(result_hint("bash", "exit 0"), "exit 0");
    }

    #[test]
    fn previews_are_plain_words() {
        assert_eq!(first_line("\n## Added `add()` and **mul**"), "Added add() and mul");
        assert_eq!(first_line("- ran `python main.py`"), "ran python main.py");
    }
}

/// The screen cells between two points, in reading order (rows wrap like a terminal selection).
fn sel_cells(a: (u16, u16), b: (u16, u16), area: Rect) -> Vec<(u16, u16)> {
    let (s, e) = if (a.1, a.0) <= (b.1, b.0) { (a, b) } else { (b, a) };
    let mut out = vec![];
    for y in s.1..=e.1.min(area.bottom().saturating_sub(1)) {
        let x0 = if y == s.1 { s.0 } else { area.x };
        let x1 = if y == e.1 { e.0 } else { area.right().saturating_sub(1) };
        out.extend((x0..=x1.min(area.right().saturating_sub(1))).map(|x| (x, y)));
    }
    out
}

/// The text under a selection, each row's trailing blanks trimmed.
fn sel_text(buf: &ratatui::buffer::Buffer, a: (u16, u16), b: (u16, u16)) -> String {
    let mut rows: Vec<String> = vec![];
    let mut cur: Option<u16> = None;
    for (x, y) in sel_cells(a, b, buf.area) {
        if cur != Some(y) {
            rows.push(String::new());
            cur = Some(y);
        }
        if let (Some(c), Some(r)) = (buf.cell((x, y)), rows.last_mut()) {
            r.push_str(c.symbol());
        }
    }
    rows.iter().map(|r| r.trim_end()).collect::<Vec<_>>().join("\n")
}

/// Put text on the clipboard: the desktop's own tool when there is one, and OSC 52 always, which
/// most terminals honour (and which reaches your own machine's clipboard over ssh). Returns how.
fn copy_text(text: &str) -> &'static str {
    use std::io::Write;
    let tools: &[(&str, &[&str])] = if cfg!(target_os = "macos") {
        &[("pbcopy", &[])]
    } else if cfg!(windows) {
        &[("clip", &[])]
    } else if std::env::var_os("WAYLAND_DISPLAY").is_some() {
        &[("wl-copy", &[]), ("xclip", &["-selection", "clipboard"])]
    } else {
        &[("xclip", &["-selection", "clipboard"]), ("xsel", &["-ib"])]
    };
    let mut done = false;
    for (prog, args) in tools {
        let child = std::process::Command::new(prog).args(*args).stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();
        if let Ok(mut c) = child {
            let ok = c.stdin.take().is_some_and(|mut i| i.write_all(text.as_bytes()).is_ok());
            // wl-copy stays behind to serve the clipboard: reap it off the UI thread
            std::thread::spawn(move || { let _ = c.wait(); });
            if ok { done = true; break }
        }
    }
    let b64 = crate::image::b64(text.as_bytes());
    let mut out = std::io::stdout();
    let _ = write!(out, "\x1b]52;c;{b64}\x07");
    let _ = out.flush();
    if done { "" } else { " (through the terminal; if it didn't land, hold Shift while dragging)" }
}

#[cfg(test)]
mod select_tests {
    use super::*;
    use ratatui::buffer::Buffer;

    #[test]
    fn a_drag_reads_like_a_terminal_selection() {
        let mut buf = Buffer::empty(Rect::new(0, 0, 10, 3));
        buf.set_string(0, 0, "hello", Style::new());
        buf.set_string(0, 1, "big world", Style::new());
        buf.set_string(0, 2, "end", Style::new());
        assert_eq!(sel_text(&buf, (1, 0), (2, 0)), "el");
        assert_eq!(sel_text(&buf, (3, 0), (2, 1)), "lo\nbig", "rows wrap; trailing blanks go");
        assert_eq!(sel_text(&buf, (2, 2), (3, 0)), "lo\nbig world\nend", "dragging upward is the same selection");
    }
}
