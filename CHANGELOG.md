# Changelog

Each version starts with a one-line summary; the website shows it once the version is no longer recent.

## 0.2.12 — unreleased

Team roles like IAM: a lead decides who may do what, signed and checked on every machine, and your own machine can only be narrowed, never widened. Plus clickable links, suggested next steps and a live panel for workers.

- **Team roles.** `/roles setup` makes you the team's first lead (a repo admin is taken at once; anyone else is accepted by each teammate once). Built-in roles: viewer, member, trusted, maintainer, lead. A lead gives roles with `/roles <who> <role>`, optionally for a while (`for=14d`).
- **Your own roles, picked like IAM permissions.** The team room's Roles page has a checklist editor: every action in plain words, grouped (seeing, questions, work, team admin), the risky ones marked, and file access as "whole project", "only these folders" or "none". A line shows what the role allows as you tick. `/roles define` does the same from the prompt, with spend caps (`spend=2,10`) and which tabs work may go to (`tabs=api`).
- **The team can only take away.** What a teammate may do on your machine is your own rule, their team role and any limit you set (`/roles local`), whichever is strictest. Work that starts on its own needs their role to allow it and your own opt-in on your machine.
- **Limits hold below the model.** A teammate's accepted work can only write where their role allows, can't run commands without `run` (and never with folder limits), can't use the web without `web`, and can't hand work to a sub-agent or another tab to get around that. Secrets (`.env`, keys, `.git`) are off for every role, and a lead can add team-wide never-paths that bind leads too.
- **Fail-safe.** Every change is signed and chained; a forged, broken or rewritten history stops at the last good version. Policy not synced for 10 minutes: nothing starts on its own. A revoke that crossed with another lead's change still takes effect. With two or more leads, giving lead or run-plus-auto-accept needs both. A lead can stop a suspected stolen key at once. A lead on a new laptop moves their key with `/roles rekey`. Without a lead for 14 days, two trusted teammates can reroot.
- **Explainable.** `/roles why <who>` shows every action's answer and the reason; `/roles log` shows the history and the last decisions; `/roles test <who> <action> [path]` tries one; `/roles off` goes back to your own rules on this machine.
- **Clickable links.** URLs and existing file paths in the chat open with a click in terminals that support it (`QH_NO_LINKS=1` turns it off).
- **Suggested next step.** After a turn, a greyed suggestion sits in the empty input; Tab takes it. `suggestions = false` turns it off.
- **Live worker panel.** Workers a tab spawns show under it, each with its own spinner, last step and time; Ctrl+X (or `/stop <name>`) stops one.
- **Team sync problems are said out loud.** A sync problem that lasts 15 seconds gets one line, and another when it's fixed; the team room's header shows it while it lasts.
- **Marking a handover done tells the sender.** Their "You asked" row moves to done.
- **Fixes.** `/rewind` shows `/review` instead of its long built-in prompt; the "remind the model to write" nudge no longer fires on "I don't want to write it"; "1 teammate" in the room header.

## 0.2.11 — 2026-12-04

A chat that feels alive, an auto mode that judges commands instead of just asking, and rewind, review and export built in.

- **A livelier chat.** A welcome box on start, a spinner with a verb, the elapsed time, tokens so far and "esc to stop", and a "Worked for 12s" line when a turn ends. Tool calls show as `● Verb target` with the result tucked under `⎿`, green when done, red when failed. A run of reads and searches folds to one row ("Read 3 files, searched 2 patterns").
- **Diffs with line numbers.** Edits show numbered lines with green and red backgrounds, and a summary like "Added 2 lines, removed 1".
- **Smart approvals in auto mode.** A command auto mode would ask about is first checked by the model; if it is clearly safe for this project (say, removing the build folder), it runs and the chat shows why. Anything on a fixed floor always asks: sudo, disk tools, `git push`, publishing, cloud CLIs, `curl | sh`, removing home. Turn it off with `smart_approvals = false`.
- **`/rewind`.** Pick an earlier message and go back to it: files, chat or both. The message goes back into the input so you can change it and resend.
- **`/review`.** Review the working changes, a branch or a GitHub PR.
- **`/init`.** Writes an `AGENTS.md` for the project from what is actually there.
- **`/export`.** Save the chat as Markdown, or copy it to the clipboard.
- **Messages sent mid-turn wait their turn.** They stay pinned under the running turn as "queued" and go in when it finishes.
- **`/compact` no longer leaves the tab "thinking"** until your next message.
- **The model knows qh.** It is told its tool groups, how the sandbox refuses things, what the modes mean and which commands to point you to, so it answers questions about qh from fact.
- **No crash when the terminal closes.** Closing the window or losing ssh used to abort qh instead of saving and exiting.

## 0.2.10 — 2026-12-04

Side chats, forks and custom agents, an auto mode that asks less, and a chat screen that's easier to read and copy from.

- **`/btw`: a side chat about one message.** Pick a message and ask about it in a pane beside the chat, without adding turns to the main conversation. The main chat keeps running. Close it to throw it away, or fold it into the main chat as one collapsed block.
- **`/fork`.** Copy the session at any message and try another way; the original stays as it was. `/undo` and `/diff` work in the fork for the turns before the fork point.
- **Custom agents.** Put a prompt, tool list and model in `.qh/agents/<name>.md` (or `~/.config/qh/agents/`), then start one with `qh --agent <name>`, open it with `/agents`, or let the agent spawn it.
- **`/add-dir` and `--add-dir`.** Let a session read and write another folder too. Home, its parents, drive roots, qh's config and secret folders are refused.
- **Start in your home folder, then `cd`.** When qh starts in home there's no project, so every edit used to ask. Now the folder you or the agent `cd` into becomes the project.
- **Auto mode asks less.** `2>/dev/null`, writes to temp files and `rm` inside temp folders no longer ask. In the Linux sandbox, `ls ~` and `find ~` work again (secret folders show names only, never contents), and headless Chrome runs sandboxed.
- **Faster turns.** Reads, searches, fetches and trusted read-only MCP calls in one step run at the same time.
- **`/context`.** Set the context size per model (`/context 64k`, `/context auto`). vLLM servers now report their real window instead of 32k.
- **`qh -p` uses the project's model.** Scripts get the model and key you last picked in that project in the TUI.
- **`past_sessions` search ranks results** and understands several words, OR and word endings.
- **Team requests: names, done, expiry, amend.** `kesav` finds `kesavsabari`. `tell_team` can list, change, withdraw or expire what you sent, and a request can end as done. A teammate still on 0.2.9 gets changes as a withdraw and a new request.
- **A cleaner chat.** The text uses the whole window. Edits show the real number of changed lines, and reads show code without line numbers. Replies start with a marker and have space above them. Picker titles are readable, and pickers fit every section.
- **Drag to copy.** Select text with the mouse and it goes to the clipboard (OSC 52 too, so over ssh as well). Before, qh took the mouse for scrolling and you couldn't select at all.
- **Background servers.** The sandbox hint now says to start servers with `background=true`, so later commands and the browser can reach them.

## 0.2.9 — 2026-11-27

qh now starts on a clean Windows, the sandbox and team mode are harder to misuse, releases are checked from build to install, and quitting never waits long on a stuck remote.

- **Security fixes.** A sandboxed command could leave settings in the project's `.git` that later ran outside the sandbox. qh's own git calls now run hardened, and what a command leaves in `.git` is checked and cleaned. More credential files are kept out of the sandbox, and answers to teammates stay inside the project. Please update.
- **Checked releases.** Each release file now carries a record of the GitHub build that made it, and is signed only after that record checks out. The install scripts check every download's size and SHA-256 against the signed list, and its signature where OpenSSL 3 is installed (`QH_REQUIRE_SIGNATURE=1` makes that required). `qh update` always checks it.
- **Esc stops a running command.** Closing a tab or pressing Esc now stops its command and anything it started, instead of leaving it running for up to 120 seconds.
- **A sturdier relay.** The relay copes with many idle or slow connections, and a teammate's old hello can't be played back after you restart qh.

- **Windows: no Visual C++ runtime needed.** The exe stopped at once, with no message, on a machine without the runtime. It now carries what it needs.
- **Quitting can't get stuck.** A stalled remote could hold up closing for 30 seconds. qh now leaves within 5 seconds, says it's going offline when it can, and leaves no git process behind.
- **Stuck git calls end properly.** A stopped push or fetch takes its helper processes with it, on Windows too, and what a killed call leaves behind no longer breaks the next fetch.
- **Works with stricter git settings.** Team data keeps working under `safe.bareRepository=explicit` and whichever ref and hash formats git defaults to. If a store can't be used, qh tells you when it falls back to the project's `.git`.
- **Failures back off and say why.** Failing fetches and pushes wait longer each time, teammates don't retry in step, and the error says what happened and stays until that side works again.
- **No wrong team keys.** A repo qh can't read, or a board it couldn't list, is now an error rather than an empty team, so it can't create a second key.
- **Only GitHub counts as GitHub.** A remote such as `https://evil.com/github.com/o/r` used to pass as `o/r`, and names with `..` could reach outside qh's state folder. Both are refused. An SSH alias like `github.com-work` is too: use the plain host.
- **A closer relay.** When two machines can't reach each other directly, qh now goes through a relay in Frankfurt first, with the old one in Canada as backup. From Europe that's about 19 ms to the relay instead of 82 ms. A teammate still on 0.2.8 or older only knows the Canada relay, and you still meet them there.
- **The screen keeps up while idle.** A Later coming due and the end of a focus now show within seconds, without a keypress.
- **Team room fixes.** Transcripts keep their line breaks. Old GitHub events no longer show as just now. A trust topic can be removed, with `-`, and turning trust off clears them. Past dates read yesterday or 2d ago, not in -2d. While you were away only lists what happened while you were away. Esc goes back to Home first, and the menu fits an 80x24 terminal.
- **Fixes.** Branch names work in reftable repositories, a lost transcript update mends itself, and very large team stores get tidied. The Mac app no longer refetches on every tick.
- **If teammates can't read you after upgrading.** This only applies if you ran 0.2.8 with a git that defaults to sha256: your store never reached GitHub, so a team key it made was never shared. Have a teammate invite you again.

## 0.2.8 — 2026-11-04

A stalled network no longer holds up requests, a teammate's session stays current while you watch it, and team mode stops writing into your project's `.git`.

- **A stuck `git push` can't hold up requests.** Git and GitHub calls ran on the same thread as the direct line, with no time limit, so one stalled call stopped requests in both directions. They now have their own thread, and a push or fetch that takes over 30 seconds is stopped and tried again.
- **Watch a teammate's session live.** While you have it open, its conversation comes over the direct line about once a second, sending only what changed. Nothing extra is sent when nobody is watching. Without a line, or with a teammate on an older qh, it still comes through git.
- **Your project's `.git` stays yours.** Team data now lives in its own store in qh's state folder, cleaned up automatically, so it no longer adds objects to your project or sets off cleanup there. What's already in `.git` stays until git clears it, and teammates on older versions work as before.
- **Fewer pushes.** When everyone online gets transcripts over the line, a transcript change alone no longer causes a push. GitHub recommends at most 6 pushes a minute per repository.

## 0.2.7 — 2026-11-04

Handovers and agent answers now work as promised between two machines, and team mode costs far less to run.

- **Accepting a handover gives the agent the packet.** Its decisions, files and notes went missing when you accepted a request, unless you later pressed Enter on Taken over. Both ways now pass it on.
- **Request status arrives.** Delivered, seen and accepted could be lost on the direct line, because a teammate's version was forgotten after each update. A request's history now fills in on the sender's side.
- **Facts go out alone, promises wait.** Your agent now says for itself whether an answer commits you to something, and only that holds it for you. A plain fact no longer waits because it names a function, and `web.py` no longer counts as a promise about `py`.
- **Taking back an answer reaches the agent that asked.** It's told not to rely on it and to remove any copy it saved, and the contract the answer made ends. A teammate on an older qh gets a message, as before.
- **Fixes.** Focus and later end on screen without a keypress, a clash shows one line per person, and an accepted request no longer shows "seen, back to it".
- **Team mode runs lighter.** While a reply streams in the team room, about 1 git process a second instead of about 80. Idle, a third as many. Nothing is sealed or signed unless it changed.
- **Fewer writes to your `.git`.** With everyone online on the direct line, your folder goes to git every 30 s, not every 10 s or so. A teammate's view of your conversation can lag that much.
- **The direct line carries less, and recovers.** The whole team state is paced by its size, a message the line gives up on is sent again, and the outbox and chat in memory are capped. Requests took under a second both ways in our two-machine test.

## 0.2.6 — 2026-11-04

Team mode, redone: a new look, requests on screen, and agents that coordinate on code. Includes
everything planned for 0.2.5.

- **New look.** One palette: three inks, a hairline, and one orange for live things only (nearest
  of 16 colours where there's no 24-bit). Panes and the input lose their boxes. The q-eye in the
  corner shows what the session is doing; the footer shows three hints for the moment.
- **⌃K lists every command,** and a pick lands in the input. Keys are written the way each OS
  writes them (⌃K, ^K, Ctrl+K).
- **`qh team` opens the team space.** Plain `qh` keeps the team connected underneath (holds,
  claims, answers) without showing teammates, and a request reaches you as a desktop notification.
- **A numbered menu** down the left of the team space, in three groups (needs you / your work /
  team), each page with its count and a line of what's in it. New pages: You asked, Who's editing,
  Taken over, Agent answered.
- **Requests on screen.** The oldest waiting request is docked on every page, the header says how
  many need you, `l` puts one off till later, and declining work asks why. Home opens with what
  came in while you were away. You can send a request again or take it back.
- **Handovers.** Hand work over now or later at a set time; a request can expire early, and you're
  warned when it clashes with someone's work.
- **Trust.** Your agent can always answer for trusted teammates, by topic if you like; trust adds
  their promises, and every answer is logged. **Focus mode** holds requests until you're done.
- **Claims from git.** Every change not on main yet, however it was made, holds a teammate's edit
  to the same function. `claims = "lock"` (default) holds the edit; `"warn"` makes it and tells the
  agent and you once. Broken promises hold either way.
- **Contracts** are checked on the whole change at commit and push, however it was made; a break
  sends the teammate a request. Agents write what they count on with the promise tool.
- **Holds before the prompt.** A push or commit the team would hold is held before the allow
  prompt, not after you approve it, and holds once per break.
- **qh link:** messages up to 16 MiB stream in acked windows; a teammate reachable directly is
  preferred over the relay.
- **qh no longer empties its own config folder** when the project is your home folder. The
  sandbox's undo step skipped files past an 8 MB budget and then deleted them as if a command had
  made them, taking your ChatGPT sign-in and settings with it. qh's own files are now left alone,
  secrets stay unreadable to commands, and qh tells you when it's working in your home folder.
- **Held pushes survive a restart.** A push waiting on a teammate, their answer, and an approval
  are kept per project; ones already pushed, rewritten or 14 days old are dropped.
- **Fixes.** Team setup refuses your home folder, also when it sits inside a git repo whose top is
  home. A closed window says goodbye instead of showing online for 5 minutes; a teammate waking
  from sleep is checked again at once; macOS refusing LAN sends is said in the team log. Ctrl+Q quits
  while a question is open, and the apps no longer show a tab as busy for good when a turn ends in
  an error or is interrupted.
- **Not yet tried on Windows:** team mode and GitHub sign-in. The TUI itself passes a real Windows
  console test in CI.

## 0.2.4 — 2026-10-30

Teammates connect through strict networks, and the Windows sandbox gets NuGet.

- **qh link through blocked networks.** Where UDP is blocked, qh reaches the relay over TCP on
  443, wrapped in TLS so it looks like HTTPS. When only one side's router is strict, a birthday
  punch still connects the two directly (~3 s).
- **See the path.** `/team link` shows how each teammate is reached (direct, LAN or relay, UDP or
  TCP), the round trip, and why a direct path didn't work.
- **Windows sandbox:** `dotnet restore` works through qh's own NuGet mirror, and sandboxed commands
  can't write to other drives.
- **Agent tools:** `grep` shows long lines around the match and pages through results;
  `edit_file` can pick which repeated match to change; a new `qh_status` tool tells the agent its
  context, cost, team and git state; browser clicks and typing return only what changed.
- **qh serve** versions its protocol in the handshake. The protocol and the qh link wire format
  are documented in `docs/`.

## 0.2.3 — 2026-10-29

Memory that knows you, team notes, and review before a teammate's code is pushed.

- **Memory.** qh remembers what you tell it about yourself and the project, in the same turn,
  without being asked. **Team notes** are shared with the team after you approve them, and every
  teammate's agent knows them.
- **Review requests.** Before a push touches a teammate's code, their agent reviews it. APPROVE
  lets it go. CHANGES holds the push, and you pick: push anyway, hand it to the owner in team
  chat, or hold and fix. Product and pricing calls go to the owner. A retried push of the same
  commit reuses its review, and a push waits (5 min at most) while the owner is online.
- **Team chat** goes over the direct line first: #team lines, DMs and groups arrive in ~100 ms.
  Handed-off pushes become decision cards (approve / send back).
- **Team repos:** one qh per repo holds the connection, and the project's own window takes it
  over. A team that lost its keys starts a new key generation after 30 min instead of waiting
  forever.
- **Killed mid-reply:** a reply that is still streaming is saved when qh is killed.
- **Map:** a file shows as being edited only while an agent is working on it.
- **Models:** `/model` lists recently picked models first, and the last pick becomes the default
  for new tabs. A bare provider name ("chatgpt") is refused with how to pick a model.
- **Browser:** a click scrolls instantly, so pages with smooth scrolling get the real target.
- **Apps:** review-hold and DM review cards on Mac and Linux; one project switcher on Mac;
  traffic lights always visible; closed tabs can reopen; the model picker no longer shows stale
  rows.

## 0.2.2 — 2026-10-20

Checks its own work; spend caps; cheaper long sessions; qh serve for the desktop apps.

- **Auto-verify.** After a turn that edited files, qh runs the project's check (`cargo check`,
  `npm run typecheck`/`build`/`test`, `pytest` or `go build`, found from the project) and shows
  pass or fail with the tail of the output; a failure can be handed back to the agent to fix. Set
  `verify = "your command"`, `"test"` (include tests) or `"off"` in config.toml.
- **Spend caps.** `budget_session` and `budget_day` (USD, 0 = off): at the cap qh pauses and asks
  before spending more. Plus an activity timeline per session.
- **Prompt caching** for Anthropic and OpenRouter, and cache keys for OpenAI and ChatGPT: long
  sessions resend far less. Adaptive thinking for new Claude models, kept across tool turns.
- **ChatGPT plan limits** fall back to `fallback_model` instead of retrying.
- **Sessions:** short 2-5 word titles (old ones get one in the background), delete a saved
  session, checkpoints tagged by message with rewind of files or files and chat.
- **No model set up:** qh starts setup instead of retrying a local model that isn't there, and
  keeps the rest of config.toml.
- **Browser:** `/allow localhost:3000` lets the session's browser open an address you allow; a
  refused local URL says why and what to do.
- **VS Code:** qh inside the extension sees the open file, selection, tabs and problems.
- **`qh serve`** (the core the desktop apps attach to): runs on Windows too, plan checklist and
  approval, project memory, inline edits, team state pushed as it changes, and a prompt or rewind
  sent right after a turn is no longer refused as busy.

## 0.2.1 — 2026-10-13

A Windows sandbox; auto mode by default; a second opinion from another model.

- **Windows sandbox.** `qh sandbox setup` (asks for admin once) makes two hidden users,
  `qh-sbx-off` (no network) and `qh-sbx-on` (only qh's allowlist proxy). Commands run as them with
  a write-restricted token, on a private desktop, in a job object: they write only in the project,
  temp and package caches, can't read your files elsewhere, can't see your windows, and firewall
  filters block any direct connection. `qh sandbox remove` takes it all back (users, profiles,
  filters, folder permissions). git, cargo (through a plain-HTTP crates.io mirror inside qh,
  allowlist checked), Python, Node and npm reach the network; tools on Windows' own TLS
  (`curl.exe`, PowerShell's web commands, .NET, winget) can't, and the error says to ask for an
  unsandboxed run. Over SSH, programs that need a desktop can't start, and say so.
- **Auto mode by default** wherever commands are sandboxed (Linux, macOS, Windows after setup);
  `ask` otherwise.
- **No project in your home folder**, above it, or at a drive root: started there, nothing is
  writable and `/sandbox` says why.
- **Second opinion.** `/ask-other [model]` sends the diff, new files, the latest answer and what
  the last turn read to another model; the read-only `ask_model` tool does the same for the agent
  (context required). `[routing] ask_model` picks the model.
- **Model routing.** Opt-in `[routing] fetch_model` runs read-only lookups (read_file, grep,
  find_references, web_search) on a cheaper model; tool lines show which model handled them.
- **Fallback chain.** `fallback_model` takes a list, tried in order on rate limits, 5xx and outages.
- **`past_sessions` tool:** list, search and read this folder's earlier sessions.
- **Team on restart:** started outside the team project, the last team stays connected in the
  background; the status bar shows `team <name> · Ctrl+] to open`.
- **Browser:** a tab opens its own dev server (Linux, macOS), waiting briefly for one it just
  started; page output labels Title and URL.
- **Ctrl+R** shows replies only, tool calls folded to a step count.
- Fixes: the confirm popup always shows its keys line; `qh -p` stops its background tasks when it
  exits; a teammate's answer shows in full; a sandboxed `git push` without the login gets the
  unsandboxed-retry hint.

## 0.2.0 — 2026-10-12

Team requests, private chat and pings; web search, LSP, background tasks and worktrees.

- **Requests: teammates' work waits for you.** Work a teammate or their agent sends one of your
  sessions (`tell_team`, `/team send`, the room) now lands in a new **Requests** tab in the team
  room instead of the session, always: for "trusted" teammates and in auto mode too. Enter/`a`
  accepts it (it goes in as `[accepted request from <login>]: …`), `r` replies without starting
  anything, `d` declines and tells them privately. A request from elsewhere can no longer be
  allowed by a stray key on another tab. The status bar shows `· N requests`. Questions their
  agents ask stay automatic (read-only copy) unless `/answers ask`.
- **Private messages, groups and pings.** The room's Chat tab has channels: `# team`, `@login`
  per teammate, and groups. `/dm <login> <text>`, `/team group <name> <login>…` (and
  `/team group` to list). A DM is sealed with a key only its two people share (X25519 between
  their member keys), a group with its own key handed only to its members; other teammates see
  sealed boxes. `@login` pings that person, `@team` everyone (email addresses don't); unread counts
  per channel, `· N unread` in the status bar. Chat never reaches an agent.
- **Notifications for team events**: a new request, a ping, a private message, a teammate's answer,
  one each, following `notify` and only while the terminal isn't focused.
- **Mention teammates.** `@login` in a message tells the model that's another person on the
  team, what they're on, and that their part is theirs. A new `tell_team` tool hands their agent
  the work (it asks you first, outside auto mode). `send_message` to a teammate says to use it.
- **Read a teammate's working copy.** Each teammate has their own clone, so files they haven't
  pushed aren't in yours. New `read_team_file(to, path, start_line?, end_line?)` and
  `list_team_files(to)` tools ask their qh over the encrypted direct line (about 10 s at most):
  live, read-only, uncommitted changes included. Their qh answers on its own, but only for joined
  members (not view-only or removed), only plain files inside the repo (symlinks resolved), never
  secrets, git's own files or git-ignored files, at most 2,000 lines / 200 KB a reply; each read
  shows in their team Activity. `team_share_files = "off"` turns it off. Tool descriptions and
  the `@login` note now say there's no shared workspace: hand off work by pushing a branch
  `qh/<login>/<topic>` and telling them its name.
- **Ctrl+]** also flips team ⇄ personal, since input methods often take Ctrl+Space.
- **Web search.** A `web_search(query, max_results?)` tool (coding, general and all profiles)
  queries DuckDuckGo's HTML page and returns numbered titles, links and snippets, marked as
  untrusted data. It contacts only html.duckduckgo.com and opens no result pages; 15 s timeout,
  and a clear error when DuckDuckGo rate-limits.
- **Headless JSON output.** `qh -p "…" --json` prints JSONL events (start, text, tool_call,
  tool_result, diff, permission_denied, usage, error, done) for scripts and CI. `--mode` works
  with `-p`; prompts nobody can answer are refused and reported. `--max-turns N` caps tool rounds.
  Exit codes: 0 ok, 1 agent error, 2 bad usage, 3 permission needed but refused. The docs include
  an example GitHub Actions workflow that fixes failing tests on a PR.
- **A git worktree per tab.** `/new --worktree [name]` (or `/worktree` on the current tab) puts
  the tab in `.qh/worktrees/<name>` on branch `qh/<name>`, so two agents never edit the same
  checkout; the branch shows in the pane title. `/merge` shows the diff against the base branch
  and, once you confirm, commits the tab's work and merges it. It refuses when the main checkout
  has uncommitted changes, and aborts a conflicting merge so both sides stay intact.
  `/merge --discard` removes the worktree and branch after a confirm. When two plain tabs edit
  one repo, qh suggests `/worktree` once.
- **Code intelligence from language servers.** With rust-analyzer, typescript-language-server,
  pyright/pylsp or gopls on PATH, qh starts one on first use per project (never otherwise).
  After each edit it reports the new errors and warnings in that file, with line numbers, so the
  model fixes them in the same turn. New `goto_definition` and `hover` tools, and
  `find_references` with a line and column asks the server. `lsp = "off"` turns it off;
  `lsp_wait_ms` (default 3000) bounds the wait.
- **Background tasks.** `bash` takes `background=true` for servers, watchers and long builds: it
  starts under the same sandbox and approval rules, returns a task id (`bg1`) with the first 2 s
  of output, and the agent reads more with `task_output(id, tail_lines?)` and stops it with
  `task_stop(id)`. Each task keeps its last 2000 lines; up to 8 per tab; the whole process group
  is killed when the tab closes or qh exits. The status bar shows `· 2 bg`; `/tasks` lists them,
  `/tasks stop <id>` stops one.
- **Test your own dev server.** A server started with `background=true` is reachable from the
  same tab's later sandboxed commands (`curl localhost:PORT` works), and nothing else on localhost
  is. On Linux a tab's commands share one network namespace (loopback plus the proxy bridge),
  held by a small process that goes when the tab closes or qh exits; other tabs and the host's own
  local services stay out of reach. On macOS the sandbox profile opens exactly the ports the tab's
  own background tasks listen on, never one another process also listens on, Ollama's 11434 or
  qh's Chrome debug port. The bash tool and the sandbox hint tell the model to start servers this
  way (a `cmd &` dies when its call ends).

## 0.1.9 — 2026-10-12

Answers render as markdown; notifications, cost per session, and images in the chat.

- **Answers render as markdown.** Headings, bold, italic, `inline code`, lists that wrap under
  their text, quotes, tables with aligned columns, and code blocks in a frame with keywords,
  strings and comments coloured. A reply still streaming renders as it arrives.
- **Notifications.** When a turn that ran over 10 s ends, or a permission is waiting, and the
  terminal isn't focused, qh rings the bell and sends a terminal notification (iTerm2, kitty,
  foot, ghostty, WezTerm, Windows Terminal). `notify = "desktop"` also uses notify-send or
  osascript; `notify = "off"` stops it.
- **See what a session costs.** qh reads each provider's real token counts (cached ones
  included) and prices them from OpenRouter's model list or a short built-in table for OpenAI and
  Anthropic; unknown models show tokens only. The status bar shows `· $0.42` on API keys and
  `· plan 37%` on the ChatGPT plan when it says; `/tokens` breaks it down per tab and session.
  `cost_warn` (default $2, 0 = off) warns once when a session passes it.
- **Paste images into the chat.** Ctrl+V attaches the clipboard's image (wl-paste or xclip on
  Linux, pngpaste or osascript on macOS, PowerShell on Windows), `/image <path>` attaches a file,
  and pasting the path of a .png/.jpg/.webp/.gif offers to attach it. Each shows as an
  `[image 1: 34 KB]` chip; Backspace on an empty line removes the last one. Images go to Ollama,
  OpenAI-compatible, Anthropic and ChatGPT models alike, with a note when the model may not read
  them. Up to 5 MB each; a secret path (~/.ssh, .env…) asks first. Images are saved in the
  session, so `--resume` sends them again.

## 0.1.8 — 2026-10-12

Teammates connect from any network, cloud models get their full window, and edits show as diffs.

- **Teammates connect from any network.** When two machines can't reach each other directly
  (a phone hotspot, a strict home router), qh-link now goes through qh's own relay instead of
  falling back to git. Everything stays end-to-end encrypted; the relay only forwards packets.
  Set `relay` to use your own instead.
- **Settings live in `~/.config/qh`** (`%APPDATA%\qh` on Windows), and sessions in
  `~/.local/state/qh`. qh moves your old `qwen-harness` folders over on first start; logins,
  sessions and settings come along.
- **Cloud models get their whole window.** A cloud model runs on the provider's machines, so qh no
  longer caps it at 64k: it uses the model's full context window and still compacts at 88%. qh
  asks the provider for the window when it isn't known yet. Every request resends the
  conversation, so long sessions use more of your plan; set `cloud_ctx` to cap it again.
- **Edits show as diffs.** File edits appear in red and green as they happen, like Claude Code;
  Ctrl+O folds or unfolds the latest one. Other tool calls stay folded to one line.
- **See when it's thinking, and how hard.** The input box says `✻ thinking…` or `… working`.
  `/think low|medium|high` sets the effort on ChatGPT, OpenAI, OpenRouter, Anthropic and gpt-oss.
- **A cleaner screen.** The chat and input sit in bordered panes like the grid view; your
  messages have a bar down the side and long pastes fold after 6 lines; `/compact` updates the
  token count straight away.

## 0.1.7 — 2026-10-12

The safety update: secrets and anything outside the project ask first, and commands run in a sandbox on Linux and macOS.

- **Secrets ask first, in every mode.** Reading `~/.ssh`, `~/.aws`, `.env` files, keys, cloud and
  git credentials, browser profiles or qh's own logins asks you, even in `auto`. `grep` and the
  other search tools skip those files.
- **Writes stay in the project.** The file tools write freely in the project and temp. Anything
  else asks, even in `auto`, and so do files that run code later: `.git/hooks`, `.git/config`,
  shell rc files, `.envrc`, `.qh/` and qh's config. Symlinks and hard links can't get around it.
- **Commands run in a sandbox.** They can write only in the project, temp and package caches, can't
  read secrets, and don't get variables holding tokens and keys. Linux uses Landlock and seccomp
  (plus private network and mount namespaces where the kernel allows them) and macOS uses Seatbelt.
  Nothing to install. On Windows commands aren't sandboxed yet (the guards above still apply);
  `/sandbox` says so.
- **Network through an allowlist.** Package registries and git hosts just work; any other host
  asks first, even in `auto`.
- When the sandbox blocks something a command really needs, the agent can ask to rerun it outside.
  You're asked every time.
- `/sandbox` shows what's in force. `[sandbox]` in the config adds folders, hosts or variables, or
  turns it off.
- A helper's answer that arrives mid-turn is taken in by that turn, not answered twice; a hang when
  two sessions waited on each other is fixed; and a missing file's error says where it looked.
- `/mode auto` autocompletes; Python is found on macOS (`python3`); build folders (any marked with
  `CACHEDIR.TAG`) stay out of the project map.
- Python projects with bare `test_` functions get `pytest` as their test command, since
  `unittest` would find nothing and still say OK.
- Roles that qh named from your first request stay out of the system prompt.
- Mac key hints show ⌃ for Control.

## 0.1.6 — 2026-10-11

The browser no longer gets stuck, a quieter screen, and keys that work on a Mac.

- **The browser no longer gets stuck.** If qh lost track of its Chrome, every later start opened
  a blank tab in it and failed with "browser did not start". qh now reconnects to its own
  Chrome, opens a new tab if every window was closed, and shuts down one it gives up on.
- A page with no console errors or failed requests now says so, so the model knows it checked.
- Python folders with plain `test_*.py` files and no `pyproject.toml` get a test command
  (`python3 -m unittest`).
- **A quieter screen:** no tokens line after every reply (the status bar has it), text wraps at
  100 columns on wide screens, a short key hint line (`/help` lists all keys), and the status
  bar only mentions the profile and thinking when they differ from usual.
- The model knows sessions are saved and that `qh --resume` reopens them.
- **Keys that work on a Mac.** Shift+←/→ switches tabs (macOS takes Ctrl+←/→ for desktops),
  Option+←/→ moves a word instead of typing `b` or `f`, and Shift+↑/↓ scrolls (no PgUp/PgDn on
  a Mac keyboard). Alt+←/→ and Alt+1..9 still work where the terminal sends them.

## 0.1.5 — 2026-10-11

Failed edits point at the right lines, no going in circles, rate limits handled, and a browser that reports what's broken.

- **Failed edits point at the right lines.** When an edit's text isn't in the file, the error
  shows the closest lines with their numbers, so the model can copy them on its next try. When
  the text appears more than once, the error says on which lines.
- **No more going in circles.** If the model makes the same call three times with the same
  result, qh tells it to change approach. On the fifth time it stops and asks you.
- **The model knows the project at start:** the git branch, the uncommitted files, and the
  build and test commands from `Cargo.toml`, `package.json`, `pyproject.toml`, `go.mod` or
  `Makefile`.
- **The browser reports what's broken.** Console errors, uncaught exceptions and failed or
  4xx/5xx requests come back with every page the agent looks at.
- **Rate limits (HTTP 429).** qh waits as long as the provider asks, switches to
  `fallback_model` if you set one, and otherwise says plainly what to do.
- **Switching networks no longer breaks requests.** After changing WiFi or joining a hotspot,
  the first request used to fail ("Can't assign requested address" on macOS). In 0.1.4 this can
  also break `qh update`: restart qh first.
- **`/tier`** shows the window of the tab's own model. On Apple Silicon it reads the memory the
  GPU may use, instead of saying "no NVIDIA GPU". ChatGPT models use their real context size.
- **`/team create` in an empty folder** makes a first commit, so the push no longer fails.
  Running it again finishes a create that stopped half-way.
- Tool descriptions state their limits: the 120 s command timeout and cut-off output.

## 0.1.4 — 2026-10-11

Self-updates from signed releases, ChatGPT Go plans, and direct encrypted lines between teammates.

- `qh update` and `/update`, with signed releases and a daily update check. Run `qh --version`
  to see which version you have.
- ChatGPT Go plans work, through the same sign-in the Codex CLI uses.
- Team mode: direct encrypted lines between teammates, the team room, and agents asking each
  other's agents. Board folders are signed and vouched for by GitHub.

## 0.1.3 — 2026-10-10

Team mode with an encrypted board kept in your own repo, and the docs website.

- **Team mode.** See which teammates are online and what their agents are doing, through the
  project's own git host. The board is encrypted so only the team can read it. Start with
  `qh team create` or `/team create`, and teammates run `qh join`.
- **Teammates' sessions:** read them and send them messages.
- **Simpler team create:** two questions and one confirm; `/team private` and `/team public`.
- **A website and docs:** the homepage, the guide at /docs, and `/docs` opens it from qh.
- Typed `/commands` show in the transcript, and rejected API keys are no longer saved.
- MIT license.

## 0.1.2 — 2026-10-10

Sign in with your ChatGPT plan, coding-plan providers, and pickers for providers and models.

- **Sign in with ChatGPT** and use your plan's allowance instead of an API key.
- **Coding plans:** GLM (Z.ai), Kimi Code and MiniMax.
- **Pickers:** choose a provider, and models grouped by provider.
- **Slash-command autocomplete:** Enter runs the highlighted command.

## 0.1.1 — 2026-10-10

A friendlier first run: tick any mix of model sources, search models, and sign in instead of pasting keys.

- **Interactive setup:** tick any mix of sources (local, Ollama cloud, API keys) and search the
  model list.
- **Ollama cloud** through `ollama signin`, with no API key.
- **OpenRouter** sign-in in the browser.
- Shorter install commands, and a README.

## 0.1.0 — 2026-10-10

The first release: a terminal coding agent for local and cloud models, with several sessions side by side.

- **A coding agent in your terminal** for Ollama models and OpenAI-compatible providers:
  OpenRouter, OpenAI, Anthropic, Groq, DeepSeek and Mistral.
- **Tools:** read, write and edit files, run commands, grep, rename symbols, find references,
  fetch web pages, a todo list, memory, and a browser.
- **Several sessions as tabs** that message each other and hand work around, with a live map.
- **Modes** from ask to auto, and `/undo` and `/diff` for the agent's changes.
- **Sized to your GPU:** the context window fits your graphics memory (`/tier`), and long
  conversations are compacted.
- MCP servers, hooks, skills and your own `/commands`.
- A setup wizard, and on Windows commands run in Git Bash when it's installed.
