//! Several named sessions in one process that can message each other. The hub
//! owns the turn threads, so it runs without a UI; the UI only renders events.
//! One GPU means one generation at a time: every model call takes `model`.
use crate::checkpoints::Checkpoints;
use crate::config::{state_dir, Config};
use crate::context::{content, role};
use crate::tools::schema;
use crate::{engine, prompt, session, tools};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

pub const MAX_HOPS: u32 = 6; // automatic message chain length before waiting for the user
const ASK_TIMEOUT: u64 = 180; // seconds an ask() waits while the target sits idle without answering
const MUTATING: [&str; 3] = ["write_file", "edit_file", "rename_symbol"];
pub const MODES: [&str; 4] = ["ask", "auto-edit", "auto", "plan"];

pub fn mode_help(mode: &str) -> &'static str {
    match mode {
        "auto-edit" => "file edits run without asking; bash and browser typing still ask",
        "plan" => "read-only: the agent explores and writes a plan; nothing is changed until you switch mode",
        "auto" => "everything runs without asking except dangerous commands (rm, sudo, git push…) and pay/delete clicks",
        _ => "asks before anything that changes something",
    }
}

pub const HUB_TOOLS: [&str; 5] = ["list_sessions", "read_session", "send_message", "ask", "spawn"];

pub enum Answer {
    Yes,
    Always(String),
    No,
}

pub enum Event {
    Token(String),
    ToolCall { name: String, args: Value },
    ToolResult { #[allow(dead_code)] name: String, result: String },
    Compact { stage: &'static str, before: usize, after: usize },
    Notice(String),
    /// the project's check, run after a turn that edited files
    Verify { cmd: String, ok: bool, secs: f64, tail: String },
    Done { tokens: u64 },
    /// `guard`: the call crosses a safety line (sandbox::guard); it asks in every mode and offers no "always"
    /// (network asks excepted: those may add a `net:` rule)
    Confirm { tool: String, args: Value, reply: Sender<Answer>, cwd: PathBuf, warn: String, guard: bool },
    Added,
    /// a memory saved, replaced, forgotten, or a team note proposed / approved / declined
    Remembered { action: String, scope: String, name: String, path: PathBuf },
    Log(String),
    Changed,
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Clone)]
pub struct Settings {
    pub think: bool,
    pub effort: String, // with think on: "" = the model's default, else low | medium | high
    pub model: String,
    pub provider: String, // "" = the local Ollama in config; else a [providers.x] name
    pub profile: String,
    pub allow: Vec<String>,
    pub tools: Vec<Value>,
    pub agent: Option<String>,
}

pub struct Turn {
    pub usage: crate::usage::Usage, // this tab's tokens and $ this run
    pub plan_pct: Option<f64>, // ChatGPT plan window used, when the backend says
    pub browsing: bool, // the model has opened a page: send the rest of the browser tools
    pub tokens: u64,
    /// the turn ended (however it ended): Done goes out once the tab is free (a prompt sent on turn_done
    /// then runs instead of queueing, and a rewind isn't "busy")
    pub done: bool,
    pub chars_at: usize,
    pub streamed: usize,
    pub ratio: f64,
    pub tps: f64,
    pub changed: BTreeSet<String>,
    pub ckpt: Checkpoints,
}

struct Msg {
    sender: String,
    text: String,
    hops: u32,
    reply: Option<Sender<String>>,
    report: bool, // a completion report: never itself reported back, so two sessions can't ping-pong
}

#[derive(Default)]
pub struct Ctl {
    inbox: VecDeque<Msg>,
    pub hops: u32,
    reply: Option<Sender<String>>,
    /// Sessions that get this turn's final reply automatically: the asker, or whoever sent the work.
    owed: Vec<String>,
    pub asking: String,
    pub running: bool,
    /// Context-only messages queued while a turn is running (e.g. a forked side chat).
    pub pending: Vec<Value>,
}

pub struct Member {
    pub name: String,
    pub purpose: Mutex<String>, // the session's role: set by spawn, /role, or named from its first real request
    /// The role was only named from the first request: it labels the tab and routes work, but stays
    /// out of the system prompt (it would tell a lone session to refuse other work, and changing
    /// the prompt mid-conversation throws away the provider's prompt cache).
    pub named: AtomicBool,
    pub spawner: String,
    pub session: Mutex<PathBuf>,
    pub cwd: Mutex<PathBuf>, // this session's working folder; bash `cd` moves only this session
    /// the project, fixed when the session starts: file tools write here without asking, and
    /// sandboxed commands may write here (a `cd` elsewhere doesn't move it)
    pub root: PathBuf,
    /// additional folders granted read/write access via --add-dir or /add-dir
    pub extra_dirs: Mutex<Vec<PathBuf>>,
    /// this session's allowlist proxy for sandboxed commands, started on first use: (port, Unix socket)
    proxy: std::sync::OnceLock<Option<(u16, Option<PathBuf>)>>,
    pub msgs: Mutex<Vec<Value>>,
    pub set: Mutex<Settings>,
    pub turn: Mutex<Turn>,
    pub status: Mutex<&'static str>,
    pub ctl: Mutex<Ctl>,
    pub cancel: Arc<AtomicBool>,
    pub thinking: AtomicBool, // the model is streaming its reasoning right now
    chars: AtomicUsize, // size of msgs, refreshed on every change so the UI never re-measures
}

impl Member {
    /// Call after changing msgs.
    pub fn touched(&self, msgs: &[Value]) {
        let now = crate::context::chars(msgs);
        self.chars.store(now, Relaxed);
        // shrunk (compact, /clear): the last request's count is stale, so re-estimate from the
        // size now, or the status bar keeps showing the old total until the next reply
        let mut t = lock(&self.turn);
        if now < t.chars_at {
            t.tokens = (now as f64 / t.ratio) as u64;
            (t.chars_at, t.streamed) = (now, 0);
        }
    }

    /// Add a message and append it to the transcript right away, so a long turn survives
    /// the process being killed.
    pub fn push(&self, msg: Value) {
        let mut msgs = lock(&self.msgs);
        self.chars.fetch_add(crate::context::chars(std::slice::from_ref(&msg)), Relaxed);
        session::append(&lock(&self.session), &msg);
        msgs.push(msg);
    }

    pub fn cwd(&self) -> PathBuf {
        lock(&self.cwd).clone()
    }

    pub fn extra_dirs(&self) -> Vec<PathBuf> {
        lock(&self.extra_dirs).clone()
    }

    /// The sandbox context as it stands, without starting the proxy (for /sandbox).
    pub fn sandbox_now(&self) -> crate::sandbox::Ctx {
        crate::sandbox::Ctx { root: self.root.clone(), extra_dirs: self.extra_dirs(), proxy: self.proxy.get().cloned().flatten(), tab: self.name.clone(),
                              stop: Some(self.cancel.clone()) }
    }

    pub fn status(&self) -> &'static str {
        *lock(&self.status)
    }

    /// Exact count from the last model call plus an estimate of everything added since.
    pub fn live_tokens(&self) -> u64 {
        let chars = self.chars.load(Relaxed);
        let t = lock(&self.turn);
        t.tokens + t.streamed as u64 + (chars.saturating_sub(t.chars_at) as f64 / t.ratio) as u64
    }
}

pub type Emit = Box<dyn Fn(&str, Event) + Send + Sync>;

/// A message between sessions, kept briefly for the map view.
#[derive(Clone)]
pub struct Link {
    pub from: String,
    pub to: String,
    pub kind: &'static str, // msg | ask | report | spawn
    pub at: std::time::Instant,
}

pub struct Hub {
    pub cfg: Config,
    pub id: String,
    emit: Emit,
    pub members: Mutex<Vec<Arc<Member>>>,
    pub model: Fifo,
    pub holder: Mutex<String>,
    files: Mutex<HashMap<String, String>>,
    pub written: Mutex<HashMap<PathBuf, String>>, // file -> the session that last wrote it this run
    pub links: Mutex<VecDeque<Link>>,
    pub paused: AtomicBool,
    pub auto_yes: bool,
    mode: AtomicU8, // index into MODES
    /// every tab's tokens and $ this run, closed tabs included
    pub spent: Mutex<crate::usage::Usage>,
    pub cost_warn: crate::usage::Warn,
    /// dollars added to the budgets by answering "always" to a budget ask: (session, day)
    pub budget_raise: Mutex<(f64, f64)>,
}

const EXTRA_DIRS_PREFIX: &str = "Additional writable folders: ";

fn with_extra_dirs_line(sys: &str, dirs: &[PathBuf]) -> String {
    let has = sys.lines().any(|l| l.starts_with(EXTRA_DIRS_PREFIX));
    if dirs.is_empty() && !has {
        return sys.to_string();
    }
    let mut lines: Vec<String> = sys.lines().filter(|l| !l.starts_with(EXTRA_DIRS_PREFIX)).map(String::from).collect();
    if !dirs.is_empty() {
        let list: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
        lines.push(format!("{EXTRA_DIRS_PREFIX}{}", list.join(", ")));
    }
    lines.join("\n")
}

fn hubs_dir() -> PathBuf {
    state_dir().join("hubs")
}

impl Hub {
    pub fn new(cfg: Config, id: Option<String>, emit: Emit, auto_yes: bool) -> Arc<Hub> {
        let cfg_mode = cfg.mode.clone();
        Arc::new(Hub {
            cfg, id: id.unwrap_or_else(session::stamp), emit, members: Mutex::new(vec![]),
            model: Fifo::default(), holder: Mutex::new(String::new()), files: Mutex::new(HashMap::new()),
            written: Mutex::new(HashMap::new()), links: Mutex::new(VecDeque::new()),
            mode: AtomicU8::new(MODES.iter().position(|m| *m == cfg_mode).unwrap_or(0) as u8),
            paused: AtomicBool::new(false), auto_yes,
            spent: Mutex::new(Default::default()), cost_warn: Default::default(), budget_raise: Default::default(),
        })
    }

    /// The model new sessions start on: `/model default`, kept across runs.
    pub fn default_model(&self) -> (String, String) {
        let saved = std::fs::read_to_string(state_dir().join("default_model")).unwrap_or_default();
        match saved.trim() {
            "" => cfg_model(&self.cfg),
            id => crate::providers::parse_model(id),
        }
    }

    /// The model a session in `cwd` starts on: this project's saved model, else the global default.
    pub fn default_model_for(&self, cwd: &Path) -> (String, String) {
        project_model(cwd).unwrap_or_else(|| self.default_model())
    }

    pub fn set_default_model(&self, provider: &str, model: &str) {
        let _ = std::fs::create_dir_all(state_dir());
        let _ = std::fs::write(state_dir().join("default_model"), crate::providers::display(provider, model));
    }

    /// A model picked with /model: it goes to the top of the recent list and becomes what new
    /// tabs (and the next run) start on.
    pub fn used_model(&self, provider: &str, model: &str) {
        let id = crate::providers::display(provider, model);
        let mut list = recent_models();
        list.retain(|m| *m != id);
        list.insert(0, id);
        list.truncate(5);
        let _ = std::fs::create_dir_all(state_dir());
        let _ = std::fs::write(state_dir().join("recent_models"), list.join("\n"));
        self.set_default_model(provider, model);
    }

    pub fn emit(&self, name: &str, ev: Event) {
        (self.emit)(name, ev)
    }

    pub fn changed(&self) {
        self.emit("", Event::Changed)
    }

    pub fn get(&self, name: &str) -> Option<Arc<Member>> {
        lock(&self.members).iter().find(|m| m.name == name).cloned()
    }

    pub fn names(&self) -> Vec<String> {
        lock(&self.members).iter().map(|m| m.name.clone()).collect()
    }

    pub fn system_for(&self, name: &str, profile: &str, cwd: &Path) -> String {
        format!("{}\n\nYou are session '{name}'; the user sees sessions as tabs by name (\"the tests tab\" = \
session tests). Messages from other sessions start with [from <name>]. qh saves every session as it goes; \
`qh --resume` reopens the last workspace after quitting.", prompt::system(profile, cwd, &crate::tier::Limits::for_ctx(self.cfg.ctx)))
    }

    /// The tools sent with a request. Everything stays callable, but tool definitions are
    /// resent every call, so groups are only shown when they can matter: the browser's
    /// follow-up tools once a page is open, session messaging once there is another session.
    pub fn visible_tools(&self, m: &Member) -> Vec<Value> {
        let (tools, profile) = { let s = lock(&m.set); (s.tools.clone(), s.profile.clone()) };
        let solo = lock(&self.members).len() < 2;
        let browsing = profile == "browser" || lock(&m.turn).browsing;
        let (provider, model) = { let s = lock(&m.set); (s.provider.clone(), s.model.clone()) };
        let sees = crate::providers::resolve(&provider)
            .is_none_or(|p| p.kind != crate::providers::Kind::Ollama || crate::tier::caps(&p.base, &model).vision);
        let team = crate::team::running_here(&m.cwd());
        tools.into_iter().filter(|t| {
            let n = t["function"]["name"].as_str().unwrap_or("");
            if (n == "screenshot" && !sees) || (matches!(n, "ask_team" | "tell_team" | "promise" | "read_team_file" | "list_team_files") && !team) {
                return false;
            }
            !(solo && matches!(n, "list_sessions" | "read_session" | "send_message" | "ask"))
                && (browsing || n == "browse" || !crate::browser::TOOLS.contains(&n))
        }).collect()
    }

    /// What /tokens shows: context used and left before compaction, this tab's and the session's spend.
    pub fn tokens_text(&self, m: &Member) -> String {
        let (t, r) = { let t = lock(&m.turn); (t.tokens, t.ratio) };
        let now = crate::context::estimate(&lock(&m.msgs), r);
        let (u, pct) = { let t = lock(&m.turn); (t.usage, t.plan_pct) };
        let all = *lock(&self.spent);
        let plan = pct.map(|p| format!("\nChatGPT plan: {p:.0}% of the current window used")).unwrap_or_default();
        let (c, at) = self.ctx_for(m, false);
        format!("last request {t}/{c} · now ≈{now} · compacts at {at} ({} left)\nthis tab: {}\nsession: {}{plan}",
                at.saturating_sub(now), u.line(), all.line())
    }

    /// The qh_status tool: what the user's screen shows, compact and read-only.
    pub fn status_text(&self, m: &Member) -> String {
        let mut out = vec![format!("context: {}", self.tokens_text(m))];
        out.push(crate::prompt::git_status(&m.cwd()).unwrap_or_else(|| "Git: not a repository.".into()));
        if crate::team::running_here(&m.cwd()) {
            let me = crate::team::me().unwrap_or_default();
            let ppl: Vec<String> = crate::team::people().into_iter().map(|(login, _, state, sessions, role)| format!("{login} ({role}, {state}{})",
                if sessions.is_empty() { String::new() } else { format!(", sessions {}", sessions.join(" ")) })).collect();
            out.push(format!("team: you are {me}; {}", if ppl.is_empty() { "no teammates yet".into() } else { ppl.join("; ") }));
            let ed = crate::team::editing();
            out.push(if ed.is_empty() { "teammates editing: nothing right now".into() } else { format!("teammates editing: {}", ed.join("; ")) });
        }
        out.join("\n")
    }

    /// System prompt plus the session's role, if it has one.
    pub fn system_msg(&self, name: &str, profile: &str, role: &str, cwd: &Path) -> String {
        let mut s = self.system_for(name, profile, cwd);
        if let Some(n) = crate::ide::note() {
            s += "\n";
            s += n;
        }
        if !role.is_empty() {
            s += &format!("\nYour role in this workspace: {role}. Stay on it; send other work to the session it belongs to.");
        }
        s
    }

    /// Name a session's role from its first request: the label only, the prompt is unchanged.
    pub fn name_role(&self, m: &Member, role: &str) {
        *lock(&m.purpose) = role.to_string();
        m.named.store(true, Relaxed);
        session::set_title(&lock(&m.session), role);
        self.save();
        self.changed();
    }

    /// The role that goes into the system prompt: none when it was only named automatically.
    fn prompt_role(m: &Member) -> String {
        if m.named.load(Relaxed) { String::new() } else { lock(&m.purpose).clone() }
    }

    /// Give a session a role and put it into its system prompt.
    pub fn set_role(&self, m: &Member, role: &str) {
        *lock(&m.purpose) = role.to_string();
        m.named.store(false, Relaxed);
        let (profile, agent) = { let s = lock(&m.set); (s.profile.clone(), s.agent.clone()) };
        let mut sys = self.system_msg(&m.name, &profile, role, &m.cwd());
        if let Some(a) = agent.as_deref().and_then(|n| crate::agents::get(&m.cwd(), n)) {
            sys += &agent_prompt(&a);
        }
        let sys = with_extra_dirs_line(&sys, &m.extra_dirs());
        let mut msgs = lock(&m.msgs);
        if let Some(first) = msgs.first_mut() {
            first["content"] = sys.into();
        }
        m.touched(&msgs);
        drop(msgs);
        self.save();
        self.changed();
    }

    fn sync_extra_dirs(&self, m: &Member) {
        let dirs = m.extra_dirs();
        let mut msgs = lock(&m.msgs);
        let updated = msgs.first().and_then(|f| f["content"].as_str()).and_then(|s| {
            let u = with_extra_dirs_line(s, &dirs);
            (u != s).then_some(u)
        });
        if let Some(u) = updated {
            msgs[0]["content"] = u.into();
            m.touched(&msgs);
        }
    }

    /// Grant this tab read/write access to another folder alongside its project root.
    pub fn add_dir(&self, m: &Member, path: &Path) -> Result<PathBuf, String> {
        if path.as_os_str().is_empty() {
            return Err("folder path is empty".into());
        }
        let resolved = tools::resolve(&m.cwd(), &path.to_string_lossy());
        let dir = crate::sandbox::valid_extra_dir(&resolved)?;
        if dir != m.root {
            let mut dirs = lock(&m.extra_dirs);
            if !dirs.contains(&dir) {
                dirs.push(dir.clone());
            }
        }
        self.sync_extra_dirs(m);
        self.save();
        self.changed();
        Ok(dir)
    }

    /// Started with no project (in home): the folder a `cd` lands in becomes one, so the agent can
    /// work there like Claude Code does instead of asking for every file. Some(folder) when it was taken.
    pub fn adopt_cwd(&self, m: &Member) -> Option<PathBuf> {
        if crate::sandbox::project(&m.root).is_some() {
            return None;
        }
        let dir = crate::sandbox::valid_extra_dir(&m.cwd()).ok()?;
        if m.extra_dirs().iter().any(|d| crate::sandbox::under(&dir, d)) {
            return None;
        }
        let dir = self.add_dir(m, &dir).ok()?;
        self.emit(&m.name, Event::Notice(format!("project: {} (you started in home, so the folder qh moved into became the project; /add-dir remove <path> undoes it)", dir.display())));
        Some(dir)
    }

    /// Revoke a previously added writable folder from this tab.
    pub fn remove_dir(&self, m: &Member, path: &Path) -> Result<PathBuf, String> {
        if path.as_os_str().is_empty() {
            return Err("folder path is empty".into());
        }
        let resolved = tools::resolve(&m.cwd(), &path.to_string_lossy());
        let target = crate::sandbox::canon(&resolved);
        let removed = {
            let mut dirs = lock(&m.extra_dirs);
            let Some(i) = dirs.iter().position(|d| d == &target || d == &resolved || d.as_path() == path) else {
                return Err(format!("not an added folder: {}", path.display()));
            };
            dirs.remove(i)
        };
        self.sync_extra_dirs(m);
        self.save();
        self.changed();
        Ok(removed)
    }

    /// A spawned worker gets no `spawn`: it does its task and reports back, instead of
    /// spawning more copies of itself.
    pub fn tools_for(&self, profile: &str, spawned: bool) -> Vec<Value> {
        let mut t = tools::build(profile, &self.cfg);
        t.extend(hub_schemas().into_iter().filter(|s| !(spawned && s["function"]["name"] == "spawn")));
        // a second opinion: not in a tier S window, where every schema costs
        if profile != "browser" && crate::tier::tier(self.cfg.ctx) != "S" {
            t.push(crate::route::ask_schema());
        }
        if !self.cfg.fetch_model.is_empty() && profile != "browser" {
            t.push(crate::route::fetch_schema());
        }
        // inside VS Code: the editor's context, problems, and opening files there
        if crate::ide::active() && profile != "browser" {
            t.extend(crate::ide::schemas());
        }
        t
    }

    pub fn add(&self, name: &str, profile: Option<&str>, purpose: &str, spawner: &str,
               path: Option<PathBuf>, think: bool, cwd: Option<PathBuf>) -> Result<Arc<Member>, String> {
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err("session names are one word".into());
        }
        if self.get(name).is_some() {
            return Err(format!("session {name} already exists"));
        }
        let profile = profile.unwrap_or(&self.cfg.profile).to_string();
        let mut msgs = path.as_deref().map(session::load).unwrap_or_default();
        let path = path.unwrap_or_else(session::new_path);
        let cwd = cwd.filter(|c| c.is_dir()).unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| crate::config::home()));
        let sys = json!({"role": "system", "content": self.system_msg(name, &profile, purpose, &cwd)});
        let default = self.default_model_for(&cwd);
        if msgs.first().is_some_and(|m| role(m) == "system") {
            msgs[0] = sys;
        } else {
            msgs.insert(0, sys);
        }
        let m = Arc::new(Member {
            name: name.into(), purpose: Mutex::new(purpose.into()), spawner: spawner.into(),
            session: Mutex::new(path.clone()),
            root: crate::sandbox::canon(&cwd),
            extra_dirs: Mutex::new(vec![]),
            proxy: std::sync::OnceLock::new(),
            cwd: Mutex::new(cwd),
            msgs: Mutex::new(msgs),
            set: Mutex::new(Settings {
                effort: String::new(),
                think, model: default.1, provider: default.0, tools: self.tools_for(&profile, !spawner.is_empty()), profile,
                allow: self.cfg.allow.clone(),
                agent: None,
            }),
            turn: Mutex::new(new_turn(&path)),
            status: Mutex::new("idle"),
            ctl: Mutex::new(Ctl::default()),
            cancel: Arc::new(AtomicBool::new(false)),
            thinking: AtomicBool::new(false),
            chars: AtomicUsize::new(0),
            named: AtomicBool::new(false),
        });
        m.touched(&lock(&m.msgs));
        lock(&self.members).push(m.clone());
        self.save();
        self.emit(name, Event::Added);
        Ok(m)
    }

    /// Fork `src` into a new tab `name` sharing its folder, optionally cut right after `msgs[upto_msg]`.
    pub fn fork(&self, src: &str, name: &str, upto_msg: Option<usize>) -> Result<Arc<Member>, String> {
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err("session names are one word".into());
        }
        if self.get(name).is_some() {
            return Err(format!("session {name} already exists"));
        }
        let from = self.get(src).ok_or_else(|| format!("no session {src}"))?;
        let (mut msgs, after_turn) = {
            let all = lock(&from.msgs);
            match upto_msg {
                Some(i) if i >= all.len() => return Err(format!("no message @{i} in {src}")),
                Some(i) => {
                    let after = all[..i].iter().filter(|x| role(x) == "user").count();
                    (all[..=i].to_vec(), Some(after))
                }
                None => (all.clone(), None),
            }
        };
        engine::repair(&mut msgs);
        let cwd = from.cwd();
        let root = from.root.clone();
        let set = lock(&from.set).clone();
        let purpose = lock(&from.purpose).clone();
        let named = from.named.load(Relaxed);
        let prompt_role = if named { String::new() } else { purpose.clone() };
        // rebuilt for the new name, keeping what set_role/reset keep: the agent's prompt and added folders
        let mut sys_text = self.system_msg(name, &set.profile, &prompt_role, &cwd);
        if let Some(a) = set.agent.as_deref().and_then(|n| crate::agents::get(&cwd, n)) {
            sys_text += &agent_prompt(&a);
        }
        let sys = json!({"role": "system", "content": with_extra_dirs_line(&sys_text, &from.extra_dirs())});
        if msgs.first().is_some_and(|m| role(m) == "system") {
            msgs[0] = sys;
        } else {
            msgs.insert(0, sys);
        }
        let path = session::new_path();
        session::save(&path, &msgs);
        let ckpt_path = ckpt_dir(&path);
        let ckpt = {
            let t = lock(&from.turn);
            match after_turn {
                None => t.ckpt.clone_until(usize::MAX, &ckpt_path),
                Some(0) => Checkpoints::new(ckpt_path),
                Some(n) => t.ckpt.clone_until(n - 1, &ckpt_path),
            }
        };
        let m = Arc::new(Member {
            name: name.into(), purpose: Mutex::new(purpose), spawner: String::new(),
            session: Mutex::new(path),
            root,
            proxy: std::sync::OnceLock::new(),
            cwd: Mutex::new(cwd),
            // the copied system prompt names these folders: the fork gets the same access
            extra_dirs: Mutex::new(from.extra_dirs()),
            msgs: Mutex::new(msgs),
            set: Mutex::new(set),
            turn: Mutex::new(turn_with(ckpt)),
            status: Mutex::new("idle"),
            ctl: Mutex::new(Ctl::default()),
            cancel: Arc::new(AtomicBool::new(false)),
            thinking: AtomicBool::new(false),
            chars: AtomicUsize::new(0),
            named: AtomicBool::new(named),
        });
        m.touched(&lock(&m.msgs));
        lock(&self.members).push(m.clone());
        self.save();
        self.emit(name, Event::Added);
        Ok(m)
    }

    /// Apply a custom agent: append its prompt, restrict its tools (if set), and set its model
    /// (if set). Unknown tool names are ignored with a one-line warning (also emitted as a Notice).
    pub fn apply_agent(&self, m: &Member, a: &crate::agents::Agent) -> Option<String> {
        let mut warn = None;
        {
            let mut s = lock(&m.set);
            s.agent = Some(a.name.clone());
            if let Some(wanted) = &a.tools {
                if wanted.len() == 1 && tools::PROFILES.contains(&wanted[0].as_str()) {
                    s.profile = wanted[0].clone();
                    s.tools = self.tools_for(&s.profile, !m.spawner.is_empty());
                } else {
                    let pool = self.tools_for("all", !m.spawner.is_empty());
                    let mut kept: Vec<Value> = vec![];
                    let mut unknown: Vec<String> = vec![];
                    for name in wanted {
                        if let Some(t) = pool.iter().find(|t| t["function"]["name"].as_str() == Some(name.as_str())) {
                            if !kept.iter().any(|k| k["function"]["name"].as_str() == Some(name.as_str())) {
                                kept.push(t.clone());
                            }
                        } else if !unknown.contains(name) {
                            unknown.push(name.clone());
                        }
                    }
                    s.tools = kept;
                    if !unknown.is_empty() {
                        warn = Some(format!("warning: agent {} ignored unknown tool{}: {}",
                            a.name, if unknown.len() == 1 { "" } else { "s" }, unknown.join(", ")));
                    }
                }
            }
            if let Some(model) = &a.model {
                (s.provider, s.model) = crate::providers::parse_model(model);
            }
        }
        let extra = agent_prompt(a);
        if !extra.is_empty() {
            let mut msgs = lock(&m.msgs);
            if let Some(first) = msgs.first_mut().filter(|x| role(x) == "system") {
                let updated = format!("{}{extra}", content(first));
                first["content"] = updated.into();
            }
            m.touched(&msgs);
        }
        if let Some(w) = &warn {
            self.emit(&m.name, Event::Notice(w.clone()));
        }
        self.save();
        warn
    }

    /// Fresh session for a member (/clear, /profile): new transcript, same name.
    pub fn reset(&self, m: &Member, profile: Option<&str>) {
        let path = session::new_path();
        let mut set = lock(&m.set);
        if let Some(p) = profile {
            set.profile = p.into();
            set.agent = None;
            set.tools = self.tools_for(p, !m.spawner.is_empty());
        }
        let mut sys = self.system_msg(&m.name, &set.profile, &Self::prompt_role(m), &m.cwd());
        if let Some(a) = set.agent.as_deref().and_then(|n| crate::agents::get(&m.cwd(), n)) {
            sys += &agent_prompt(&a);
        }
        let sys = with_extra_dirs_line(&sys, &m.extra_dirs());
        let msgs = vec![json!({"role": "system", "content": sys})];
        m.touched(&msgs);
        *lock(&m.msgs) = msgs;
        *lock(&m.turn) = new_turn(&path);
        *lock(&m.session) = path;
        lock(&m.ctl).pending.clear();
        drop(set);
        self.save();
    }

    pub fn close(&self, name: &str) {
        let m = {
            let mut ms = lock(&self.members);
            let i = ms.iter().position(|m| m.name == name);
            i.map(|i| ms.remove(i))
        };
        if let Some(m) = m {
            m.cancel.store(true, Relaxed);
            crate::bg::kill_tab(name);
            self.release_files(name);
        }
        self.save();
        self.changed();
    }

    pub fn save(&self) {
        let ms: Vec<Value> = lock(&self.members).iter().map(|m| {
            let s = lock(&m.set);
            let mut v = json!({
                "name": m.name, "profile": s.profile, "purpose": *lock(&m.purpose), "named": m.named.load(Relaxed), "spawner": m.spawner,
                "session": lock(&m.session).display().to_string(), "cwd": m.cwd().display().to_string(),
                "root": m.root.display().to_string(),
                "extra_dirs": m.extra_dirs().iter().map(|d| d.display().to_string()).collect::<Vec<_>>(),
                "model": s.model, "provider": s.provider
            });
            if let Some(ag) = &s.agent {
                v["agent"] = json!(ag);
            }
            v
        }).collect();
        let _ = std::fs::create_dir_all(hubs_dir());
        let _ = std::fs::write(hubs_dir().join(format!("{}.json", self.id)),
                               serde_json::to_string_pretty(&json!({"members": ms})).unwrap_or_default());
    }

    pub fn latest() -> Option<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(hubs_dir()).into_iter().flatten().flatten()
            .map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "json")).collect();
        v.sort();
        v.pop()
    }

    pub fn restore(&self, path: &Path) {
        let data: Value = std::fs::read_to_string(path).ok().and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let mut restored = false;
        for d in data["members"].as_array().into_iter().flatten() {
            let g = |k: &str| d[k].as_str().unwrap_or("").to_string();
            let sp = PathBuf::from(g("session"));
            let p = g("profile");
            let cwd = Some(PathBuf::from(g("cwd"))).filter(|c| !c.as_os_str().is_empty());
            let root = Some(PathBuf::from(g("root"))).filter(|c| c.is_dir()).or(cwd.clone());
            let named = d["named"].as_bool().unwrap_or(false);
            let role = if named { String::new() } else { g("purpose") };
            if let Ok(m) = self.add(&g("name"), Some(p.as_str()).filter(|p| !p.is_empty()), &role, &g("spawner"),
                                    Some(sp).filter(|p| p.exists()), false, root) {
                restored = true;
                if let Some(c) = cwd.filter(|c| c.is_dir()) {
                    *lock(&m.cwd) = c; // where its last `cd` left it, inside or outside the project
                }
                if named {
                    *lock(&m.purpose) = g("purpose");
                    m.named.store(true, Relaxed);
                }
                let mut extras = vec![];
                for raw in d["extra_dirs"].as_array().into_iter().flatten().filter_map(|v| v.as_str()) {
                    // re-validate on restore: a folder may have been deleted or turned into a symlink
                    if let Ok(dir) = crate::sandbox::valid_extra_dir(Path::new(raw)) {
                        if dir != m.root && !extras.contains(&dir) {
                            extras.push(dir);
                        }
                    }
                }
                if !extras.is_empty() {
                    *lock(&m.extra_dirs) = extras;
                    self.sync_extra_dirs(&m);
                }
                let ag = g("agent");
                if !ag.is_empty() {
                    if let Some(a) = crate::agents::get(&m.cwd(), &ag) {
                        self.apply_agent(&m, &a);
                    } else {
                        lock(&m.set).agent = Some(ag);
                    }
                }
                let mut s = lock(&m.set);
                if !g("model").is_empty() {
                    s.model = g("model");
                    s.provider = g("provider");
                }
            }
        }
        if restored {
            self.save();
        }
    }

    // ---- turns ------------------------------------------------------------

    fn link(&self, from: &str, to: &str, kind: &'static str) {
        let mut l = lock(&self.links);
        if l.len() >= 200 {
            l.pop_front();
        }
        l.push_back(Link { from: from.into(), to: to.into(), kind, at: std::time::Instant::now() });
    }

    /// Queue a message; wake the recipient if it is idle.
    pub fn send(self: &Arc<Self>, to: &str, text: &str, sender: &str, hops: u32, reply: Option<Sender<String>>) -> bool {
        let Some(m) = self.get(to) else { return false };
        if sender != "user" {
            self.link(sender, to, if reply.is_some() { "ask" } else { "msg" });
        }
        if sender != "user" {
            self.emit("", Event::Log(format!("{sender} → {to}: {text}")));
        }
        lock(&m.ctl).inbox.push_back(Msg { sender: sender.into(), text: text.into(), hops, reply, report: false });
        self.next(&m);
        self.changed();
        true
    }

    /// Tell a session that work it sent has finished.
    fn send_report(self: &Arc<Self>, to: &str, text: &str, sender: &str, hops: u32) {
        let Some(m) = self.get(to) else { return };
        self.link(sender, to, "report");
        self.emit("", Event::Log(format!("{sender} → {to}: {}", text.lines().next().unwrap_or(""))));
        lock(&m.ctl).inbox.push_back(Msg { sender: sender.into(), text: text.into(), hops, reply: None, report: true });
        self.next(&m);
        self.changed();
    }

    /// Who should hear when a turn on these messages ends: the senders of work, but not for a
    /// completion report (two sessions would ping-pong), the user (who sees the turn), or a
    /// worker this session spawned (it works for this session, not the other way round).
    fn owed_for(&self, me: &str, batch: &[(String, bool)]) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for (sender, report) in batch {
            let worker = self.get(sender).is_some_and(|s| s.spawner == me);
            if !report && sender != "user" && !worker && self.get(sender).is_some() && !out.contains(sender) {
                out.push(sender.clone());
            }
        }
        out
    }

    /// Messages that belong in the turn already running: completion reports, and follow-ups from
    /// a session waiting on this turn's result. Taken off the inbox so they don't start a turn of
    /// their own after this one.
    pub fn take_followups(&self, m: &Member) -> Vec<String> {
        if self.paused.load(Relaxed) {
            return vec![];
        }
        let mut c = lock(&m.ctl);
        let owed = c.owed.clone();
        let (mut out, mut keep) = (vec![], VecDeque::new());
        while let Some(msg) = c.inbox.pop_front() {
            if msg.reply.is_none() && msg.hops <= MAX_HOPS && (msg.report || owed.contains(&msg.sender)) {
                c.hops = c.hops.max(msg.hops);
                out.push(format!("[from {}] {}", msg.sender, msg.text));
            } else {
                keep.push_back(msg);
            }
        }
        c.inbox = keep;
        out
    }

    /// Context-only messages queued while this turn is running (e.g. a forked side chat).
    pub fn take_pending(&self, m: &Member) -> Vec<Value> {
        std::mem::take(&mut lock(&m.ctl).pending)
    }

    /// Add a context-only message without starting a turn: pushed and saved now when idle,
    /// or queued on `Ctl.pending` while a turn is running so mid-turn tool ordering stays valid.
    pub fn push_context(&self, m: &Member, msg: Value) -> bool {
        let mut c = lock(&m.ctl);
        if c.running {
            c.pending.push(msg);
            return false;
        }
        m.push(msg);
        let msgs = lock(&m.msgs);
        session::save(&lock(&m.session), &msgs);
        true
    }

    fn next(self: &Arc<Self>, m: &Arc<Member>) {
        // looked up before taking ctl: never lock the member list while holding a session's ctl
        if self.get(&m.name).is_none() {
            return;
        }
        let mut c = lock(&m.ctl);
        if c.running || c.inbox.is_empty() {
            return;
        }
        if self.paused.load(Relaxed) || c.inbox[0].hops > MAX_HOPS {
            *lock(&m.status) = "held";
            drop(c);
            self.changed();
            return;
        }
        let msg = c.inbox.pop_front().unwrap();
        c.hops = msg.hops;
        c.running = true;
        let mut text = if msg.sender == "user" { msg.text } else { format!("[from {}] {}", msg.sender, msg.text) };
        // other sessions' messages that queued up while this one was busy go in the same turn,
        // so it answers once instead of once per message
        let mut batch = vec![(msg.sender.clone(), msg.report)];
        if msg.sender != "user" && msg.reply.is_none() {
            while c.inbox.front().is_some_and(|n| n.sender != "user" && n.reply.is_none() && n.hops <= MAX_HOPS) {
                let n = c.inbox.pop_front().unwrap();
                c.hops = c.hops.max(n.hops);
                text += &format!("\n\n[from {}] {}", n.sender, n.text);
                batch.push((n.sender, n.report));
            }
        }
        if msg.reply.is_some() {
            text += &format!("\n(reply with your answer as your final message; it is returned to {})", msg.sender);
        }
        let asker = msg.reply.is_some().then(|| msg.sender.clone());
        c.reply = msg.reply;
        drop(c);
        // set before the turn starts, so its send_message already knows who gets the result
        let owed = match asker { Some(a) => vec![a], None => self.owed_for(&m.name, &batch) };
        lock(&m.ctl).owed = owed;
        m.cancel.store(false, Relaxed);
        *lock(&m.status) = "working";
        let (hub, m, sender) = (self.clone(), m.clone(), msg.sender);
        // a session the user opened gets its role named from its first real request
        let name_it = sender == "user" && lock(&m.purpose).is_empty() && is_work(&text);
        let request = if name_it { text.clone() } else { String::new() };
        std::thread::Builder::new().name(format!("qh-{}", m.name)).spawn(move || {
            if name_it {
                let (hub, m) = (hub.clone(), m.clone());
                std::thread::spawn(move || {
                    if let Some(role) = engine::label(&hub, &m, &request) {
                        if lock(&m.purpose).is_empty() {
                            hub.name_role(&m, &role);
                        }
                    }
                });
            }
            let request = text.clone();
            let fin = engine::run(&hub, &m, text);
            hub.release_files(&m.name);
            // a teammate's request we accepted: they hear it's done (or stopped)
            crate::team::request_done(&m.name, &m.cwd(), &request, &fin);
            // in a team project: refresh this session's fact sheet (decided / next) for teammates
            if crate::team::running_here(&m.cwd()) && !fin.starts_with("error") && fin != "interrupted" {
                let (hub, m, fin) = (hub.clone(), m.clone(), fin.clone());
                std::thread::spawn(move || {
                    if let Some((decided, next)) = engine::sheet(&hub, &m, &request, &fin) {
                        crate::team::set_sheet(&m.name, &m.cwd(), &decided, &next);
                    }
                });
            }
            let (reply, owed, hops) = {
                let mut c = lock(&m.ctl);
                (c.reply.take(), std::mem::take(&mut c.owed), c.hops)
            };
            if let Some(r) = reply {
                let _ = r.send(if fin.is_empty() { "(no answer)".into() } else { fin });
            } else {
                // whoever sent the work hears when it is done, so it can tell the user
                for to in owed {
                    let what = if to == m.spawner { "task done" } else { "finished what you sent" };
                    hub.send_report(&to, &format!("{what}: {fin}\n(This is a completion report; no reply needed. \
                        Tell the user what happened if it matters to them.)"), &m.name, hops + 1);
                }
            }
            *lock(&m.status) = "idle";
            // a teammate's answer queued during this turn's last model call would otherwise wait
            // for the user's next message: take it now (under ctl, so none slips in between)
            let late = {
                let mut c = lock(&m.ctl);
                drain_pending_locked(&m, &mut c);
                c.running = false;
                crate::team::answers_for(&m.name)
            };
            let done = { let mut t = lock(&m.turn); std::mem::take(&mut t.done).then_some(t.tokens) };
            if let Some(tokens) = done { hub.emit(&m.name, Event::Done { tokens }) }
            for a in late {
                hub.emit(&m.name, Event::Notice("teammate's answer arrived".into()));
                hub.send(&m.name, &a, "user", 0, None);
            }
            hub.changed();
            hub.next(&m);
        }).expect("spawn turn thread");
    }

    pub fn mode_name(&self) -> &'static str {
        MODES[self.mode.load(Relaxed) as usize % MODES.len()]
    }

    pub fn set_mode(&self, name: &str) -> bool {
        match MODES.iter().position(|m| *m == name) {
            Some(i) => {
                self.mode.store(i as u8, Relaxed);
                self.changed();
                true
            }
            None => false,
        }
    }

    pub fn cycle_mode(&self) -> &'static str {
        let next = (self.mode.load(Relaxed) as usize + 1) % MODES.len();
        self.mode.store(next as u8, Relaxed);
        self.changed();
        MODES[next]
    }

    /// Whether the current mode approves this call without asking.
    pub(crate) fn mode_allows(&self, m: &Member, tool: &str, a: &Value) -> bool {
        let edit = matches!(tool, "write_file" | "edit_file" | "rename_symbol");
        match self.mode_name() {
            "auto-edit" => edit,
            "auto" => match tool {
                "bash" => {
                    let cmd = a["cmd"].as_str().unwrap_or("");
                    !tools::dangerous(cmd)
                        // rm in temp folders, inside the sandbox: nothing it can delete matters
                        || (crate::sandbox::enabled(&self.cfg) && a["unsandboxed"].as_bool() != Some(true)
                            && tools::temp_rm_only(cmd, &m.cwd()))
                }
                "click" => !tools::COSTLY_CLICK.is_match(&crate::browser::label(a)),
                _ => true,
            },
            _ => false,
        }
    }

    /// Ask the user. `guard` is why the call crosses a safety line: then neither the mode nor -y
    /// approves it, and with nobody to answer (headless) it is refused.
    pub fn confirm(&self, m: &Member, tool: &str, args: &Value, guard: Option<&str>) -> bool {
        if guard.is_none() && (self.auto_yes || self.mode_allows(m, tool, args)) {
            return true;
        }
        match self.ask(m, tool, args, guard) {
            Answer::Yes => true,
            Answer::Always(rule) => {
                self.emit(&m.name, Event::Notice(format!("auto-approving {rule} from now on (/allow lists rules)")));
                lock(&m.set).allow.extend(rule.split(", ").map(String::from));
                true
            }
            Answer::No => false,
        }
    }

    /// Shows a confirm card and waits for its answer (No when cancelled); logged to the timeline.
    pub fn ask(&self, m: &Member, tool: &str, args: &Value, guard: Option<&str>) -> Answer {
        *lock(&m.status) = "confirm";
        self.changed();
        let (tx, rx) = channel();
        let warn = guard.map(String::from).unwrap_or_else(|| self.others_files(m, tool, args));
        self.emit(&m.name, Event::Confirm { tool: tool.into(), args: args.clone(), reply: tx, cwd: m.cwd(), warn, guard: guard.is_some() });
        let ans = loop {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(a) => break a,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if !m.cancel.load(Relaxed) => continue,
                _ => break Answer::No,
            }
        };
        *lock(&m.status) = "working";
        self.changed();
        let what = match &ans { Answer::Yes => "allowed", Answer::Always(_) => "allowed always", Answer::No => "denied" };
        let subject = args["cmd"].as_str().or(args["path"].as_str()).or(args["host"].as_str())
            .or(args["text"].as_str()).unwrap_or("");
        crate::activity::record(&lock(&m.session), "ask", &format!("{tool} {subject}: {what}").replace("  ", " "),
            !matches!(ans, Answer::No), json!({"tool": tool, "answer": what, "by": "user", "guard": guard.is_some()}));
        ans
    }

    /// What this session's commands run with: its project and its allowlist proxy, whose every new
    /// host outside the allowlist is asked about (in every mode; "always" adds a `net:host` rule).
    pub fn sandbox_ctx(self: &Arc<Self>, m: &Arc<Member>) -> crate::sandbox::Ctx {
        let proxy = m.proxy.get_or_init(|| {
            if !crate::sandbox::enabled(&self.cfg) || cfg!(windows) || self.cfg.sandbox_network != "allowlist" {
                return None;
            }
            let (hub, name) = (Arc::downgrade(self), m.name.clone());
            let decide: crate::proxy::Decide = Arc::new(move |host: &str, port: u16| {
                let Some(hub) = hub.upgrade() else { return false };
                let Some(m) = hub.get(&name) else { return false };
                let log = |ok: bool, why: &str| crate::activity::record(&lock(&m.session), "net", &format!("{host}:{port}"), ok,
                    json!({"host": host, "port": port, "allowed": ok, "by": why}));
                if crate::sandbox::host_listed(host, &hub.cfg.sandbox_hosts) {
                    log(true, "allowlist");
                    return true;
                }
                let target = format!("net:{host}");
                if lock(&m.set).allow.iter().any(|r| r.starts_with("net:") && crate::engine::glob(r.as_bytes(), target.as_bytes())) {
                    log(true, "rule");
                    return true;
                }
                let ok = hub.confirm(&m, "network", &json!({"host": host, "port": port}),
                            Some(&format!("a command wants to reach {host}:{port}, which isn't on the allowlist")));
                log(ok, "user");
                ok
            });
            match crate::proxy::start(decide) {
                #[cfg(unix)]
                Ok(p) => Some((p.port, p.sock)),
                #[cfg(not(unix))]
                Ok(p) => Some((p.port, None)),
                Err(_) => None, // no proxy: commands get no network
            }
        });
        crate::sandbox::Ctx { root: m.root.clone(), extra_dirs: m.extra_dirs(), proxy: proxy.clone(), tab: m.name.clone(), stop: Some(m.cancel.clone()) }
    }

    /// (window, compact-at) for a session. A local model gets the configured window (what fits
    /// in VRAM); a cloud model its whole own window, since it runs on the provider's machines.
    /// `cloud_ctx` (0 = no cap) still caps it for anyone saving plan usage.
    pub fn ctx_for(&self, m: &Member, fetch: bool) -> (usize, usize) {
        let (provider, model) = { let s = lock(&m.set); (s.provider.clone(), s.model.clone()) };
        // a limit set with /context wins over everything: it's how you look for a model's sweet spot
        if let Some(c) = ctx_limit(&provider, &model) {
            return (c, c * 88 / 100);
        }
        if crate::providers::is_local(&provider, &model) {
            return (self.cfg.ctx, self.cfg.compact_at);
        }
        // with fetch, list the provider's models once so the window comes from it, not the fallback
        // (once per provider per run: a failed list isn't cached, and this runs every turn)
        // (without fetch, e.g. the status bar before the first turn, the list is fetched in the
        // background so the real window shows on a later redraw instead of the fallback)
        if crate::providers::info(&provider, &model).is_none() {
            static TRIED: Mutex<Vec<String>> = Mutex::new(Vec::new());
            let first = { let mut t = lock(&TRIED); !t.contains(&provider) && { t.push(provider.clone()); true } };
            if let (true, Some(p)) = (first, crate::providers::resolve(&provider)) {
                if fetch { let _ = crate::providers::models(&p); } else { std::thread::spawn(move || { let _ = crate::providers::models(&p); }); }
            }
        }
        let known = crate::providers::info(&provider, &model).and_then(|i| i.ctx).or_else(|| {
            let p = crate::providers::resolve(&provider)?;
            (p.kind == crate::providers::Kind::Ollama && p.local)
                .then(|| crate::backend::cloud_ctx(&self.cfg.host, &model, fetch)).flatten()
        });
        let cap = if self.cfg.cloud_ctx == 0 { usize::MAX } else { self.cfg.cloud_ctx };
        let c = known.unwrap_or(32768).min(cap).max(8192);
        (c, c * 88 / 100)
    }

    /// Size limits for a session, from the window its model actually has.
    pub fn limits(&self, m: &Member) -> crate::tier::Limits {
        crate::tier::Limits::for_ctx(self.ctx_for(m, false).0)
    }

    /// Every session idle with nothing queued: no work is in flight anywhere.
    pub fn quiet(&self) -> bool {
        // a copy of the list: holding it while taking a session's ctl lock would deadlock with
        // next(), which holds ctl and looks sessions up
        let ms = lock(&self.members).clone();
        ms.iter().all(|m| {
            let c = lock(&m.ctl);
            !c.running && (c.inbox.is_empty() || m.status() == "held")
        })
    }

    pub fn interrupt(&self, name: &str) {
        if let Some(m) = self.get(name) {
            m.cancel.store(true, Relaxed);
        }
    }

    pub fn pause(self: &Arc<Self>, on: bool) {
        self.paused.store(on, Relaxed);
        if !on {
            for m in lock(&self.members).clone() {
                if m.status() == "held" {
                    self.release(&m.name);
                }
            }
        }
        self.changed();
    }

    /// Let a member's held (hop-limited) messages through.
    pub fn release(self: &Arc<Self>, name: &str) {
        let Some(m) = self.get(name) else { return };
        for msg in lock(&m.ctl).inbox.iter_mut() {
            msg.hops = 0;
        }
        *lock(&m.status) = "idle";
        self.next(&m);
    }

    // ---- shared resources -------------------------------------------------

    pub fn claim_file(&self, me: &str, tool: &str, a: &Value, cwd: &Path) -> Option<String> {
        if !MUTATING.contains(&tool) {
            return None;
        }
        let path = a["path"].as_str().unwrap_or("");
        let key = if !path.is_empty() && tool != "rename_symbol" {
            tools::resolve(cwd, path).display().to_string()
        } else {
            "*project*".into()
        };
        let mut f = lock(&self.files);
        let owner = f.get(&key).or_else(|| f.get("*project*")).filter(|o| *o != me);
        if let Some(o) = owner {
            let what = if key == "*project*" { "the project".into() } else {
                Path::new(&key).file_name().unwrap_or_default().to_string_lossy().to_string()
            };
            return Some(format!("error: {what} is being edited by {o}; ask {o} or wait"));
        }
        f.insert(key, me.into());
        None
    }

    /// Files a session currently holds, for team presence.
    pub fn claimed_files(&self) -> Vec<String> {
        lock(&self.files).keys().cloned().collect()
    }

    fn release_files(&self, name: &str) {
        lock(&self.files).retain(|_, o| o != name);
    }

    /// Remember who wrote a file, so a later delete by someone else can be flagged.
    pub fn note_write(&self, me: &str, path: &str, cwd: &Path) {
        lock(&self.written).insert(tools::resolve(cwd, path), me.into());
    }

    /// For a dangerous bash command: files other sessions wrote this run that it would touch,
    /// e.g. "deletes 3 files s2 wrote (api-gateway/src/main.rs, …)". Empty when none.
    pub fn others_files(&self, m: &Member, tool: &str, a: &Value) -> String {
        let cmd = a["cmd"].as_str().unwrap_or("");
        if tool != "bash" || !tools::dangerous(cmd) {
            return String::new();
        }
        let cwd = m.cwd();
        let targets: Vec<PathBuf> = cmd.split(|c: char| c.is_whitespace() || ";&|".contains(c))
            .filter(|w| !w.is_empty() && !w.starts_with('-'))
            .flat_map(expand_braces)
            .map(|w| tools::resolve(&cwd, w.trim_matches(|c| c == '"' || c == '\'')))
            .filter(|p| p.exists() && p.components().count() > 3) // never match / or /home/x
            .collect();
        let mut hit: HashMap<String, Vec<String>> = HashMap::new();
        for (f, who) in lock(&self.written).iter() {
            if *who != m.name && targets.iter().any(|t| f.starts_with(t)) {
                hit.entry(who.clone()).or_default().push(f.strip_prefix(&cwd).unwrap_or(f).display().to_string());
            }
        }
        hit.into_iter().map(|(who, fs)| {
            let more = if fs.len() > 2 { ", …" } else { "" };
            format!("touches {} file(s) {who} wrote ({}{more})", fs.len(), fs[..fs.len().min(2)].join(", "))
        }).collect::<Vec<_>>().join("; ")
    }

    // ---- tools given to every member -------------------------------------

    pub fn tool(self: &Arc<Self>, me: &Member, name: &str, a: &Value) -> String {
        let s = |k: &str| a[k].as_str().unwrap_or("").to_string();
        let others = || self.names().join(", ");
        match name {
            "list_sessions" => lock(&self.members).iter().map(|m| {
                let mut row = format!("{}{}: {}", m.name, if m.name == me.name { " (you)" } else { "" }, m.status());
                let role = lock(&m.purpose).clone();
                if !role.is_empty() {
                    row += &format!(" — {role}");
                }
                if m.name != me.name {
                    let (task, out) = (last(m, "user"), last(m, "assistant"));
                    row += &if task.is_empty() { "\n  (no messages yet)".into() } else { format!("\n  task: {task}") };
                    if !out.is_empty() {
                        row += &format!("\n  latest: {out}");
                    }
                }
                row
            }).collect::<Vec<_>>().join("\n"),
            "read_session" => {
                let Some(m) = self.get(&s("name")) else { return format!("error: no session {}. Sessions: {}", s("name"), others()) };
                let n = a["last"].as_u64().unwrap_or(8) as usize;
                let msgs = lock(&m.msgs);
                let mut lines = vec![];
                for x in &msgs[1.max(msgs.len().saturating_sub(n * 2))..] {
                    if role(x) == "tool" {
                        lines.push(format!("  [{} → {}]", x["tool_name"].as_str().unwrap_or(""), squash(content(x), 120)));
                    } else if let Some(tc) = x["tool_calls"].as_array() {
                        for c in tc {
                            lines.push(format!("  [calls {} {}]", c["function"]["name"].as_str().unwrap_or(""),
                                               squash(&c["function"]["arguments"].to_string(), 120)));
                        }
                    } else if !content(x).is_empty() {
                        lines.push(format!("{}: {}", role(x), squash(content(x), 400)));
                    }
                }
                let body = lines[lines.len().saturating_sub(n * 3)..].join("\n");
                format!("{} is {}. Recent conversation:\n{}", m.name, m.status(), if body.is_empty() { "(empty)" } else { &body })
            }
            "send_message" => {
                let to = s("to");
                if to == me.name {
                    return "error: cannot message yourself".into();
                }
                // the result already goes back on its own; a message too would make it answer twice
                if lock(&me.ctl).owed.contains(&to) {
                    return format!("error: not sent. {to} gets your final reply automatically when you finish this turn; \
put your result or answer there.");
                }
                let hops = lock(&me.ctl).hops + 1;
                if !self.send(&to, &s("text"), &me.name, hops, None) {
                    // a teammate's login: that's another person's machine, which send_message can't reach
                    let login = to.trim_start_matches('@').split('/').next().unwrap_or("");
                    if let Ok(who) = crate::team::resolve_name(login) {
                        return format!("error: {who} is a teammate on another machine; send_message only reaches your own tabs. \
Use tell_team (to=\"{who}\") to hand them work, or ask_team to ask them something.");
                    }
                    return format!("error: no session {to}. Sessions: {}", others());
                }
                let held = if hops > MAX_HOPS { " (held: message chain too long, the user must release it)" } else { "" };
                format!("sent to {to}{held}")
            }
            "ask" => {
                let to = s("to");
                if to == me.name {
                    return "error: cannot ask yourself".into();
                }
                if self.get(&to).is_none() {
                    return format!("error: no session {to}. Sessions: {}", others());
                }
                // A asks B while B is blocked asking A (directly or down a chain) would deadlock
                let (mut seen, mut cur) = (BTreeSet::new(), to.clone());
                while !cur.is_empty() && seen.insert(cur.clone()) {
                    if cur == me.name {
                        return format!("error: {to} is waiting on you; answer it instead of asking back");
                    }
                    cur = self.get(&cur).map(|m| lock(&m.ctl).asking.clone()).unwrap_or_default();
                }
                let hops = {
                    let mut c = lock(&me.ctl);
                    c.asking = to.clone();
                    c.hops + 1
                };
                *lock(&me.status) = "asking";
                self.changed();
                let (tx, rx) = channel();
                self.send(&to, &s("question"), &me.name, hops, Some(tx));
                // Wait as long as the target is working or queued (a busy GPU can take many
                // minutes); only time out once it has sat idle with nothing to do. Esc cancels.
                let mut idle = 0u64;
                let got = loop {
                    match rx.recv_timeout(Duration::from_secs(1)) {
                        Ok(ans) => break Ok(ans),
                        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break Err("stopped without answering".to_string()),
                        Err(_) if me.cancel.load(Relaxed) => break Err("ask cancelled".to_string()),
                        Err(_) => {
                            // the target closed: its answer can never come, so stop waiting now
                            let Some(t) = self.get(&to) else { break Err("stopped without answering".to_string()) };
                            let busy = {
                                let c = lock(&t.ctl);
                                c.running || !c.inbox.is_empty()
                            };
                            idle = if busy { 0 } else { idle + 1 };
                            if idle >= ASK_TIMEOUT {
                                break Err(format!("sat idle {ASK_TIMEOUT}s without answering"));
                            }
                        }
                    }
                };
                let out = match got {
                    Ok(ans) => {
                        self.emit("", Event::Log(format!("  {to} → {}: {ans}", me.name)));
                        format!("{to} answered: {ans}")
                    }
                    Err(why) => format!("error: {to} {why}"),
                };
                lock(&me.ctl).asking.clear();
                *lock(&me.status) = "working";
                self.changed();
                out
            }
            "spawn" => {
                let (name, task) = (s("name"), s("task"));
                if self.get(&name).is_some() {
                    return format!("error: session {name} exists; use send_message");
                }
                let profile = Some(s("profile")).filter(|p| !p.is_empty());
                let agent_name = Some(s("agent")).filter(|x| !x.is_empty());
                let purpose: String = task.chars().take(80).collect();
                let cwd = me.cwd();
                let agent = match &agent_name {
                    Some(an) => match crate::agents::get(&cwd, an) {
                        Some(a) => Some(a),
                        None => {
                            let known: Vec<String> = crate::agents::find(&cwd).into_iter().map(|a| a.name).collect();
                            return if known.is_empty() {
                                format!("error: no agent {an} (none defined in .qh/agents/ or ~/.config/qh/agents/)")
                            } else {
                                format!("error: no agent {an}. Known: {}", known.join(", "))
                            };
                        }
                    },
                    None => None,
                };
                match self.add(&name, profile.as_deref(), &purpose, &me.name, None, false, Some(cwd.clone())) {
                    Ok(w) => {
                        // a worker runs on its parent's model, provider and added folders; a custom agent may set its own model
                        let (model, provider) = { let s = lock(&me.set); (s.model.clone(), s.provider.clone()) };
                        {
                            let mut s = lock(&w.set);
                            (s.model, s.provider) = (model, provider);
                        }
                        let extra: Vec<PathBuf> = me.extra_dirs().into_iter().filter(|d| *d != w.root).collect();
                        if !extra.is_empty() {
                            *lock(&w.extra_dirs) = extra;
                            self.sync_extra_dirs(&w);
                            self.save();
                        }
                        if let Some(a) = &agent {
                            self.apply_agent(&w, a);
                        }
                    }
                    Err(e) => return format!("error: {e}"),
                }
                // a worker started inside a teammate's work does that work too: same team role limits
                crate::team::inherit_work(&me.name, &name);
                let hops = lock(&me.ctl).hops + 1;
                self.send(&name, &format!("{task}\nYou are working in {} (relative paths resolve there).\n\
When finished, reply with a short summary; it is sent back automatically.", cwd.display()),
                          &me.name, hops, None);
                format!("spawned {name}; its result will arrive as a message from {name}")
            }
            _ => format!("error: unknown tool {name}"),
        }
    }
}

/// Push any context-only messages still queued when a turn finishes, without starting a turn.
fn drain_pending_locked(m: &Member, c: &mut Ctl) {
    let pending = std::mem::take(&mut c.pending);
    if !pending.is_empty() {
        for msg in pending {
            m.push(msg);
        }
        let msgs = lock(&m.msgs);
        session::save(&lock(&m.session), &msgs);
    }
}

/// `a/{b,c}/d` -> `a/b/d`, `a/c/d` (one level, enough for the paths models write).
fn expand_braces(w: &str) -> Vec<String> {
    match (w.find('{'), w.find('}')) {
        (Some(i), Some(j)) if i < j => w[i + 1..j].split(',').map(|x| format!("{}{x}{}", &w[..i], &w[j + 1..])).collect(),
        _ => vec![w.to_string()],
    }
}

/// A request that starts a job, not a question or chit-chat: worth naming the session after.
fn is_work(text: &str) -> bool {
    const ASKING: [&str; 12] = ["who", "what", "when", "where", "why", "how", "is", "are", "can", "could", "do", "does"];
    let t = text.trim();
    let first = t.split_whitespace().next().unwrap_or("").to_lowercase();
    t.split_whitespace().count() >= 5 && !t.ends_with('?') && !ASKING.contains(&first.as_str())
}

/// The model lock, granted in arrival order: a busy session can't keep winning it.
#[derive(Default)]
pub struct Fifo {
    q: Mutex<(u64, u64)>, // (next ticket, now serving)
    cv: std::sync::Condvar,
}

pub struct FifoGuard<'a>(&'a Fifo);

impl Drop for FifoGuard<'_> {
    fn drop(&mut self) {
        lock(&self.0.q).1 += 1;
        self.0.cv.notify_all();
    }
}

impl Fifo {
    /// Take a ticket; `waiting` runs once if the lock is not free right away.
    pub fn acquire(&self, waiting: impl FnOnce()) -> FifoGuard<'_> {
        let mut q = lock(&self.q);
        let me = q.0;
        q.0 += 1;
        if q.1 != me {
            waiting();
            while q.1 != me {
                q = self.cv.wait(q).unwrap_or_else(|e| e.into_inner());
            }
        }
        FifoGuard(self)
    }
}

fn ckpt_dir(path: &Path) -> PathBuf {
    path.parent().unwrap_or(Path::new(".")).join("checkpoints")
        .join(path.file_stem().unwrap_or_default())
}

fn turn_with(ckpt: Checkpoints) -> Turn {
    Turn { usage: Default::default(), plan_pct: None, browsing: false, tokens: 0, done: false, chars_at: 0, streamed: 0, ratio: 3.5, tps: 0.0, changed: BTreeSet::new(), ckpt }
}

fn new_turn(path: &Path) -> Turn {
    turn_with(Checkpoints::new(ckpt_dir(path)))
}

fn squash(s: &str, n: usize) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(n).collect()
}

fn last(m: &Member, r: &str) -> String {
    lock(&m.msgs).iter().rev().find(|x| role(x) == r && !content(x).is_empty() && !content(x).starts_with("[Summary"))
        .map(|x| squash(content(x), 160)).unwrap_or_default()
}

/// How files move between teammates, for every place the model learns about them.
pub const TEAM_FILES: &str = "Each teammate has their own git clone on their own machine: there is no shared workspace, and \
nothing you write reaches them by itself. They see your files only with read_team_file (live, read-only) or after you commit \
and push. Never tell a teammate files are \"in the shared workspace\". To hand off finished work: commit it to a branch \
qh/<your login>/<topic>, push it (git push asks the user first), then tell_team them the branch name.";

fn hub_schemas() -> Vec<Value> {
    vec![
        schema("list_sessions", "List sessions (tabs): status, task, latest output.", &[], &[]),
        schema("read_session", "Read another session's recent conversation.",
               &[("name", "string"), ("last", "integer")], &["name"]),
        schema("send_message", "Send a message to another session (does not wait for a reply).",
               &[("to", "string"), ("text", "string")], &["to", "text"]),
        schema("ask", "Ask another session a question and wait for its answer.",
               &[("to", "string"), ("question", "string")], &["to", "question"]),
        schema("spawn", "Start a worker session on a task; its result comes back to you. Pass agent to run a custom agent.",
               &[("name", "string"), ("task", "string"), ("profile", "string"), ("agent", "string")], &["name", "task"]),
        schema("ask_team", "Ask a teammate (another person on this team project, with their own agent and their own git clone \
on their own machine) about code they own or are changing: a function's shape, an API, what they're about to change. Name the \
file or function in the question and it goes to whoever is changing or using it. First call: their fact sheet (cheap). deep=true: \
their agent answers from its live session; the answer arrives later as a message, so keep working meanwhile. to = \"login\" or \
\"login/session\" (optional). To see their actual code, use read_team_file instead.",
               &[("question", "string"), ("to", "string"), ("deep", "boolean")], &["question"]),
        schema("tell_team", &format!("Send a teammate's agent a message, or manage requests you sent. \
action defaults to \"send\" (needs to and text; optional expires_minutes). Other actions: \
\"list\" (show sent requests and status; optional to filter), \
\"amend\" (edit an open request: needs id and text, optional packet fields), \
\"cancel\" (withdraw an open request: needs id), \
\"expire\" (expire an open request now: needs id). \
A sent request waits in their Requests until the person accepts it, then runs in their session on their machine; \
they may reply or decline instead. to = \"login\" or \"login/session\" (their first session when no session is named). \
Be specific: what to build, and the agreed interface. \
When you hand over work you started, also fill the packet they read on accepting: done and left (one item per line), files \
(comma-separated paths), watch_out (gotchas), branch (where your commits are). {TEAM_FILES}"),
               &[("action", "string"), ("to", "string"), ("text", "string"), ("id", "integer"), ("expires_minutes", "integer"),
                 ("done", "string"), ("left", "string"), ("files", "string"), ("watch_out", "string"), ("branch", "string")], &[]),
        schema("promise", "Write down what your code counts on in a teammate's function (its interface or behaviour: \
\"get_user returns None for unknown ids, never panics\", \"Order.total is in cents\"). Whenever anyone on the team changes \
that function, their edit is checked against it first, and a break is held and sent to you as a request instead of landing \
silently. Use it when your code relies on a teammate's function in a way a rename alone wouldn't show. name = the function.",
               &[("name", "string"), ("text", "string")], &["name", "text"]),
        schema("read_team_file", "Read a file live from a teammate's working copy (their clone, on their machine), uncommitted \
changes included; read-only. Their qh answers within seconds if they're online; secrets, git-ignored files and files outside \
the project are refused. path is relative to the project root. Lines are numbered; pass start_line/end_line for a range \
(at most 2000 lines per call). to = their login.",
               &[("to", "string"), ("path", "string"), ("start_line", "integer"), ("end_line", "integer")], &["to", "path"]),
        schema("list_team_files", "List the files a teammate has changed in their working copy against their last commit \
(git status on their machine), and their branch: a cheap way to find what to read with read_team_file. to = their login.",
               &[("to", "string")], &["to"]),
    ]
}

fn agent_prompt(a: &crate::agents::Agent) -> String {
    if a.prompt.is_empty() {
        String::new()
    } else {
        format!("\n\nAgent instructions ({}):\n{}", a.name, a.prompt)
    }
}

/// Parse `cfg.model` via `providers::parse_model`, keeping `cfg.default_provider` when set.
pub fn cfg_model(cfg: &Config) -> (String, String) {
    let (p, m) = crate::providers::parse_model(cfg.model.trim());
    if p.is_empty() && !cfg.default_provider.is_empty() && cfg.default_provider != "ollama" {
        (cfg.default_provider.clone(), m)
    } else {
        (p, m)
    }
}

/// The model a new session in `cwd` starts on: project model, else global default_model, else config.
pub fn resolve_default_model(cfg: &Config, cwd: &Path) -> (String, String) {
    if let Some(pm) = project_model(cwd) {
        return pm;
    }
    let saved = std::fs::read_to_string(state_dir().join("default_model")).unwrap_or_default();
    match saved.trim() {
        "" => cfg_model(cfg),
        id => crate::providers::parse_model(id),
    }
}

fn project_key(cwd: &Path) -> String {
    if cwd.as_os_str().is_empty() {
        return String::new();
    }
    let c = crate::sandbox::canon(cwd);
    let root = crate::sandbox::canon(&crate::teamview::project_root(&c));
    let s = root.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

fn project_models_path() -> PathBuf {
    state_dir().join("project_models.json")
}

fn read_project_models() -> serde_json::Map<String, Value> {
    std::fs::read_to_string(project_models_path()).ok()
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// The model last picked in `cwd`'s project, from `<state_dir>/project_models.json`.
pub fn project_model(cwd: &Path) -> Option<(String, String)> {
    let key = project_key(cwd);
    if key.is_empty() {
        return None;
    }
    let map = read_project_models();
    let id = map.get(&key)?.as_str()?.trim();
    (!id.is_empty()).then(|| crate::providers::parse_model(id))
}

/// Save the model for `cwd`'s project in `<state_dir>/project_models.json`.
pub fn set_project_model(cwd: &Path, provider: &str, model: &str) {
    let key = project_key(cwd);
    if key.is_empty() || model.trim().is_empty() {
        return;
    }
    let mut map = read_project_models();
    map.insert(key, json!(crate::providers::display(provider, model)));
    let _ = std::fs::create_dir_all(state_dir());
    let path = project_models_path();
    let tmp = state_dir().join(format!("project_models.{}.tmp", std::process::id()));
    let body = serde_json::to_string_pretty(&Value::Object(map)).unwrap_or_default();
    if std::fs::write(&tmp, &body).is_ok() && std::fs::rename(&tmp, &path).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::write(&path, &body);
}

/// Models picked with /model, newest first (at most 5), kept across runs.
pub fn recent_models() -> Vec<String> {
    std::fs::read_to_string(state_dir().join("recent_models")).unwrap_or_default()
        .lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()
}

/// Context limits set with /context, one `provider/model=tokens` line per model.
fn ctx_limits() -> Vec<(String, usize)> {
    std::fs::read_to_string(state_dir().join("context_limits")).unwrap_or_default().lines()
        .filter_map(|l| l.rsplit_once('=')).filter_map(|(k, v)| Some((k.trim().to_string(), v.trim().parse().ok()?)))
        .collect()
}

/// The limit set for this model with /context, if any.
pub fn ctx_limit(provider: &str, model: &str) -> Option<usize> {
    let id = crate::providers::display(provider, model);
    ctx_limits().into_iter().find(|(k, _)| *k == id).map(|(_, v)| v)
}

/// Set (Some) or clear (None) this model's limit; it applies to every tab on the model and survives restarts.
pub fn set_ctx_limit(provider: &str, model: &str, limit: Option<usize>) -> std::io::Result<()> {
    let id = crate::providers::display(provider, model);
    let mut v = ctx_limits();
    v.retain(|(k, _)| *k != id);
    if let Some(n) = limit {
        v.push((id, n));
    }
    std::fs::create_dir_all(state_dir())?;
    std::fs::write(state_dir().join("context_limits"), v.iter().map(|(k, n)| format!("{k}={n}\n")).collect::<String>())
}

/// "128k", "131072", "1m" → tokens. Anything else, or under 2k, is None.
pub fn parse_ctx(s: &str) -> Option<usize> {
    let s = s.trim().to_ascii_lowercase().replace(['_', ','], "");
    let (num, mul) = match s.as_bytes().last()? {
        b'k' => (&s[..s.len() - 1], 1024.0),
        b'm' => (&s[..s.len() - 1], 1024.0 * 1024.0),
        _ => (s.as_str(), 1.0),
    };
    let n = (num.parse::<f64>().ok()? * mul).round();
    (2048.0..=16.0 * 1024.0 * 1024.0).contains(&n).then_some(n as usize)
}

#[cfg(test)]
mod ctx_limit_tests {
    #[test]
    fn parses_context_sizes() {
        assert_eq!(super::parse_ctx("128k"), Some(131072));
        assert_eq!(super::parse_ctx("200000"), Some(200000));
        assert_eq!(super::parse_ctx("1M"), Some(1048576));
        assert_eq!(super::parse_ctx("1.5k"), None); // under 2k: refused
        assert_eq!(super::parse_ctx("lots"), None);
        assert_eq!(super::parse_ctx("0"), None);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    // tests that point QH_STATE_DIR somewhere run one at a time
    pub(crate) static ENV: Mutex<()> = Mutex::new(());

    #[test]
    fn a_turn_that_fails_still_says_its_done() {
        let _env = lock(&ENV);
        let root = std::env::temp_dir().join(format!("qh-done-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let mut cfg = crate::config::load();
        (cfg.host, cfg.model) = ("http://127.0.0.1:9".into(), "nothing-here".into()); // nobody listens: the turn errors
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        let tx = Mutex::new(tx);
        let hub = Hub::new(cfg, None, Box::new(move |_, e| {
            let _ = lock(&tx).send(match e { Event::Done { .. } => "done".into(), Event::Notice(n) => n, _ => String::new() });
        }), false);
        hub.add("a", None, "", "", None, false, Some(root.clone())).unwrap();
        assert!(hub.send("a", "hi", "user", 0, None));
        let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
        let mut seen = vec![];
        while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
            match rx.recv_timeout(left) { Ok(e) if e == "done" => return, Ok(e) => seen.push(e), Err(_) => break }
        }
        panic!("no Done after a failed turn (the apps would show it busy forever): {seen:?}");
    }

    #[test]
    fn delete_of_another_sessions_files_is_flagged() {
        let _env = lock(&ENV);
        let root = std::env::temp_dir().join(format!("qh-hub-{}", std::process::id()));
        std::fs::create_dir_all(root.join("api-gateway/src")).unwrap();
        std::fs::write(root.join("api-gateway/src/main.rs"), "x").unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let hub = Hub::new(crate::config::load(), None, Box::new(|_, _| {}), false);
        let core = hub.add("core", None, "", "", None, false, Some(root.clone())).unwrap();
        let s2 = hub.add("s2", None, "", "", None, false, Some(root.clone())).unwrap();
        hub.note_write("s2", "api-gateway/src/main.rs", &s2.cwd());
        let w = hub.others_files(&core, "bash", &json!({"cmd": "rm -rf api-gateway business-logic && mkdir -p x"}));
        assert!(w.contains("s2") && w.contains("main.rs"), "{w}");
        let w = hub.others_files(&core, "bash", &json!({"cmd": "rm -rf ./{gateway,api-gateway}"}));
        assert!(w.contains("s2"), "braces: {w}");
        // its own files and harmless commands raise nothing
        assert!(hub.others_files(&s2, "bash", &json!({"cmd": "rm -rf api-gateway"})).is_empty());
        assert!(hub.others_files(&core, "bash", &json!({"cmd": "ls api-gateway"})).is_empty());
    }

    #[test]
    fn a_named_role_labels_the_tab_but_stays_out_of_the_prompt() {
        let _env = lock(&ENV);
        let root = std::env::temp_dir().join(format!("qh-named-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let sys = |m: &Member| lock(&m.msgs)[0]["content"].as_str().unwrap_or("").to_string();
        let hub = Hub::new(crate::config::load(), Some("n1".into()), Box::new(|_, _| {}), false);
        let a = hub.add("a", None, "", "", None, false, Some(root.clone())).unwrap();
        let before = sys(&a);
        hub.name_role(&a, "fix shop tax calculation");
        assert_eq!(*lock(&a.purpose), "fix shop tax calculation");
        assert_eq!(sys(&a), before, "naming must not change the system prompt");
        // after a restart it is still a label only
        let hub2 = Hub::new(crate::config::load(), Some("n2".into()), Box::new(|_, _| {}), false);
        hub2.restore(&hubs_dir().join("n1.json"));
        let a2 = hub2.get("a").unwrap();
        assert_eq!(*lock(&a2.purpose), "fix shop tax calculation");
        assert!(!sys(&a2).contains("Your role"));
        // a role the user sets does go in
        hub2.set_role(&a2, "tests");
        assert!(sys(&a2).contains("Your role in this workspace: tests."));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn helper_results_reach_the_waiting_session_once() {
        let _env = lock(&ENV);
        let root = std::env::temp_dir().join(format!("qh-owed-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let hub = Hub::new(crate::config::load(), Some("o1".into()), Box::new(|_, _| {}), false);
        let main = hub.add("main", None, "", "", None, false, Some(root.clone())).unwrap();
        hub.add("worker", None, "do x", "main", None, false, Some(root.clone())).unwrap();
        hub.add("peer", None, "", "", None, false, Some(root.clone())).unwrap();
        // work from a peer is reported back; the user, reports and main's own worker are not
        let batch = [("peer".to_string(), false), ("user".to_string(), false), ("worker".to_string(), false),
                     ("peer".to_string(), true), ("peer".to_string(), false)];
        assert_eq!(hub.owed_for("main", &batch), vec!["peer".to_string()]);
        assert_eq!(hub.owed_for("worker", &[("main".to_string(), false)]), vec!["main".to_string()]);
        // mid-turn: reports and the waiting session's follow-ups join the turn; the rest wait
        let msg = |sender: &str, report: bool, reply: Option<Sender<String>>| Msg { sender: sender.into(), text: "t".into(), hops: 1, reply, report };
        {
            let mut c = lock(&main.ctl);
            c.owed = vec!["peer".into()];
            c.inbox.push_back(msg("worker", true, None));
            c.inbox.push_back(msg("user", false, None));
            c.inbox.push_back(msg("peer", false, None));
            c.inbox.push_back(msg("peer", false, Some(channel().0)));
            c.inbox.push_back(msg("other", false, None));
        }
        assert_eq!(hub.take_followups(&main), vec!["[from worker] t".to_string(), "[from peer] t".to_string()]);
        let left: Vec<String> = lock(&main.ctl).inbox.iter().map(|m| m.sender.clone()).collect();
        assert_eq!(left, ["user", "peer", "other"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn resume_keeps_workers_as_workers() {
        let _env = lock(&ENV);
        let root = std::env::temp_dir().join(format!("qh-resume-{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let has_spawn = |m: &Member| lock(&m.set).tools.iter().any(|t| t["function"]["name"] == "spawn");
        let hub = Hub::new(crate::config::load(), Some("r1".into()), Box::new(|_, _| {}), false);
        let main = hub.add("main", None, "", "", None, false, Some(root.clone())).unwrap();
        let w = hub.add("worker", None, "do x", "main", None, false, Some(root.join("sub").clone())).unwrap();
        assert!(has_spawn(&main) && !has_spawn(&w));
        hub.save();
        let again = Hub::new(crate::config::load(), Some("r2".into()), Box::new(|_, _| {}), false);
        again.restore(&root.join("state/hubs/r1.json"));
        let w2 = again.get("worker").unwrap();
        assert!(!has_spawn(&w2), "a resumed worker must not get spawn back");
        assert_eq!(w2.spawner, "main");
    }

    #[test]
    fn work_requests_name_sessions_questions_dont() {
        assert!(is_work("build a rust web app with axum and tests"));
        assert!(!is_work("who are the current attendees in this call"));
        assert!(!is_work("hi there"));
    }

    /// A tab's foreground command must end with the tab: its whole process group is killed, so a
    /// child cannot go on writing files after the close.
    #[cfg(unix)]
    #[test]
    fn a_closed_tab_stops_its_foreground_command_and_its_children() {
        let _env = lock(&ENV);
        let root = std::env::temp_dir().join(format!("qh-stop-fg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let mut cfg = crate::config::load();
        cfg.sandbox = false; // run_timeout's stop path, without the OS sandbox in the way
        let hub = Hub::new(cfg, Some("stop-fg".into()), Box::new(|_, _| {}), false);
        let beta = hub.add("beta", None, "", "", None, false, Some(root.clone())).unwrap();
        let sb = hub.sandbox_ctx(&beta);
        let cfg = hub.cfg.clone();
        let marker = root.join("child-survived");
        let dir = root.clone();
        let (tx, rx) = channel();
        let run = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let mut cwd = dir;
            let out = crate::tools::call("bash", &json!({"cmd": "(sleep 2; : > child-survived) & sleep 8"}),
                                         &cfg, &mut cwd, &crate::tier::Limits::for_ctx(32768), &sb);
            let _ = tx.send((out, started.elapsed()));
        });
        std::thread::sleep(Duration::from_millis(400));
        hub.close("beta");
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok((out, took)) => {
                assert!(took < Duration::from_secs(2), "the command ended, but not promptly: {took:?}\n{out}");
                std::thread::sleep(Duration::from_millis(2200));
                assert!(!marker.exists(), "a child of the closed tab's command survived and wrote the marker\n{out}");
            }
            Err(_) => {
                run.join().expect("the command thread panicked");
                let (out, took) = rx.recv_timeout(Duration::from_secs(30)).expect("the command never returned");
                std::thread::sleep(Duration::from_millis(2200));
                panic!("the command kept running after its tab closed: it returned after {took:?}; \
marker exists: {}; output: {out}", marker.exists());
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Escape stops the model call and, with the same flag, a running foreground command.
    #[cfg(unix)]
    #[test]
    fn esc_stops_a_running_foreground_command() {
        let _env = lock(&ENV);
        let root = std::env::temp_dir().join(format!("qh-stop-esc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let mut cfg = crate::config::load();
        cfg.sandbox = false;
        let hub = Hub::new(cfg, Some("stop-esc".into()), Box::new(|_, _| {}), false);
        let beta = hub.add("beta", None, "", "", None, false, Some(root.clone())).unwrap();
        let sb = hub.sandbox_ctx(&beta);
        let cfg = hub.cfg.clone();
        let marker = root.join("esc-child");
        let dir = root.clone();
        let (tx, rx) = channel();
        let run = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let mut cwd = dir;
            let out = crate::tools::call("bash", &json!({"cmd": "(sleep 2; : > esc-child) & sleep 8"}),
                                         &cfg, &mut cwd, &crate::tier::Limits::for_ctx(32768), &sb);
            let _ = tx.send((out, started.elapsed()));
        });
        std::thread::sleep(Duration::from_millis(400));
        assert!(!beta.cancel.load(Relaxed), "the flag should be clear before Esc");
        hub.interrupt("beta");
        assert!(beta.cancel.load(Relaxed), "Esc sets the stop flag");
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok((out, took)) => {
                assert!(took < Duration::from_secs(2), "Esc did not stop the command promptly: {took:?}\n{out}");
                std::thread::sleep(Duration::from_millis(2200));
                assert!(!marker.exists(), "a child of the interrupted command survived and wrote the marker\n{out}");
            }
            Err(_) => {
                run.join().expect("the command thread panicked");
                let (out, took) = rx.recv_timeout(Duration::from_secs(30)).expect("the command never returned");
                std::thread::sleep(Duration::from_millis(2200));
                panic!("Esc did not stop the foreground command: it returned after {took:?}; \
marker exists: {}; output: {out}", marker.exists());
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Closing the tab an ask is waiting on must fail that ask right away, not when the target's
    /// running command happens to end (or the 180 s idle timeout).
    #[test]
    fn an_ask_to_a_closed_tab_returns_an_error_within_two_seconds() {
        let _env = lock(&ENV);
        let root = std::env::temp_dir().join(format!("qh-stop-ask-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let hub = Hub::new(crate::config::load(), Some("stop-ask".into()), Box::new(|_, _| {}), false);
        let main = hub.add("main", None, "", "", None, false, Some(root.clone())).unwrap();
        let beta = hub.add("beta", None, "", "", None, false, Some(root.clone())).unwrap();
        // beta is busy: the ask queues and no model turn starts (this test has no model)
        lock(&beta.ctl).running = true;
        let (tx, rx) = channel();
        let (h, me) = (hub.clone(), main.clone());
        let waiting = std::thread::spawn(move || {
            let started = std::time::Instant::now();
            let out = h.tool(&me, "ask", &json!({"to": "beta", "question": "what is 2+2?"}));
            let _ = tx.send((out, started.elapsed()));
        });
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while lock(&beta.ctl).inbox.is_empty() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!lock(&beta.ctl).inbox.is_empty(), "the ask never reached beta");
        let closed = std::time::Instant::now();
        hub.close("beta");
        match rx.recv_timeout(Duration::from_secs(2)) {
            Ok((out, took)) => {
                assert!(closed.elapsed() < Duration::from_secs(2), "the ask returned late: {:?} after the close", closed.elapsed());
                assert!(out.starts_with("error: beta stopped without answering"), "expected a clear error, got: {out}");
                assert!(took < Duration::from_secs(2), "the ask took {took:?}");
            }
            Err(_) => {
                hub.interrupt("main"); // let the old loop go, so the test can report its real result
                waiting.join().expect("the ask thread panicked");
                let (out, took) = rx.recv_timeout(Duration::from_secs(10)).expect("the ask never returned");
                panic!("the ask kept waiting after beta closed (only returned after {took:?}): {out}");
            }
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// hub.rs `next()` clears the stop flag before a turn starts, so a stale Esc/close cannot kill
    /// the next command.
    #[test]
    fn the_next_turn_clears_a_stale_stop_flag() {
        let _env = lock(&ENV);
        let root = std::env::temp_dir().join(format!("qh-stop-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let mut cfg = crate::config::load();
        (cfg.host, cfg.model) = ("http://127.0.0.1:9".into(), "nothing-here".into()); // nobody listens
        let hub = Hub::new(cfg, Some("stop-stale".into()), Box::new(|_, _| {}), false);
        let a = hub.add("a", None, "", "", None, false, Some(root.clone())).unwrap();
        a.cancel.store(true, Relaxed);
        lock(&a.ctl).inbox.push_back(Msg { sender: "user".into(), text: "hi".into(), hops: 0, reply: None, report: false });
        hub.next(&a);
        assert!(!a.cancel.load(Relaxed), "a stale stop flag must be cleared before the next turn's command runs");
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while a.status() != "idle" && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(a.status(), "idle", "the test turn did not finish");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fifo_serves_in_order() {
        let f = Arc::new(Fifo::default());
        let order = Arc::new(Mutex::new(vec![]));
        let g = f.acquire(|| {});
        let hs: Vec<_> = (0..4).map(|i| {
            let (f, o) = (f.clone(), order.clone());
            std::thread::sleep(Duration::from_millis(20));
            std::thread::spawn(move || { let _g = f.acquire(|| {}); o.lock().unwrap().push(i); })
        }).collect();
        std::thread::sleep(Duration::from_millis(50));
        drop(g);
        for h in hs { h.join().unwrap(); }
        assert_eq!(*order.lock().unwrap(), vec![0, 1, 2, 3]);
    }

    #[test]
    fn fork_while_idle_pushes_one_msg_and_while_running_queues_pending() {
        let _env = lock(&ENV);
        let root = std::env::temp_dir().join(format!("qh-btw-fork-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let hub = Hub::new(crate::config::load_defaults(), Some("btw-fork".into()), Box::new(|_, _| {}), false);
        let m = hub.add("main", None, "", "", None, false, Some(root.clone())).unwrap();
        let before = lock(&m.msgs).len();
        let msg1 = json!({"role": "user", "content": "[side chat, for context only — no reply needed]\nQ: hi\nA: yo", "btw": {"title": "btw: test · 1 question"}});
        assert!(hub.push_context(&m, msg1.clone()));
        assert_eq!(lock(&m.msgs).len(), before + 1);
        assert_eq!(lock(&m.msgs).last().unwrap(), &msg1);
        assert!(!lock(&m.ctl).running);
        assert!(lock(&m.ctl).inbox.is_empty());
        assert!(lock(&m.ctl).pending.is_empty());
        assert_eq!(session::load(&lock(&m.session)).last().unwrap(), &msg1);
        // while running: queues on pending without mutating msgs, then drains via take_pending
        lock(&m.ctl).running = true;
        let msg2 = json!({"role": "user", "content": "[side chat, for context only — no reply needed]\nQ: two\nA: ok", "btw": {"title": "btw: test2 · 1 question"}});
        assert!(!hub.push_context(&m, msg2.clone()));
        assert_eq!(lock(&m.msgs).len(), before + 1);
        assert_eq!(lock(&m.ctl).pending, vec![msg2.clone()]);
        assert_eq!(hub.take_pending(&m), vec![msg2]);
        assert!(lock(&m.ctl).pending.is_empty());
        // still pending at turn end: drained without starting a turn
        let msg3 = json!({"role": "user", "content": "[side chat, for context only — no reply needed]\nQ: three\nA: fine", "btw": {"title": "btw: test3 · 1 question"}});
        assert!(!hub.push_context(&m, msg3.clone()));
        {
            let mut c = lock(&m.ctl);
            drain_pending_locked(&m, &mut c);
            c.running = false;
        }
        assert_eq!(lock(&m.msgs).len(), before + 2);
        assert_eq!(lock(&m.msgs).last().unwrap(), &msg3);
        assert!(lock(&m.ctl).pending.is_empty());
        assert!(lock(&m.ctl).inbox.is_empty());
        assert_eq!(session::load(&lock(&m.session)).last().unwrap(), &msg3);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fork_creates_independent_tab_inherits_settings_and_repairs_mid_tool_cut() {
        let _env = lock(&ENV);
        let root = std::env::temp_dir().join(format!("qh-hub-fork-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::env::set_var("QH_STATE_DIR", root.join("state"));
        let added = Arc::new(Mutex::new(Vec::<String>::new()));
        let added_cb = added.clone();
        let hub = Hub::new(crate::config::load_defaults(), Some("fork-test".into()), Box::new(move |n, e| {
            if matches!(e, Event::Added) { lock(&added_cb).push(n.to_string()); }
        }), false);
        let main = hub.add("main", Some("all"), "", "", None, true, Some(root.clone())).unwrap();
        {
            let mut s = lock(&main.set);
            s.provider = "openai".into();
            s.model = "gpt-5".into();
            s.effort = "high".into();
            s.allow.push("bash:cargo *".into());
        }
        let a = root.join("a.txt");
        let b = root.join("b.txt");
        std::fs::write(&a, "a0").unwrap();
        std::fs::write(&b, "b0").unwrap();
        main.push(json!({"role": "user", "content": "edit a"}));
        lock(&main.turn).ckpt.snapshot("write_file", &json!({"path": a.to_string_lossy()}), &root, 0, "edit a");
        std::fs::write(&a, "a1").unwrap();
        main.push(json!({"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "write_file", "arguments": {}}}]}));
        main.push(json!({"role": "tool", "tool_name": "write_file", "content": "ok"}));
        main.push(json!({"role": "assistant", "content": "done a"}));
        main.push(json!({"role": "user", "content": "edit b"}));
        lock(&main.turn).ckpt.snapshot("write_file", &json!({"path": b.to_string_lossy()}), &root, 1, "edit b");
        std::fs::write(&b, "b1").unwrap();
        main.push(json!({"role": "assistant", "content": "", "tool_calls": [{"function": {"name": "write_file", "arguments": {}}}]}));
        main.push(json!({"role": "tool", "tool_name": "write_file", "content": "ok"}));
        main.push(json!({"role": "assistant", "content": "done b"}));
        session::save(&lock(&main.session), &lock(&main.msgs));
        let main_len = lock(&main.msgs).len();
        let main_path = lock(&main.session).clone();

        // cut right after turn 0's assistant reply (index 4): keeps turn 0 checkpoint, omits turn 1
        let f1 = hub.fork("main", "alt", Some(4)).unwrap();
        let f1_path = lock(&f1.session).clone();
        assert_ne!(f1_path, main_path);
        assert_eq!(lock(&f1.msgs).len(), 5);
        assert_eq!(session::load(&f1_path).len(), 5);
        assert!(lock(&f1.msgs)[0]["content"].as_str().unwrap().contains("session 'alt'"));
        {
            let s = lock(&f1.set);
            assert_eq!((s.provider.as_str(), s.model.as_str(), s.profile.as_str(), s.think, s.effort.as_str()),
                       ("openai", "gpt-5", "all", true, "high"));
            assert!(s.allow.contains(&"bash:cargo *".to_string()));
        }
        assert_eq!(lock(&f1.turn).ckpt.turns().iter().map(|t| t.0).collect::<Vec<_>>(), vec![0]);

        // cut mid-tool on index 2 (assistant with tool_calls, before tool result): repaired
        let f2 = hub.fork("main", "mid", Some(2)).unwrap();
        let f2_msgs = lock(&f2.msgs);
        assert_eq!(f2_msgs.len(), 4);
        assert_eq!(role(&f2_msgs[3]), "tool");
        assert_eq!(f2_msgs[3]["tool_name"], "write_file");
        drop(f2_msgs);

        // mutating fork does not affect original msgs or transcript
        f1.push(json!({"role": "user", "content": "diverge"}));
        assert_eq!(lock(&main.msgs).len(), main_len);
        assert_eq!(session::load(&main_path).len(), main_len);
        assert_eq!(lock(&main.turn).ckpt.turns().iter().map(|t| t.0).collect::<Vec<_>>(), vec![0, 1]);
        assert!(lock(&added).contains(&"alt".to_string()));
        assert!(hub.fork("main", "alt", None).is_err());
        assert!(hub.fork("main", "bad", Some(99)).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_cd_from_home_makes_that_folder_the_project_once() {
        let _env = lock(&ENV);
        let base = std::env::temp_dir().join(format!("qh-adopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (site, sub, proj) = (base.join("site"), base.join("site/css"), base.join("proj"));
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&proj).unwrap();
        std::env::set_var("QH_STATE_DIR", base.join("state"));
        let hub = Hub::new(crate::config::load_defaults(), Some("ad2".into()), Box::new(|_, _| {}), false);

        let m = hub.add("main", None, "", "", None, false, Some(crate::config::home())).unwrap();
        assert!(hub.adopt_cwd(&m).is_none(), "home itself never becomes the project");
        *lock(&m.cwd) = site.clone();
        let got = hub.adopt_cwd(&m).expect("the folder it moved into is taken");
        assert_eq!(m.extra_dirs(), vec![got.clone()]);
        *lock(&m.cwd) = sub.clone();
        assert!(hub.adopt_cwd(&m).is_none(), "a folder inside it is already covered");

        // a session started in a real project keeps it
        let p = hub.add("p", None, "", "", None, false, Some(proj.clone())).unwrap();
        *lock(&p.cwd) = site.clone();
        assert!(hub.adopt_cwd(&p).is_none());
        assert!(p.extra_dirs().is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn add_dir_and_remove_dir_persist_and_update_sandbox_and_prompt() {
        let _env = lock(&ENV);
        let base = std::env::temp_dir().join(format!("qh-add-dir-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (root, extra1, extra2) = (base.join("proj"), base.join("extra1"), base.join("extra2"));
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&extra1).unwrap();
        std::fs::create_dir_all(&extra2).unwrap();
        std::env::set_var("QH_STATE_DIR", base.join("state"));
        let sys = |m: &Member| lock(&m.msgs)[0]["content"].as_str().unwrap_or("").to_string();

        let hub = Hub::new(crate::config::load_defaults(), Some("ad1".into()), Box::new(|_, _| {}), false);
        let m = hub.add("main", None, "", "", None, false, Some(root.clone())).unwrap();
        assert!(m.sandbox_now().extra_dirs.is_empty());
        assert!(!sys(&m).contains(EXTRA_DIRS_PREFIX));

        assert!(hub.add_dir(&m, &crate::config::home()).is_err(), "home must be refused");
        let added1 = hub.add_dir(&m, &extra1).unwrap();
        let added2 = hub.add_dir(&m, &extra2).unwrap();
        assert_eq!(m.sandbox_now().extra_dirs, vec![added1.clone(), added2.clone()]);
        assert!(crate::sandbox::describe(&m.sandbox_now(), &hub.cfg).contains(&added1.display().to_string()));
        assert!(sys(&m).contains(&format!("{EXTRA_DIRS_PREFIX}{}, {}", added1.display(), added2.display())));

        // role change and reset keep the added folders in the system prompt
        hub.set_role(&m, "backend");
        assert!(sys(&m).contains(&added1.display().to_string()));
        hub.reset(&m, None);
        assert!(sys(&m).contains(&added1.display().to_string()));

        // save and restore into a new hub preserves extra_dirs, sandbox_now(), and system prompt
        let hub2 = Hub::new(crate::config::load_defaults(), Some("ad2".into()), Box::new(|_, _| {}), false);
        hub2.restore(&hubs_dir().join("ad1.json"));
        let m2 = hub2.get("main").unwrap();
        assert_eq!(m2.sandbox_now().extra_dirs, vec![added1.clone(), added2.clone()]);
        assert!(sys(&m2).contains(&added1.display().to_string()));

        // remove_dir removes entries, drops the prompt line when empty, and rejects unknown folders
        assert!(hub2.remove_dir(&m2, &base.join("unknown")).is_err());
        assert_eq!(hub2.remove_dir(&m2, &extra1).unwrap(), added1);
        assert_eq!(m2.sandbox_now().extra_dirs, vec![added2.clone()]);
        assert!(sys(&m2).contains(&format!("{EXTRA_DIRS_PREFIX}{}", added2.display())));
        assert_eq!(hub2.remove_dir(&m2, &extra2).unwrap(), added2);
        assert!(m2.sandbox_now().extra_dirs.is_empty());
        assert!(!sys(&m2).contains(EXTRA_DIRS_PREFIX));

        let _ = std::fs::remove_dir_all(&base);
    }

    struct EnvGuard {
        root: PathBuf,
        prev_state: Option<std::ffi::OsString>,
        prev_cfg: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!("qh-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(&root).unwrap();
            let prev_state = std::env::var_os("QH_STATE_DIR");
            let prev_cfg = std::env::var_os("QH_CONFIG");
            std::env::set_var("QH_STATE_DIR", root.join("state"));
            std::env::set_var("QH_CONFIG", root.join("cfg/config.toml"));
            Self { root, prev_state, prev_cfg }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.prev_state {
                Some(v) => std::env::set_var("QH_STATE_DIR", v),
                None => std::env::remove_var("QH_STATE_DIR"),
            }
            match &self.prev_cfg {
                Some(v) => std::env::set_var("QH_CONFIG", v),
                None => std::env::remove_var("QH_CONFIG"),
            }
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn apply_agent_restricts_tools_sets_model_prompt_warns_and_survives_restore() {
        let _env = lock(&ENV);
        let g = EnvGuard::new("agent-apply");
        let proj = g.root.join("proj");
        std::fs::create_dir_all(proj.join(".qh/agents")).unwrap();
        std::fs::write(
            proj.join(".qh/agents/reviewer.md"),
            "---\nname: reviewer\ndescription: Check diffs\nmodel: openai:gpt-5\ntools: read_file, grep, no_such_tool\n---\nReview strictly.\n",
        ).unwrap();
        let cfg = crate::config::load_defaults();
        crate::providers::init(&cfg);
        let notices = Arc::new(Mutex::new(vec![]));
        let seen = notices.clone();
        let hub = Hub::new(cfg.clone(), Some("ag1".into()), Box::new(move |_, ev| {
            if let Event::Notice(n) = ev {
                lock(&seen).push(n);
            }
        }), false);
        let m = hub.add("main", None, "", "", None, false, Some(proj.clone())).unwrap();
        let ag = crate::agents::get(&proj, "reviewer").unwrap();
        let warn = hub.apply_agent(&m, &ag);
        assert!(warn.as_deref().is_some_and(|w| w.contains("no_such_tool")), "{warn:?}");
        assert!(lock(&notices).iter().any(|n| n.contains("no_such_tool")));
        let tool_names = |m: &Member| -> Vec<String> {
            lock(&m.set).tools.iter().filter_map(|t| t["function"]["name"].as_str().map(String::from)).collect()
        };
        assert_eq!(tool_names(&m), vec!["read_file", "grep"]);
        {
            let s = lock(&m.set);
            assert_eq!((s.provider.as_str(), s.model.as_str(), s.agent.as_deref()), ("openai", "gpt-5", Some("reviewer")));
        }
        assert!(lock(&m.msgs)[0]["content"].as_str().unwrap_or("").contains("Review strictly."));

        // survives save/restore
        hub.save();
        let hub2 = Hub::new(cfg.clone(), Some("ag2".into()), Box::new(|_, _| {}), false);
        hub2.restore(&hubs_dir().join("ag1.json"));
        let m2 = hub2.get("main").unwrap();
        assert_eq!(tool_names(&m2), vec!["read_file", "grep"]);
        {
            let s = lock(&m2.set);
            assert_eq!((s.provider.as_str(), s.model.as_str(), s.agent.as_deref()), ("openai", "gpt-5", Some("reviewer")));
        }
        assert!(lock(&m2.msgs)[0]["content"].as_str().unwrap_or("").contains("Review strictly."));

        // profile name in tools selects that built-in profile without warnings
        let prof_agent = crate::agents::Agent {
            name: "web".into(), description: String::new(), model: None,
            tools: Some(vec!["general".into()]), prompt: "Web helper.".into(), path: proj.join("web.md"),
        };
        let m3 = hub2.add("web", None, "", "", None, false, Some(proj.clone())).unwrap();
        assert!(hub2.apply_agent(&m3, &prof_agent).is_none());
        assert_eq!(lock(&m3.set).profile, "general");
        let names3 = tool_names(&m3);
        assert!(names3.contains(&"web_fetch".to_string()) && !names3.contains(&"write_file".to_string()), "{names3:?}");
    }

    #[test]
    fn spawn_with_agent_applies_agent_and_rejects_unknown() {
        let _env = lock(&ENV);
        let g = EnvGuard::new("agent-spawn");
        let proj = g.root.join("proj");
        std::fs::create_dir_all(proj.join(".qh/agents")).unwrap();
        std::fs::write(
            proj.join(".qh/agents/reviewer.md"),
            "---\nmodel: anthropic:claude-sonnet-4-5\ntools: read_file, grep\n---\nAudit diffs.\n",
        ).unwrap();
        std::fs::write(
            proj.join(".qh/agents/inherit.md"),
            "---\ntools: read_file\n---\nInherit parent model.\n",
        ).unwrap();
        let cfg = crate::config::load_defaults();
        crate::providers::init(&cfg);
        let hub = Hub::new(cfg, Some("sp1".into()), Box::new(|_, _| {}), false);
        hub.paused.store(true, Relaxed); // keep spawned turns held so no model HTTP runs
        let main = hub.add("main", None, "", "", None, false, Some(proj.clone())).unwrap();
        {
            let mut s = lock(&main.set);
            (s.provider, s.model) = ("openai".into(), "gpt-5".into());
        }

        let err = hub.tool(&main, "spawn", &json!({"name": "bad", "task": "check", "agent": "missing"}));
        assert!(err.starts_with("error: no agent missing") && err.contains("reviewer"), "{err}");
        assert!(hub.get("bad").is_none());

        let ok = hub.tool(&main, "spawn", &json!({"name": "rev", "task": "check diff", "agent": "reviewer"}));
        assert!(ok.starts_with("spawned rev"), "{ok}");
        let rev = hub.get("rev").unwrap();
        let names: Vec<String> = lock(&rev.set).tools.iter().filter_map(|t| t["function"]["name"].as_str().map(String::from)).collect();
        assert_eq!(names, vec!["read_file", "grep"]);
        {
            let s = lock(&rev.set);
            assert_eq!((s.provider.as_str(), s.model.as_str(), s.agent.as_deref()), ("anthropic", "claude-sonnet-4-5", Some("reviewer")));
        }
        assert!(lock(&rev.msgs)[0]["content"].as_str().unwrap_or("").contains("Audit diffs."));

        // agent with no model inherits parent's model
        let ok2 = hub.tool(&main, "spawn", &json!({"name": "inh", "task": "read", "agent": "inherit"}));
        assert!(ok2.starts_with("spawned inh"), "{ok2}");
        let inh = hub.get("inh").unwrap();
        {
            let s = lock(&inh.set);
            assert_eq!((s.provider.as_str(), s.model.as_str(), s.agent.as_deref()), ("openai", "gpt-5", Some("inherit")));
        }
    }

    #[test]
    fn project_models_persist_per_project_inherit_in_subdirs_and_parse_cfg() {
        let _env = lock(&ENV);
        let g = EnvGuard::new("proj-models");
        let (a, a_sub, b, c) = (g.root.join("proj-a"), g.root.join("proj-a/src/sub"), g.root.join("proj-b"), g.root.join("proj-c"));
        std::fs::create_dir_all(a.join(".git")).unwrap();
        std::fs::create_dir_all(&a_sub).unwrap();
        std::fs::create_dir_all(b.join(".git")).unwrap();
        std::fs::create_dir_all(c.join(".git")).unwrap();
        let cfg = crate::config::load_defaults();
        crate::providers::init(&cfg);

        set_project_model(&a, "openai", "gpt-5");
        set_project_model(&b, "anthropic", "claude-sonnet-4-5");
        assert_eq!(project_model(&a), Some(("openai".into(), "gpt-5".into())));
        assert_eq!(project_model(&a_sub), Some(("openai".into(), "gpt-5".into())));
        assert_eq!(project_model(&b), Some(("anthropic".into(), "claude-sonnet-4-5".into())));
        assert_eq!(project_model(&c), None);

        let hub_a = Hub::new(cfg.clone(), Some("pa".into()), Box::new(|_, _| {}), false);
        let ma = hub_a.add("main", None, "", "", None, false, Some(a_sub.clone())).unwrap();
        {
            let s = lock(&ma.set);
            assert_eq!((s.provider.as_str(), s.model.as_str()), ("openai", "gpt-5"));
        }

        let hub_b = Hub::new(cfg.clone(), Some("pb".into()), Box::new(|_, _| {}), false);
        let mb = hub_b.add("main", None, "", "", None, false, Some(b.clone())).unwrap();
        {
            let s = lock(&mb.set);
            assert_eq!((s.provider.as_str(), s.model.as_str()), ("anthropic", "claude-sonnet-4-5"));
        }

        // global default applies to projects without their own entry, without overriding project A
        hub_b.set_default_model("groq", "llama-3.3-70b-versatile");
        assert_eq!(hub_b.default_model_for(&c), ("groq".into(), "llama-3.3-70b-versatile".into()));
        assert_eq!(hub_b.default_model_for(&a), ("openai".into(), "gpt-5".into()));

        // isolated QH_STATE_DIR does not fall back to previous state or state_base
        std::env::set_var("QH_STATE_DIR", g.root.join("isolated-state"));
        assert_eq!(project_model(&a), None);

        // cfg.model with provider prefix parses cleanly
        let mut cfg_cloud = cfg.clone();
        cfg_cloud.model = "openai:gpt-5".into();
        assert_eq!(cfg_model(&cfg_cloud), ("openai".into(), "gpt-5".into()));
        assert_eq!(resolve_default_model(&cfg_cloud, &a), ("openai".into(), "gpt-5".into()));
        let hub_c = Hub::new(cfg_cloud, Some("pc".into()), Box::new(|_, _| {}), false);
        assert_eq!(hub_c.default_model_for(&a), ("openai".into(), "gpt-5".into()));

        // cfg.default_provider respected when cfg.model has no prefix
        let mut cfg_dp = cfg;
        cfg_dp.default_provider = "anthropic".into();
        cfg_dp.model = "claude-sonnet-4-5".into();
        assert_eq!(cfg_model(&cfg_dp), ("anthropic".into(), "claude-sonnet-4-5".into()));
    }
}
