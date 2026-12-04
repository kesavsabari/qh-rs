//! Team roles on this machine: the signed policy (`policy.rs`) joined with your own rules.
//!
//! The fail-safe rules (PLAN.md "Roles rollout"):
//! - R1 the team can only take away: a teammate gets today's local rule ∩ their team role ∩ your
//!   limit for them; anything that skips your yes needs the team role *and* your own opt-in.
//! - R2 no policy (or one you haven't accepted) = exactly what qh did before roles.
//! - R3 any doubt = the safer answer: a bad chain freezes at its last good version; a policy not
//!   synced for 10 minutes runs nothing on its own.
//! - R7 `/roles off` ignores the team policy on this machine.

use crate::policy::{self, Decision, Limit, Policy, Version};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// A policy older than this runs nothing on its own (auto → ask).
pub const STALE_AFTER: u64 = 600;

#[derive(Clone, Default)]
pub struct Roles {
    /// the chain we follow and publish
    pub chain: Vec<Version>,
    /// its state, as of the last good version
    pub policy: Policy,
    /// the genesis we accepted ("" until then: no policy)
    pub pin: String,
    /// a team's first policy waiting for our yes: (hash, by)
    pub offered: Option<(String, String)>,
    /// reroots we said yes to
    pub reroots: Vec<String>,
    pub off: bool,
    /// when a refresh last went through (unix seconds)
    pub synced: u64,
    /// our narrowing per teammate, on this machine only
    pub limits: BTreeMap<String, Limit>,
    /// teammates whose role a dropped (crossed) change touched: held at member or less until a
    /// later change names them again or we clear it. Deny wins on a fork (R3).
    pub held: BTreeMap<String, String>,
    /// changes signed by one lead, waiting for a second lead's yes (published with the chain)
    pub drafts: Vec<Version>,
    told: Vec<String>,
}

fn file(dir: &str, repo: &str) -> PathBuf {
    crate::config::state_dir().join(dir).join(repo.replace('/', "__"))
}

impl Roles {
    pub fn load(repo: &str) -> Self {
        let v: Value = serde_json::from_str(&std::fs::read_to_string(file("team-policy", repo)).unwrap_or_default()).unwrap_or_default();
        let chain: Vec<Version> = serde_json::from_value(v["chain"].clone()).unwrap_or_default();
        let pin = v["pin"].as_str().unwrap_or("").to_string();
        let reroots: Vec<String> = serde_json::from_value(v["reroots"].clone()).unwrap_or_default();
        let limits = serde_json::from_str(&std::fs::read_to_string(file("team-limits", repo)).unwrap_or_default()).unwrap_or_default();
        let held = serde_json::from_value(v["held"].clone()).unwrap_or_default();
        let drafts = serde_json::from_value(v["drafts"].clone()).unwrap_or_default();
        let r = Roles { chain, pin, reroots, off: v["off"].as_bool().unwrap_or(false), limits, held, drafts, ..Default::default() };
        // the saved chain is checked again (with teammates' pinned keys) at the first board read;
        // until then `decide` runs nothing on its own
        r
    }

    pub fn save(&self, repo: &str) {
        let p = file("team-policy", repo);
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
        let _ = std::fs::write(&p, json!({"chain": self.chain, "pin": self.pin, "reroots": self.reroots, "off": self.off, "held": self.held, "drafts": self.drafts}).to_string());
        let l = file("team-limits", repo);
        let _ = std::fs::create_dir_all(l.parent().unwrap_or(&l));
        let _ = std::fs::write(&l, serde_json::to_string(&self.limits).unwrap_or_default());
    }

    /// The team policy is in force here: accepted, has versions, not switched off.
    pub fn active(&self) -> bool {
        !self.off && !self.pin.is_empty() && self.policy.v > 0
    }

    pub fn stale(&self, now: u64) -> bool {
        now.saturating_sub(self.synced) > STALE_AFTER
    }

    fn tell(&mut self, key: String, text: String, out: &mut Vec<String>) {
        if !self.told.contains(&key) {
            self.told.push(key);
            out.push(text);
        }
    }

    /// Take in the chains teammates publish. `key_of` gives a login's pinned signing key,
    /// `seen_days` how long ago they were last seen, `confirmed(login)` whether the host vouches
    /// they're a repo admin. Returns lines to show; never widens anything on doubt.
    pub fn refresh(&mut self, repo: &str, me: &str, theirs: Vec<Vec<Version>>, key_of: &dyn Fn(&str) -> Option<String>,
                   seen_days: &dyn Fn(&str) -> Option<u64>, confirmed: &dyn Fn(&str) -> bool, now: u64) -> Vec<String> {
        let mut out = vec![];
        let mut cands = vec![self.chain.clone()];
        cands.extend(theirs.into_iter().filter(|c| !c.is_empty()));
        cands.retain(|c| !c.is_empty());
        if cands.is_empty() {
            self.synced = now;
            return out;
        }
        let known = (!self.pin.is_empty() && self.policy.v > 0).then(|| self.policy.head.clone());
        let pin = (!self.pin.is_empty()).then(|| self.pin.clone());
        // what we already checked stays checked (the saved chain was checked before it was saved):
        // only versions new to us need today's keys
        let checked: std::collections::BTreeSet<String> = if !self.pin.is_empty() { self.chain.iter().map(|v| policy::hash(repo, v)).collect() } else { Default::default() };
        let p = policy::best_known(repo, &cands, known.as_deref(), pin.as_deref(), key_of, seen_days, confirmed, &self.reroots, &checked);
        if p.v == 0 {
            // nothing usable: keep the last good policy (R3)
            if let Some(why) = &p.frozen {
                self.tell(format!("frozen {why}"), format!("team roles: {why}. Keeping the roles as they were (version {})", self.policy.v), &mut out);
            }
            return out;
        }
        let Some(won) = cands.iter().find(|c| c.len() >= p.v as usize && policy::hash(repo, &c[p.v as usize - 1]) == p.head) else { return out };
        let won: Vec<Version> = won[..p.v as usize].to_vec();
        // a team's first policy: ours, or a host-confirmed admin's, is taken; anyone else's waits for us (R2)
        if self.pin.is_empty() {
            let by = won[0].by.clone();
            if by == me || confirmed(&by) {
                self.pin = p.genesis.clone();
                self.offered = None;
                if by != me {
                    out.push(format!("team roles: {by} set up roles for this team (GitHub confirms they're a repo admin). /roles shows them"));
                }
            } else {
                self.offered = Some((p.genesis.clone(), by.clone()));
                self.tell(format!("offer {}", p.genesis), format!(
                    "team roles: {by} wants to be this team's first lead. Nothing changes until you say yes: /roles accept, or /roles decline"), &mut out);
                return out;
            }
        }
        if let Some(why) = &p.frozen {
            self.tell(format!("frozen {why}"), format!("team roles: {why}. Following the roles up to version {}", p.v), &mut out);
        }
        if let Some((h, leads)) = &p.pending_reroot {
            self.tell(format!("reroot {h}"), format!("team roles: {} ask to become leads (no lead seen for 14 days). /roles reroot accept, if you agree",
                leads.join(", ")), &mut out);
        }
        // a change on the losing side of a fork may have been a revoke: whoever it touched is held
        // at member until someone decides again, so a crossed fork never undoes a take-away
        let newer = &won[(self.policy.v as usize).min(won.len())..];
        for v in newer {
            if let Some(l) = v.body["login"].as_str() {
                if self.held.remove(l).is_some() {
                    out.push(format!("team roles: {l} is no longer on hold ({} decided again)", v.by));
                }
            }
        }
        for v in &p.lost {
            let h = policy::hash(repo, v);
            let touched: Vec<String> = match v.kind.as_str() {
                "grant" | "revoke" => v.body["login"].as_str().map(|l| vec![l.to_string()]).unwrap_or_default(),
                "define-role" | "delete-role" => {
                    let name = v.body["role"]["name"].as_str().or(v.body["name"].as_str()).unwrap_or("");
                    p.roles.iter().filter(|(_, r)| r.as_str() == name).map(|(l, _)| l.clone()).collect()
                }
                _ => vec![],
            };
            for l in &touched {
                self.held.entry(l.clone()).or_insert_with(|| h.clone());
            }
            let hold = if touched.is_empty() { String::new() } else { format!(". Until then {} {} held at member", touched.join(", "), if touched.len() == 1 { "is" } else { "are" }) };
            self.tell(format!("lost {h}"), format!(
                "team roles: {}'s change ({}) crossed with another and was dropped; they can make it again{hold}", v.by, v.kind), &mut out);
        }
        // your yes to auto-accept was for the role they had: if it now allows more, ask again (S1d)
        if self.policy.v > 0 {
            for (login, lim) in self.limits.iter_mut().filter(|(_, l)| l.auto_accept) {
                let (old, new) = (self.policy.role(login), p.role(login));
                if new.actions.iter().any(|a| !old.actions.contains(a)) || new.write != old.write {
                    lim.auto_accept = false;
                    out.push(format!("team roles: {login} can now do more ({}), so their work asks you again. /roles local {login} auto-accept to allow it",
                        p.describe(&new)));
                }
            }
        }
        // drafts that landed (or can't any more) go
        self.drafts.retain(|d| d.v == p.v + 1 && d.prev == p.head);
        if self.policy.v != p.v || self.policy.head != p.head {
            for line in changes(&self.policy, &p) {
                out.push(format!("team roles: {line}"));
            }
        }
        self.chain = won;
        self.policy = p;
        self.synced = now;
        self.save(repo);
        out
    }

    /// What `login` may do here. `local` is our own old-style rule for them (viewer | member | trusted).
    pub fn decide(&self, local: Option<&str>, login: &str, action: &str, now: u64) -> Decision {
        let today = today(local, action);
        // a policy we follow but haven't checked again since starting (R3): nothing on its own
        if !self.off && !self.pin.is_empty() && self.policy.v == 0 {
            return match today {
                Decision::Auto if matches!(action, "see" | "chat") => Decision::Auto,
                Decision::Deny(w) => Decision::Deny(w),
                _ => Decision::Ask,
            };
        }
        if !self.active() {
            return today;
        }
        let mut team = self.policy.allowed(login, action, self.limits.get(login), self.stale(now));
        let expired = self.policy.expired(login, now);
        if self.held.contains_key(login) || expired {
            let member = policy::builtins().into_iter().find(|r| r.name == "member").map(|r| r.actions).unwrap_or_default();
            let base = if action == "ask-auto" { "ask" } else { action };
            team = match team {
                Decision::Deny(w) => Decision::Deny(w),
                _ if !member.iter().any(|a| a == base) => Decision::Deny(if expired {
                    format!("{login}'s {} role has run out (a lead can give it again)", self.policy.role(login).name)
                } else {
                    format!("{login}'s role is on hold: two role changes crossed (/roles why {login})")
                }),
                Decision::Auto if matches!(action, "work" | "ask" | "auto-accept") => Decision::Ask,
                d => d,
            };
        }
        combine(action, today, team)
    }

    /// Say yes to another lead's draft: add our cosign, and keep it if it now applies.
    pub fn cosign_draft(&mut self, repo: &str, secret: &x25519_dalek::StaticSecret, me: &str, mut draft: Version,
                        key_of: &dyn Fn(&str) -> Option<String>, now: u64) -> Result<(), String> {
        if !self.active() {
            return Err("this team has no roles yet".into());
        }
        if draft.v != self.policy.v + 1 || draft.prev != self.policy.head {
            return Err("that change was made against an older policy; ask them to make it again".into());
        }
        if draft.by == me {
            return Err("a second lead has to say yes, not you again".into());
        }
        policy::cosign(repo, secret, me, &mut draft);
        let mut chain = self.chain.clone();
        chain.push(draft);
        let checked = self.chain.iter().map(|v| policy::hash(repo, v)).collect();
        let p = policy::walk_known(repo, &chain, None, key_of, &|_| None, &|_| false, &self.reroots, &checked);
        if let Some(why) = p.frozen {
            return Err(why);
        }
        if p.pending_reroot.is_some() {
            // enough signers: it now waits for each machine's yes (/roles reroot accept); publish it
            let d = chain.pop().expect("pushed above");
            self.drafts.retain(|x| x.v != d.v);
            self.drafts.push(d);
            self.save(repo);
            return Ok(());
        }
        if p.v != chain.len() as u64 {
            return Err("that change didn't apply".into());
        }
        self.drafts.retain(|d| d.v > p.v);
        self.chain = chain;
        self.policy = p;
        self.synced = now;
        self.save(repo);
        Ok(())
    }

    /// Say yes to a reroot that has its signers: it applies here (each machine decides for itself).
    pub fn accept_reroot(&mut self, repo: &str, draft: Version, key_of: &dyn Fn(&str) -> Option<String>,
                         seen_days: &dyn Fn(&str) -> Option<u64>, now: u64) -> Result<(), String> {
        if draft.kind != "reroot" || draft.v != self.policy.v + 1 || draft.prev != self.policy.head {
            return Err("no reroot waiting against the policy you follow".into());
        }
        let h = policy::hash(repo, &draft);
        let mut reroots = self.reroots.clone();
        reroots.push(h);
        let mut chain = self.chain.clone();
        chain.push(draft);
        let checked = self.chain.iter().map(|v| policy::hash(repo, v)).collect();
        let p = policy::walk_known(repo, &chain, None, key_of, seen_days, &|_| false, &reroots, &checked);
        if let Some(why) = p.frozen {
            return Err(why);
        }
        if p.v != chain.len() as u64 {
            return Err("that reroot doesn't apply yet".into());
        }
        self.reroots = reroots;
        self.drafts.clear();
        self.chain = chain;
        self.policy = p;
        self.synced = now;
        self.save(repo);
        Ok(())
    }

    /// Our answer to someone else's first policy (`offered`): yes pins it, no forgets it.
    pub fn answer_offer(&mut self, repo: &str, yes: bool) -> Result<String, String> {
        let (h, by) = self.offered.take().ok_or("no one has offered to set up roles")?;
        if yes {
            self.pin = h;
            self.save(repo);
            Ok(format!("you follow {by}'s team roles now; they show up at the next board read"))
        } else {
            Ok(format!("declined {by}'s roles: nothing changes here"))
        }
    }

    /// The chain holds an old key for us (we're on a new machine): our changes won't check until
    /// we rekey. `/roles rekey` signs one with the new key (valid when the host vouches for us, or
    /// a lead does it for us).
    pub fn needs_rekey(&self, me: &str, my_key: &str) -> bool {
        self.active() && self.policy.keys.get(me).is_some_and(|k| k != my_key)
    }

    /// We looked at a held teammate and are happy with their role as the chain has it.
    pub fn clear_hold(&mut self, repo: &str, login: &str) -> bool {
        let had = self.held.remove(login).is_some();
        if had {
            self.save(repo);
        }
        had
    }

    /// Next version, signed by us, checked against the chain before it's kept.
    pub fn propose(&mut self, repo: &str, secret: &x25519_dalek::StaticSecret, me: &str, kind: &str, body: Value,
                   key_of: &dyn Fn(&str) -> Option<String>, now: u64) -> Result<(), String> {
        let genesis = kind == "genesis";
        if genesis && !self.chain.is_empty() {
            return Err("this team already has roles".into());
        }
        if !genesis && !self.active() {
            return Err(if self.off { "team roles are off on this machine (/roles on)".into() } else { "this team has no roles yet: /roles setup".into() });
        }
        // record signing keys in the chain, so history still checks after someone changes machines
        let mut body = body;
        if genesis {
            let keys: serde_json::Map<String, Value> = body["leads"].as_array().into_iter().flatten()
                .filter_map(|l| l.as_str()).filter_map(|l| key_of(l).map(|k| (l.to_string(), Value::String(k)))).collect();
            body["keys"] = Value::Object(keys);
        } else if kind == "grant" && self.policy.is_lead(me) && body["key"].is_null() {
            if let Some(k) = body["login"].as_str().and_then(key_of) {
                body["key"] = Value::String(k);
            }
        }
        let v = Version {
            v: self.policy.v + 1, prev: if genesis { String::new() } else { self.policy.head.clone() },
            kind: kind.into(), by: me.into(), at: now, body, cosign: vec![], sig: String::new(),
        };
        let v = policy::sign(repo, secret, v);
        let mut chain = self.chain.clone();
        chain.push(v);
        let checked = self.chain.iter().map(|v| policy::hash(repo, v)).collect();
        let p = policy::walk_known(repo, &chain, None, key_of, &|_| None, &|_| false, &self.reroots, &checked);
        if let Some(why) = p.frozen {
            if why.contains("needs a second lead") || why.contains("needs at least 2 trusted") {
                self.drafts.retain(|d| d.v != chain[chain.len() - 1].v);
                self.drafts.push(chain[chain.len() - 1].clone());
                self.save(repo);
                return Err(format!("{why}: waiting for another lead to say yes (they'll see it in /roles)"));
            }
            return Err(why);
        }
        if p.v != chain.len() as u64 {
            return Err("that change didn't apply".into());
        }
        if genesis {
            self.pin = p.genesis.clone();
        }
        self.chain = chain;
        self.policy = p;
        self.synced = now;
        self.save(repo);
        Ok(())
    }
}

/// Before roles: viewer, member (default) or trusted, set by you for each teammate.
fn today(local: Option<&str>, action: &str) -> Decision {
    let r = local.unwrap_or("member");
    match action {
        "see" | "chat" => Decision::Auto,
        "ask" => match r { "viewer" => Decision::Deny("you have them as view only".into()), "trusted" => Decision::Auto, _ => Decision::Ask },
        "work" | "handover" => if r == "viewer" { Decision::Deny("you have them as view only".into()) } else { Decision::Ask },
        "promise" => if r == "trusted" { Decision::Auto } else { Decision::Deny("you haven't trusted them".into()) },
        "run" => if r == "viewer" { Decision::Deny("you have them as view only".into()) } else { Decision::Auto },
        _ => Decision::Auto,
    }
}

/// R1: the stricter of the two. Work is the one place the team can make something start on
/// its own, and only with your opt-in on this machine (`policy.allowed` checks it).
fn combine(action: &str, today: Decision, team: Decision) -> Decision {
    match (today, team) {
        (Decision::Deny(w), _) | (_, Decision::Deny(w)) => Decision::Deny(w),
        (_, t) if action == "work" => t,
        (Decision::Auto, Decision::Auto) => Decision::Auto,
        _ => Decision::Ask,
    }
}

/// Plain lines for what changed between two policies.
fn changes(old: &Policy, new: &Policy) -> Vec<String> {
    let mut out = vec![];
    for (login, role) in &new.roles {
        if old.roles.get(login) != Some(role) {
            out.push(format!("{login} is now {role}"));
        }
    }
    for login in old.roles.keys() {
        if !new.roles.contains_key(login) {
            out.push(format!("{login} is now member"));
        }
    }
    for (login, (by, _)) in &new.stopped {
        if !old.stopped.contains_key(login) {
            out.push(format!("{by} stopped {login} (a lost or stolen key?): viewer until a lead lifts it"));
        }
    }
    for login in old.stopped.keys() {
        if !new.stopped.contains_key(login) {
            out.push(format!("{login} is no longer stopped"));
        }
    }
    for (name, r) in &new.custom {
        if old.custom.get(name) != Some(r) {
            out.push(format!("role {name} defined: {}", new.describe(r)));
        }
    }
    for name in old.custom.keys() {
        if !new.custom.contains_key(name) {
            out.push(format!("role {name} deleted"));
        }
    }
    if out.len() > 8 {
        let more = out.len() - 7;
        out.truncate(7);
        out.push(format!("and {more} more changes: /roles log"));
    }
    out
}

/// One audit line: every allow, ask and deny about a teammate, with the reason (last 5,000 kept).
pub fn audit(repo: &str, login: &str, action: &str, what: &str, d: &Decision) {
    let p = file("team-audit", repo);
    let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
    let (word, why) = match d { Decision::Auto => ("allow", String::new()), Decision::Ask => ("ask", String::new()), Decision::Deny(w) => ("deny", w.clone()) };
    let line = format!("{}  {login}  {action}  {}  {word}  {why}\n", stamp(), what.replace('\n', " ").chars().take(80).collect::<String>());
    // appended; cut back to the last 5,000 lines only once it's grown well past that (~1 MB)
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&p) {
        use std::io::Write;
        let _ = f.write_all(line.as_bytes());
    }
    if std::fs::metadata(&p).map(|m| m.len()).unwrap_or(0) > 1_000_000 {
        let body = std::fs::read_to_string(&p).unwrap_or_default();
        let lines: Vec<&str> = body.lines().collect();
        let _ = std::fs::write(&p, lines[lines.len().saturating_sub(5000)..].join("\n") + "\n");
    }
}

pub fn audit_tail(repo: &str, n: usize) -> Vec<String> {
    let body = std::fs::read_to_string(file("team-audit", repo)).unwrap_or_default();
    let lines: Vec<String> = body.lines().map(String::from).collect();
    lines[lines.len().saturating_sub(n)..].to_vec()
}

fn stamp() -> String {
    let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let (d, s) = (t / 86400, t % 86400);
    // civil date from days since 1970 (Howard Hinnant's algorithm)
    let z = d as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}", s / 3600, s % 3600 / 60)
}

#[cfg(test)]
mod tests {
    use super::*;
    use x25519_dalek::StaticSecret;

    fn keys() -> (StaticSecret, StaticSecret, BTreeMap<String, String>) {
        let (k, d) = (StaticSecret::from([1; 32]), StaticSecret::from([2; 32]));
        let mut m = BTreeMap::new();
        m.insert("kesav".to_string(), crate::teamcrypto::sign_pub(&k));
        m.insert("dave".to_string(), crate::teamcrypto::sign_pub(&d));
        (k, d, m)
    }

    #[test]
    fn no_policy_is_exactly_today() {
        let r = Roles::default();
        assert_eq!(r.decide(None, "dave", "ask", 0), Decision::Ask);
        assert_eq!(r.decide(Some("trusted"), "dave", "ask", 0), Decision::Auto);
        assert!(matches!(r.decide(Some("viewer"), "dave", "work", 0), Decision::Deny(_)));
        assert_eq!(r.decide(None, "dave", "run", 0), Decision::Auto);
    }

    #[test]
    fn the_team_only_takes_away_and_auto_needs_your_opt_in() {
        let (k, _, m) = keys();
        let key_of = |l: &str| m.get(l).cloned();
        let mut r = Roles::default();
        r.propose("o/r", &k, "kesav", "genesis", json!({"leads": ["kesav"]}), &key_of, 100).unwrap();
        r.propose("o/r", &k, "kesav", "grant", json!({"login": "dave", "role": "trusted"}), &key_of, 100).unwrap();
        // team says trusted, you never trusted them locally: questions still ask you
        assert_eq!(r.decide(None, "dave", "ask", 100), Decision::Ask);
        assert_eq!(r.decide(Some("trusted"), "dave", "ask", 100), Decision::Auto);
        // trusted doesn't get run (decided): accepted work can't run commands
        assert!(matches!(r.decide(None, "dave", "run", 100), Decision::Deny(_)));
        // a local viewer stays a viewer whatever the team says
        assert!(matches!(r.decide(Some("viewer"), "dave", "ask", 100), Decision::Deny(_)));
        // maintainer + your opt-in: work starts on its own; stale policy: it asks again
        r.propose("o/r", &k, "kesav", "grant", json!({"login": "dave", "role": "maintainer"}), &key_of, 100).unwrap();
        assert_eq!(r.decide(None, "dave", "work", 100), Decision::Ask);
        r.limits.insert("dave".into(), Limit { auto_accept: true, ..Default::default() });
        assert_eq!(r.decide(None, "dave", "work", 100), Decision::Auto);
        assert_eq!(r.decide(None, "dave", "work", 100 + STALE_AFTER + 1), Decision::Ask);
        // off on this machine: back to today
        r.off = true;
        assert_eq!(r.decide(None, "dave", "work", 100), Decision::Ask);
        assert_eq!(r.decide(None, "dave", "run", 100), Decision::Auto);
    }

    #[test]
    fn someone_elses_first_policy_waits_for_your_yes() {
        let (_, d, m) = keys();
        let key_of = |l: &str| m.get(l).cloned();
        let mut theirs = Roles::default();
        theirs.propose("o/r", &d, "dave", "genesis", json!({"leads": ["dave"]}), &key_of, 1).unwrap();
        let mut mine = Roles::default();
        let out = mine.refresh("o/r", "kesav", vec![theirs.chain.clone()], &key_of, &|_| Some(0), &|_| false, 2);
        assert!(!mine.active(), "unconfirmed first lead: nothing changes");
        assert!(out.iter().any(|l| l.contains("/roles accept")), "{out:?}");
        assert!(mine.offered.is_some());
        // GitHub confirms them as admin: taken at once
        let mut other = Roles::default();
        other.refresh("o/r", "kesav", vec![theirs.chain.clone()], &key_of, &|_| Some(0), &|_| true, 2);
        assert!(other.active());
        assert_eq!(other.policy.role("dave").name, "lead");
    }

    #[test]
    fn after_a_restart_nothing_runs_on_its_own_until_the_chain_is_checked() {
        let r = Roles { pin: "abc".into(), ..Default::default() };
        assert_eq!(r.decide(Some("trusted"), "dave", "ask", 0), Decision::Ask);
        assert_eq!(r.decide(None, "dave", "see", 0), Decision::Auto);
        assert_eq!(r.decide(None, "dave", "run", 0), Decision::Ask);
    }

    #[test]
    fn a_forged_change_never_widens_what_you_follow() {
        let (k, d, m) = keys();
        let key_of = |l: &str| m.get(l).cloned();
        let mut lead = Roles::default();
        lead.propose("o/r", &k, "kesav", "genesis", json!({"leads": ["kesav"]}), &key_of, 1).unwrap();
        let mut mine = Roles::default();
        mine.refresh("o/r", "dave", vec![lead.chain.clone()], &key_of, &|_| Some(0), &|_| true, 2);
        // dave (a member) signs "dave is lead" onto the chain himself
        let mut forged = lead.chain.clone();
        let v = Version { v: 2, prev: lead.policy.head.clone(), kind: "grant".into(), by: "dave".into(), at: 3,
                          body: json!({"login": "dave", "role": "lead"}), cosign: vec![], sig: String::new() };
        forged.push(policy::sign("o/r", &d, v));
        mine.refresh("o/r", "kesav", vec![forged], &key_of, &|_| Some(0), &|_| true, 3);
        assert_eq!(mine.policy.role("dave").name, "member");
        assert_eq!(mine.policy.v, 1);
    }

    #[test]
    fn a_revoke_lost_in_a_fork_still_holds_them_at_member() {
        let (k, d, mut m) = keys();
        let p = StaticSecret::from([3; 32]);
        m.insert("priya".to_string(), crate::teamcrypto::sign_pub(&p));
        let key_of = |l: &str| m.get(l).cloned();
        let mut base = Roles::default();
        base.propose("o/r", &k, "kesav", "genesis", json!({"leads": ["kesav", "priya"]}), &key_of, 1).unwrap();
        // two leads: maintainer (runs commands, can auto-accept) takes both
        let e = base.propose("o/r", &k, "kesav", "grant", json!({"login": "dave", "role": "maintainer"}), &key_of, 2).unwrap_err();
        assert!(e.contains("second lead"), "{e}");
        assert_eq!(base.policy.v, 1);
        let draft = base.drafts[0].clone();
        assert!(base.cosign_draft("o/r", &k, "kesav", draft.clone(), &key_of, 2).is_err(), "not yourself twice");
        base.cosign_draft("o/r", &p, "priya", draft, &key_of, 2).unwrap();
        assert!(base.drafts.is_empty());
        // kesav revokes dave; at the same time priya makes two other changes: her branch is longer
        let mut ks = base.clone();
        ks.propose("o/r", &k, "kesav", "revoke", json!({"login": "dave"}), &key_of, 3).unwrap();
        let mut pr = base.clone();
        pr.propose("o/r", &p, "priya", "grant", json!({"login": "eve", "role": "trusted"}), &key_of, 3).unwrap();
        pr.propose("o/r", &p, "priya", "grant", json!({"login": "fay", "role": "trusted"}), &key_of, 4).unwrap();
        let mut mine = base.clone();
        mine.limits.insert("dave".into(), Limit { auto_accept: true, ..Default::default() });
        let out = mine.refresh("o/r", "sam", vec![ks.chain.clone(), pr.chain.clone()], &key_of, &|_| Some(0), &|_| true, 5);
        assert_eq!(mine.policy.v, 4);
        assert_eq!(mine.policy.role("dave").name, "maintainer", "the longer branch wins");
        assert!(out.iter().any(|l| l.contains("dave is held at member")), "{out:?}");
        // but the dropped revoke still takes away: no run, no work on its own
        assert!(matches!(mine.decide(None, "dave", "run", 5), Decision::Deny(_)));
        assert_eq!(mine.decide(None, "dave", "work", 5), Decision::Ask);
        assert_eq!(mine.decide(Some("trusted"), "dave", "ask", 5), Decision::Ask);
        // a lead decides again: the hold lifts
        let mut next = pr.clone();
        next.propose("o/r", &p, "priya", "grant", json!({"login": "dave", "role": "trusted"}), &key_of, 6).unwrap();
        let out = mine.refresh("o/r", "sam", vec![next.chain.clone()], &key_of, &|_| Some(0), &|_| true, 6);
        assert!(mine.held.is_empty(), "{out:?}");
        let _ = d;
    }

    #[test]
    fn a_lead_on_a_new_machine_rekeys_and_everyone_including_newcomers_follows() {
        let (k, _, m) = keys();
        let key_of = |l: &str| m.get(l).cloned();
        let mut lead = Roles::default();
        lead.propose("o/r", &k, "kesav", "genesis", json!({"leads": ["kesav"]}), &key_of, 1).unwrap();
        lead.propose("o/r", &k, "kesav", "grant", json!({"login": "dave", "role": "trusted"}), &key_of, 2).unwrap();
        assert!(lead.policy.keys.contains_key("dave"), "a lead's grant records the key");
        let mut mine = Roles::default();
        mine.refresh("o/r", "sam", vec![lead.chain.clone()], &key_of, &|_| Some(0), &|_| true, 3);
        assert_eq!(mine.policy.v, 2);
        // kesav's new laptop: the board now pins a new key
        let k2 = StaticSecret::from([9; 32]);
        let pub2 = crate::teamcrypto::sign_pub(&k2);
        let mut m2 = m.clone();
        m2.insert("kesav".to_string(), pub2.clone());
        let key2 = |l: &str| m2.get(l).cloned();
        assert!(lead.needs_rekey("kesav", &pub2));
        // a change signed with the new key, without a rekey first, doesn't check
        let unkeyed = Version { v: 3, prev: lead.policy.head.clone(), kind: "grant".into(), by: "kesav".into(), at: 4,
                                body: json!({"login": "eve", "role": "trusted"}), cosign: vec![], sig: String::new() };
        let mut bad = lead.chain.clone();
        bad.push(policy::sign("o/r", &k2, unkeyed));
        mine.refresh("o/r", "sam", vec![bad], &key2, &|_| Some(0), &|_| true, 4);
        assert_eq!(mine.policy.v, 2);
        // rekey signed with the new key: only when the host vouches for kesav
        let rk = Version { v: 3, prev: lead.policy.head.clone(), kind: "rekey".into(), by: "kesav".into(), at: 5,
                           body: json!({"login": "kesav", "key": pub2}), cosign: vec![], sig: String::new() };
        let mut chain = lead.chain.clone();
        chain.push(policy::sign("o/r", &k2, rk));
        let mut unvouched = mine.clone();
        unvouched.refresh("o/r", "sam", vec![chain.clone()], &key2, &|_| Some(0), &|_| false, 5);
        assert_eq!(unvouched.policy.v, 2);
        let mut after = mine.clone();
        after.chain = chain.clone();
        after.policy = policy::walk_known("o/r", &chain, None, &key2, &|_| None, &|_| true, &[], &Default::default());
        assert_eq!(after.policy.v, 3, "{:?}", after.policy.frozen);
        after.propose("o/r", &k2, "kesav", "grant", json!({"login": "eve", "role": "trusted"}), &key2, 6).unwrap();
        // someone new, after a restart, and the one who'd seen it all: the same answer
        let mut fresh = Roles::default();
        fresh.refresh("o/r", "zoe", vec![after.chain.clone()], &key2, &|_| Some(0), &|_| true, 7);
        mine.refresh("o/r", "sam", vec![after.chain.clone()], &key2, &|_| Some(0), &|_| true, 7);
        for r in [&fresh, &mine] {
            assert_eq!(r.policy.v, 4, "{:?}", r.policy.frozen);
            assert_eq!(r.policy.role("eve").name, "trusted");
            assert_eq!(r.policy.keys.get("kesav"), Some(&pub2));
        }
    }

    #[test]
    fn only_you_or_a_lead_change_your_key() {
        let (k, d, m) = keys();
        let key_of = |l: &str| m.get(l).cloned();
        let mut r = Roles::default();
        r.propose("o/r", &k, "kesav", "genesis", json!({"leads": ["kesav"]}), &key_of, 1).unwrap();
        r.propose("o/r", &k, "kesav", "grant", json!({"login": "dave", "role": "maintainer"}), &key_of, 2).unwrap();
        r.propose("o/r", &k, "kesav", "grant", json!({"login": "eve", "role": "member"}), &key_of, 3).unwrap();
        // dave (not a lead) can't move eve's key, nor kesav's
        let mut d1 = r.clone();
        assert!(d1.propose("o/r", &d, "dave", "rekey", json!({"login": "eve", "key": "x"}), &key_of, 4).is_err());
        assert!(d1.propose("o/r", &d, "dave", "rekey", json!({"login": "kesav", "key": "x"}), &key_of, 4).is_err());
        // dave moves his own key with his old one; a lead moves eve's
        d1.propose("o/r", &d, "dave", "rekey", json!({"login": "dave", "key": "newdave"}), &key_of, 4).unwrap();
        r.propose("o/r", &k, "kesav", "rekey", json!({"login": "eve", "key": "neweve"}), &key_of, 4).unwrap();
        assert_eq!(r.policy.keys.get("eve").map(String::as_str), Some("neweve"));
    }

    #[test]
    fn a_stop_makes_them_a_viewer_and_one_stolen_lead_key_cant_stop_the_others() {
        let (k, d, mut m) = keys();
        let p = StaticSecret::from([3; 32]);
        m.insert("priya".to_string(), crate::teamcrypto::sign_pub(&p));
        let key_of = |l: &str| m.get(l).cloned();
        let mut r = Roles::default();
        r.propose("o/r", &k, "kesav", "genesis", json!({"leads": ["kesav", "priya"]}), &key_of, 1).unwrap();
        r.propose("o/r", &k, "kesav", "grant", json!({"login": "dave", "role": "trusted"}), &key_of, 2).unwrap();
        // stopping a member: one lead is enough; their signatures stop counting
        r.propose("o/r", &k, "kesav", "stop", json!({"login": "dave"}), &key_of, 3).unwrap();
        assert_eq!(r.policy.role("dave").name, "viewer");
        assert!(matches!(r.decide(Some("trusted"), "dave", "work", 3), Decision::Deny(_)));
        assert!(r.clone().propose("o/r", &d, "dave", "rekey", json!({"login": "dave", "key": "x"}), &key_of, 4).is_err());
        // the same lead lifts it only after a day; another lead at once
        assert!(r.clone().propose("o/r", &k, "kesav", "unstop", json!({"login": "dave"}), &key_of, 100).is_err());
        let mut later = r.clone();
        later.propose("o/r", &k, "kesav", "unstop", json!({"login": "dave"}), &key_of, 3 + 86_400).unwrap();
        r.propose("o/r", &p, "priya", "unstop", json!({"login": "dave"}), &key_of, 5).unwrap();
        assert_eq!(r.policy.role("dave").name, "trusted");
        // kesav alone can't stop priya: it waits for another lead, and there is none besides her
        assert!(r.propose("o/r", &k, "kesav", "stop", json!({"login": "priya"}), &key_of, 6).is_err());
        assert!(r.policy.is_lead("priya"));
    }

    #[test]
    fn widening_a_role_turns_your_auto_accept_back_off() {
        let (k, _, m) = keys();
        let key_of = |l: &str| m.get(l).cloned();
        let mut lead = Roles::default();
        lead.propose("o/r", &k, "kesav", "genesis", json!({"leads": ["kesav"]}), &key_of, 1).unwrap();
        let role = json!({"name": "builder", "actions": ["see", "chat", "ask", "work", "auto-accept"], "read": ["**"], "write": ["src/**"]});
        lead.propose("o/r", &k, "kesav", "define-role", json!({"role": role}), &key_of, 2).unwrap();
        lead.propose("o/r", &k, "kesav", "grant", json!({"login": "dave", "role": "builder"}), &key_of, 3).unwrap();
        let mut mine = Roles::default();
        mine.refresh("o/r", "sam", vec![lead.chain.clone()], &key_of, &|_| Some(0), &|_| true, 4);
        mine.limits.insert("dave".into(), Limit { auto_accept: true, ..Default::default() });
        assert_eq!(mine.decide(None, "dave", "work", 4), Decision::Auto);
        let wider = json!({"name": "builder", "actions": ["see", "chat", "ask", "work", "auto-accept", "run"], "read": ["**"], "write": ["**"]});
        lead.propose("o/r", &k, "kesav", "define-role", json!({"role": wider}), &key_of, 5).unwrap();
        let out = mine.refresh("o/r", "sam", vec![lead.chain.clone()], &key_of, &|_| Some(0), &|_| true, 6);
        assert!(out.iter().any(|l| l.contains("asks you again")), "{out:?}");
        assert_eq!(mine.decide(None, "dave", "work", 6), Decision::Ask);
    }

    #[test]
    fn never_paths_bind_leads_and_grants_run_out() {
        let (k, _, m) = keys();
        let key_of = |l: &str| m.get(l).cloned();
        let mut r = Roles::default();
        r.propose("o/r", &k, "kesav", "genesis", json!({"leads": ["kesav"]}), &key_of, 1).unwrap();
        r.propose("o/r", &k, "kesav", "never", json!({"paths": ["infra/prod/**"]}), &key_of, 2).unwrap();
        assert!(!r.policy.may("kesav", "write", "infra/prod/db.tf", None), "even a lead");
        assert!(r.policy.may("kesav", "write", "infra/dev/db.tf", None));
        r.propose("o/r", &k, "kesav", "grant", json!({"login": "dave", "role": "maintainer", "until": 1000}), &key_of, 3).unwrap();
        assert!(matches!(r.decide(None, "dave", "run", 999), Decision::Auto));
        let late = r.decide(None, "dave", "run", 1000);
        assert!(matches!(&late, Decision::Deny(w) if w.contains("run out")), "{late:?}");
        // a grant without an end date clears it
        r.propose("o/r", &k, "kesav", "grant", json!({"login": "dave", "role": "maintainer"}), &key_of, 4).unwrap();
        assert!(matches!(r.decide(None, "dave", "run", 5000), Decision::Auto));
        // the non-lead can't set never-paths
        let d = StaticSecret::from([2; 32]);
        assert!(r.clone().propose("o/r", &d, "dave", "never", json!({"paths": []}), &key_of, 5).is_err());
    }
}
