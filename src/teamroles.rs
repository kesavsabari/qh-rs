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

#[derive(Default)]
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
        let mut r = Roles { chain, pin, reroots, off: v["off"].as_bool().unwrap_or(false), limits, ..Default::default() };
        // the saved chain is checked again (with teammates' pinned keys) at the first board read;
        // until then `decide` runs nothing on its own
        r
    }

    pub fn save(&self, repo: &str) {
        let p = file("team-policy", repo);
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
        let _ = std::fs::write(&p, json!({"chain": self.chain, "pin": self.pin, "reroots": self.reroots, "off": self.off}).to_string());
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
        let p = policy::best(repo, &cands, known.as_deref(), pin.as_deref(), key_of, seen_days, &self.reroots);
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
        for v in &p.lost {
            self.tell(format!("lost {}", policy::hash(repo, v)), format!(
                "team roles: {}'s change ({}) crossed with another and was dropped; they can make it again", v.by, v.kind), &mut out);
        }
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
        let team = self.policy.allowed(login, action, self.limits.get(login), self.stale(now));
        combine(action, today, team)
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
        let v = Version {
            v: self.policy.v + 1, prev: if genesis { String::new() } else { self.policy.head.clone() },
            kind: kind.into(), by: me.into(), at: now, body, cosign: vec![], sig: String::new(),
        };
        let v = policy::sign(repo, secret, v);
        let mut chain = self.chain.clone();
        chain.push(v);
        let p = policy::walk(repo, &chain, None, key_of, &|_| None, &self.reroots);
        if let Some(why) = p.frozen {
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
    out.truncate(8);
    out
}

/// One audit line: every allow, ask and deny about a teammate, with the reason (last 5,000 kept).
pub fn audit(repo: &str, login: &str, action: &str, what: &str, d: &Decision) {
    let p = file("team-audit", repo);
    let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
    let (word, why) = match d { Decision::Auto => ("allow", String::new()), Decision::Ask => ("ask", String::new()), Decision::Deny(w) => ("deny", w.clone()) };
    let line = format!("{}  {login}  {action}  {}  {word}  {why}\n", stamp(), what.replace('\n', " ").chars().take(80).collect::<String>());
    let mut body = std::fs::read_to_string(&p).unwrap_or_default();
    body.push_str(&line);
    let lines: Vec<&str> = body.lines().collect();
    let keep = if lines.len() > 5000 { lines[lines.len() - 5000..].join("\n") + "\n" } else { body.clone() };
    let _ = std::fs::write(&p, keep);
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
}
