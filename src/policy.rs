//! Signed, append-only team policy chain and local permission evaluator.
//!
//! Each machine walks the signed version chain on its own using pure logic
//! (no I/O, no git, no clock reads). Built-in and custom roles define what a
//! member may do, and a local `Limit` can narrow those rights on this machine.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use x25519_dalek::StaticSecret;

/// Every action name recognized by roles and limits.
/// `see` is presence (who's online, session names); `transcripts` is reading their chats.
/// `web` is fetching pages and browsing in the work they send you.
pub const ACTIONS: [&str; 14] = [
    "see", "transcripts", "chat", "ask", "ask-auto", "work", "run", "web",
    "auto-accept", "handover", "promise", "invite", "remove", "grant",
];

/// Paths that no role or local limit may ever allow.
pub const ALWAYS_OFF: &[&str] = &[
    ".env*", "**/.env*", "*.pem", "**/*.pem", "*.key", "**/*.key",
    "id_rsa*", "**/id_rsa*", ".git/**",
];

/// A named set of allowed actions and project-relative path globs.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Role {
    pub name: String,
    pub actions: Vec<String>,
    pub read: Vec<String>,
    pub write: Vec<String>,
    #[serde(default)] pub grant_up_to: Option<String>,
    #[serde(default)] pub about: String,
    /// most their work may cost you, in USD: (per request, per day). None = no cap of the role's.
    #[serde(default)] pub spend: Option<(f64, f64)>,
    /// which of your tabs they may send work to (globs on the tab name); empty = any
    #[serde(default)] pub sessions: Vec<String>,
}

/// One signed entry in the append-only policy chain.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Version {
    pub v: u64,
    pub prev: String,
    pub kind: String,
    pub by: String,
    pub at: u64,
    pub body: Value,
    #[serde(default)] pub cosign: Vec<Cosign>,
    pub sig: String,
}

/// An additional signature over the same canonical bytes, used for reroot.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cosign {
    pub by: String,
    pub sig: String,
}

/// Outcome of checking whether a member may perform an action.
#[derive(Clone, Debug, PartialEq)]
pub enum Decision { Deny(String), Ask, Auto }

/// Local narrowing rules on this machine; can only restrict, never widen a role.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Limit {
    #[serde(default)] pub deny: Vec<String>,
    #[serde(default)] pub read: Option<Vec<String>>,
    #[serde(default)] pub write: Option<Vec<String>>,
    #[serde(default)] pub deny_read: Vec<String>,
    #[serde(default)] pub deny_write: Vec<String>,
    #[serde(default)] pub auto_accept: bool,
}

/// The state obtained by walking a policy chain.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Policy {
    pub head: String,
    pub v: u64,
    pub genesis: String,
    pub roles: BTreeMap<String, String>,
    pub custom: BTreeMap<String, Role>,
    pub frozen: Option<String>,
    pub pending_reroot: Option<(String, Vec<String>)>,
    pub lost: Vec<Version>,
    /// signing keys as the chain holds them (login -> key). Old versions are checked with the key
    /// the chain held then, so a teammate on a new machine (a new key) doesn't break history.
    pub keys: BTreeMap<String, String>,
    /// people a lead stopped (a suspected stolen key): login -> (by, at). They count as viewer and
    /// their signatures aren't taken until a lead lifts it.
    pub stopped: BTreeMap<String, (String, u64)>,
    /// paths no role may read or write, leads included (set by a lead with `never`)
    pub never: Vec<String>,
    /// grants that lapse: login -> unix seconds; after it they count as member
    pub expires: BTreeMap<String, u64>,
}

/// Return the five built-in roles in ascending order of privilege.
pub fn builtins() -> Vec<Role> {
    let mk = |name: &str, actions: &[&str], rw: bool, up: Option<&str>, about: &str| Role {
        name: name.into(),
        actions: actions.iter().map(|s| (*s).into()).collect(),
        read: if rw { vec!["**".into()] } else { vec![] },
        write: if rw { vec!["**".into()] } else { vec![] },
        grant_up_to: up.map(Into::into),
        about: about.into(),
        spend: None,
        sessions: vec![],
    };
    vec![
        mk("viewer", &["see", "transcripts", "chat"], false, None, "Can watch and chat, with no file access."),
        mk("member", &["see", "transcripts", "chat", "ask", "work", "web", "handover"], true, None,
           "Default teammate: can ask, send work for approval, and hand over."),
        mk("trusted", &["see", "transcripts", "chat", "ask", "ask-auto", "work", "web", "handover", "promise"], true, None,
           "Trusted teammate: questions are answered automatically and can make promises."),
        mk("maintainer", &[
            "see", "transcripts", "chat", "ask", "ask-auto", "work", "run", "web",
            "auto-accept", "handover", "promise", "invite", "grant",
        ], true, Some("trusted"),
           "Can run commands, auto-accept work, invite people, and grant up to trusted."),
        mk("lead", &ACTIONS, true, None, "Full control over the team and its policy."),
    ]
}

fn builtin_by_name(name: &str) -> Option<Role> {
    builtins().into_iter().find(|r| r.name == name)
}

fn is_builtin_name(name: &str) -> bool {
    matches!(name, "viewer" | "member" | "trusted" | "maintainer" | "lead")
}

/// Produce deterministic bytes for signing and hashing a policy version.
///
/// Omits `sig` and `cosign`, sorts object keys recursively, and emits no whitespace.
pub fn canonical(repo: &str, v: &Version) -> Vec<u8> {
    let mut out = format!("qh policy v1\n{repo}\n{{\"at\":{},\"body\":", v.at);
    write_canonical_json(&v.body, &mut out);
    out.push_str(",\"by\":");
    write_json_str(&v.by, &mut out);
    out.push_str(",\"kind\":");
    write_json_str(&v.kind, &mut out);
    out.push_str(",\"prev\":");
    write_json_str(&v.prev, &mut out);
    out.push_str(",\"v\":");
    out.push_str(&v.v.to_string());
    out.push('}');
    out.into_bytes()
}

fn write_json_str(s: &str, out: &mut String) {
    if let Ok(encoded) = serde_json::to_string(s) {
        out.push_str(&encoded);
    }
}

fn write_canonical_json(val: &Value, out: &mut String) {
    match val {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_json_str(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 { out.push(','); }
                write_canonical_json(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 { out.push(','); }
                write_json_str(k.as_str(), out);
                out.push(':');
                if let Some(v) = map.get(k.as_str()) {
                    write_canonical_json(v, out);
                }
            }
            out.push('}');
        }
    }
}

/// Lowercase hex SHA-256 of a version's canonical bytes.
pub fn hash(repo: &str, v: &Version) -> String {
    let bytes = canonical(repo, v);
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    digest.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Sign a version with `secret` under purpose `"policy"` and store the signature in `sig`.
pub fn sign(repo: &str, secret: &StaticSecret, mut v: Version) -> Version {
    v.sig = crate::teamcrypto::sign_bytes(secret, "policy", &canonical(repo, &v));
    v
}

/// Append a cosignature over `v`'s canonical bytes for `login`.
pub fn cosign(repo: &str, secret: &StaticSecret, login: &str, v: &mut Version) {
    let sig = crate::teamcrypto::sign_bytes(secret, "policy", &canonical(repo, v));
    v.cosign.push(Cosign { by: login.to_string(), sig });
}

fn non_empty_str<'a>(body: &'a Value, field: &str) -> Option<&'a str> {
    body.get(field).and_then(|v| v.as_str()).filter(|s| !s.is_empty())
}

fn parse_leads(body: &Value) -> Option<Vec<String>> {
    let arr = body.get("leads")?.as_array()?;
    if arr.is_empty() { return None; }
    let mut leads = Vec::with_capacity(arr.len());
    for item in arr {
        leads.push(item.as_str().filter(|s| !s.is_empty())?.to_string());
    }
    Some(leads)
}

fn role_has_action(role: &Role, action: &str) -> bool {
    role.actions.iter().any(|a| a == action)
}

fn actions_subset(sub: &Role, sup: &Role) -> bool {
    sub.actions.iter().all(|a| role_has_action(sup, a))
}

fn is_valid_custom_role_name(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// The key to check `login`'s signature with: the one the chain holds, else the pinned one.
fn key_for(policy: &Policy, key_of: &dyn Fn(&str) -> Option<String>, login: &str) -> Option<String> {
    policy.keys.get(login).cloned().or_else(|| key_of(login))
}

fn verify_sig(
    key: Option<String>,
    login: &str,
    sig: &str,
    canon: &[u8],
    what: &str,
) -> Result<(), String> {
    match key {
        Some(pk) if crate::teamcrypto::signed_by(&pk, sig, "policy", canon) => Ok(()),
        Some(_) => Err(format!("{what} isn't signed by {login}")),
        None => Err(format!("{what} signer {login} has no known key")),
    }
}

/// With two or more leads, granting lead, or a role that runs commands with no one's yes,
/// takes two leads (one stolen key can't hand out the keys to every machine).
fn needs_second_lead(policy: &Policy, role_name: &str) -> bool {
    if policy.leads().len() < 2 {
        return false;
    }
    role_name == "lead" || policy.find_role(role_name).is_some_and(|r| {
        r.actions.iter().any(|a| a == "run") && r.actions.iter().any(|a| a == "auto-accept")
    })
}

/// A cosign by an active lead other than those in `not`, with a good signature.
fn other_lead_cosigned(policy: &Policy, ver: &Version, canon: &[u8], key_of: &dyn Fn(&str) -> Option<String>,
                       checked: bool, not: &[&str]) -> bool {
    ver.cosign.iter().any(|cs| {
        policy.is_lead(&cs.by) && !not.contains(&cs.by.as_str())
            && (checked || verify_sig(key_for(policy, key_of, &cs.by), &cs.by, &cs.sig, canon, "").is_ok())
    })
}

fn is_trusted_or_above(policy: &Policy, login: &str) -> bool {
    let role = policy.role(login);
    builtin_by_name("trusted").map_or(false, |tr| actions_subset(&tr, &role))
}

/// Verify and apply a policy chain from version 1 onward.
///
/// Stops at the first invalid version, keeping the last valid state and recording
/// a plain-language reason in `frozen`.
#[allow(dead_code)] // the plain form; the app uses walk_known
pub fn walk(
    repo: &str,
    chain: &[Version],
    pinned_genesis: Option<&str>,
    key_of: &dyn Fn(&str) -> Option<String>,
    lead_seen_days_ago: &dyn Fn(&str) -> Option<u64>,
    accepted_reroots: &[String],
) -> Policy {
    walk_known(repo, chain, pinned_genesis, key_of, lead_seen_days_ago, &|_| false, accepted_reroots, &BTreeSet::new())
}

/// Like `walk`, but versions in `known` (hashes this machine already checked) aren't checked
/// again against today's keys or today's "lead last seen": a lead on a new machine has a new key,
/// and a lead who comes back after a reroot must not undo it. The hash chain still has to hold.
/// `host_admin(login)`: the git host says they're a repo admin (lets one rekey themselves).
#[allow(clippy::too_many_arguments)]
pub fn walk_known(
    repo: &str,
    chain: &[Version],
    pinned_genesis: Option<&str>,
    key_of: &dyn Fn(&str) -> Option<String>,
    lead_seen_days_ago: &dyn Fn(&str) -> Option<u64>,
    host_admin: &dyn Fn(&str) -> bool,
    accepted_reroots: &[String],
    known: &BTreeSet<String>,
) -> Policy {
    let mut policy = Policy::default();
    let Some(first) = chain.first() else { return policy; };

    let freeze = |p: &mut Policy, msg: String| -> Policy {
        p.frozen = Some(msg);
        p.clone()
    };
    let gen_hash = hash(repo, first);
    if pinned_genesis.map_or(false, |pin| gen_hash != pin) {
        return freeze(&mut policy, "the team's first policy differs from the one you pinned".into());
    }
    if first.kind != "genesis" { return freeze(&mut policy, "version 1 must be genesis".into()); }
    if first.v != 1 { return freeze(&mut policy, format!("version 1 has wrong number {}", first.v)); }
    if !first.prev.is_empty() { return freeze(&mut policy, "version 1 must not name a previous version".into()); }
    let Some(gen_leads) = parse_leads(&first.body) else {
        return freeze(&mut policy, "version 1 has no valid leads".into());
    };
    if !gen_leads.iter().any(|l| l == &first.by) {
        return freeze(&mut policy, format!("version 1 signer {} isn't in leads", first.by));
    }
    // keys the genesis lists for its leads (the pinned genesis is the anchor for them)
    if let Some(m) = first.body.get("keys").and_then(|k| k.as_object()) {
        for (l, k) in m {
            if let (true, Some(k)) = (gen_leads.contains(l), k.as_str().filter(|k| !k.is_empty())) {
                policy.keys.insert(l.clone(), k.to_string());
            }
        }
    }
    let first_key = key_for(&policy, key_of, &first.by);
    if !known.contains(&gen_hash) {
        if let Err(e) = verify_sig(first_key.clone(), &first.by, &first.sig, &canonical(repo, first), "version 1") {
            return freeze(&mut policy, e);
        }
    }
    if let Some(k) = first_key {
        policy.keys.entry(first.by.clone()).or_insert(k);
    }

    policy.head = gen_hash.clone();
    policy.v = 1;
    policy.genesis = gen_hash;
    for lead in gen_leads {
        policy.roles.insert(lead, "lead".into());
    }

    for ver in &chain[1..] {
        if ver.v != policy.v + 1 {
            policy.frozen = Some(format!(
                "version {} has wrong version number (expected {})",
                ver.v, policy.v + 1
            ));
            break;
        }
        if ver.prev != policy.head {
            policy.frozen = Some(format!("version {} names the wrong previous version", ver.v));
            break;
        }
        let canon = canonical(repo, ver);
        let ver_hash = hash(repo, ver);
        let checked = known.contains(&ver_hash);
        let by_key = key_for(&policy, key_of, &ver.by);
        if !checked {
            if let Err(e) = verify_sig(by_key.clone(), &ver.by, &ver.sig, &canon, &format!("version {}", ver.v)) {
                // a teammate on a new machine may move themselves to the new key if the host
                // vouches they're a repo admin; the version must be signed with that new key
                let new_key = non_empty_str(&ver.body, "key").map(str::to_string);
                let self_rekey = ver.kind == "rekey" && non_empty_str(&ver.body, "login") == Some(ver.by.as_str())
                    && host_admin(&ver.by)
                    && verify_sig(new_key, &ver.by, &ver.sig, &canon, "").is_ok();
                if !self_rekey {
                    policy.frozen = Some(e);
                    break;
                }
            }
        }
        if policy.stopped.contains_key(&ver.by) {
            policy.frozen = Some(format!("version {} is by {}, who a lead stopped", ver.v, ver.by));
            break;
        }
        // first signature of someone the chain has no key for: remember the key it was checked with
        if let (false, Some(k)) = (policy.keys.contains_key(&ver.by), by_key) {
            if ver.kind != "rekey" {
                policy.keys.insert(ver.by.clone(), k);
            }
        }
        match ver.kind.as_str() {
            "grant" => {
                let (Some(target), Some(role_name)) = (
                    non_empty_str(&ver.body, "login"),
                    non_empty_str(&ver.body, "role"),
                ) else {
                    policy.frozen = Some(format!("version {} grant is missing login or role", ver.v));
                    break;
                };
                if let Err(e) = check_grant(&policy, &ver.by, target, role_name, ver.v) {
                    policy.frozen = Some(e);
                    break;
                }
                if needs_second_lead(&policy, role_name)
                    && !other_lead_cosigned(&policy, ver, &canon, key_of, checked, &[&ver.by, target])
                {
                    policy.frozen = Some(format!("version {}: giving {target} {role_name} needs a second lead's yes", ver.v));
                    break;
                }
                // a lead may record the grantee's key (only leads: a key set by someone else could be
                // used to forge that person's cosign); a key already held changes only by rekey
                if let Some(k) = non_empty_str(&ver.body, "key") {
                    if policy.is_lead(&ver.by) && !policy.keys.contains_key(target) {
                        policy.keys.insert(target.to_string(), k.to_string());
                    }
                }
                policy.roles.insert(target.to_string(), role_name.to_string());
                match ver.body.get("until").and_then(Value::as_u64) {
                    Some(u) => { policy.expires.insert(target.to_string(), u); }
                    None => { policy.expires.remove(target); }
                }
            }
            "never" => {
                if !policy.is_lead(&ver.by) {
                    policy.frozen = Some(format!("{} isn't a lead and can't set never-paths", ver.by));
                    break;
                }
                let Some(paths) = ver.body.get("paths").and_then(Value::as_array)
                    .and_then(|a| a.iter().map(|p| p.as_str().filter(|p| !p.is_empty() && p.len() <= 200).map(String::from)).collect::<Option<Vec<_>>>())
                    .filter(|p| p.len() <= 100) else {
                    policy.frozen = Some(format!("version {} never-paths aren't a list of paths", ver.v));
                    break;
                };
                policy.never = paths;
            }
            "stop" | "unstop" => {
                let Some(target) = non_empty_str(&ver.body, "login") else {
                    policy.frozen = Some(format!("version {} {} is missing a login", ver.v, ver.kind));
                    break;
                };
                if !policy.is_lead(&ver.by) || target == ver.by {
                    policy.frozen = Some(format!("{} can't {} {target}", ver.by, ver.kind));
                    break;
                }
                if ver.kind == "stop" {
                    // stopping a lead takes two leads: one stolen lead key can't stop all the others
                    if policy.is_lead(target) && !other_lead_cosigned(&policy, ver, &canon, key_of, checked, &[&ver.by, target]) {
                        policy.frozen = Some(format!("version {}: stopping lead {target} needs a second lead's yes", ver.v));
                        break;
                    }
                    policy.stopped.insert(target.to_string(), (ver.by.clone(), ver.at));
                } else {
                    let Some((who, at)) = policy.stopped.get(target).cloned() else {
                        policy.frozen = Some(format!("version {}: {target} isn't stopped", ver.v));
                        break;
                    };
                    // a different lead, or the same one after a day (a mistake shouldn't be undone in a rush)
                    if who == ver.by && ver.at < at.saturating_add(86_400) {
                        policy.frozen = Some(format!("version {}: {} can lift their own stop on {target} after 24 hours, or another lead can", ver.v, ver.by));
                        break;
                    }
                    policy.stopped.remove(target);
                }
            }
            "rekey" => {
                let (Some(target), Some(key)) = (non_empty_str(&ver.body, "login"), non_empty_str(&ver.body, "key")) else {
                    policy.frozen = Some(format!("version {} rekey is missing login or key", ver.v));
                    break;
                };
                // yourself (signed with your old key, or the new one if the host vouches), or a lead
                // for someone else; only a lead touches a lead
                if target != ver.by && !policy.is_lead(&ver.by) {
                    policy.frozen = Some(format!("{} can't change {target}'s key", ver.by));
                    break;
                }
                policy.keys.insert(target.to_string(), key.to_string());
            }
            "revoke" => {
                let Some(target) = non_empty_str(&ver.body, "login") else {
                    policy.frozen = Some(format!("version {} revoke is missing a login", ver.v));
                    break;
                };
                if let Err(e) = check_grant(&policy, &ver.by, target, "member", ver.v) {
                    policy.frozen = Some(e);
                    break;
                }
                policy.roles.remove(target);
                policy.expires.remove(target);
            }
            "define-role" => {
                if !policy.is_lead(&ver.by) {
                    policy.frozen = Some(format!("{} isn't a lead and can't define roles", ver.by));
                    break;
                }
                let Some(role_val) = ver.body.get("role") else {
                    policy.frozen = Some(format!("version {} define-role is missing role", ver.v));
                    break;
                };
                let Ok(role) = serde_json::from_value::<Role>(role_val.clone()) else {
                    policy.frozen = Some(format!("version {} has an invalid role definition", ver.v));
                    break;
                };
                if is_builtin_name(&role.name) {
                    policy.frozen = Some(format!("can't redefine built-in role {}", role.name));
                    break;
                }
                if !is_valid_custom_role_name(&role.name) {
                    policy.frozen = Some(format!("role name '{}' isn't allowed", role.name));
                    break;
                }
                if let Some(bad) = role.actions.iter().find(|a| !ACTIONS.contains(&a.as_str())) {
                    policy.frozen = Some(format!("role {} names unknown action {bad}", role.name));
                    break;
                }
                policy.custom.insert(role.name.clone(), role);
            }
            "delete-role" => {
                if !policy.is_lead(&ver.by) {
                    policy.frozen = Some(format!("{} isn't a lead and can't delete roles", ver.by));
                    break;
                }
                let Some(name) = non_empty_str(&ver.body, "name") else {
                    policy.frozen = Some(format!("version {} delete-role is missing name", ver.v));
                    break;
                };
                if is_builtin_name(name) {
                    policy.frozen = Some(format!("can't delete built-in role {name}"));
                    break;
                }
                if !policy.custom.contains_key(name) {
                    policy.frozen = Some(format!("custom role {name} doesn't exist"));
                    break;
                }
                policy.custom.remove(name);
                policy.roles.retain(|_, r| r != name);
            }
            "reroot" => {
                let Some(new_leads) = parse_leads(&ver.body) else {
                    policy.frozen = Some(format!("version {} reroot has no valid leads", ver.v));
                    break;
                };
                let what = format!("version {} cosign", ver.v);
                if let Some(err) = (!checked).then_some(()).and_then(|_| ver
                    .cosign
                    .iter()
                    .find_map(|cs| verify_sig(key_for(&policy, key_of, &cs.by), &cs.by, &cs.sig, &canon, &what).err()))
                {
                    policy.frozen = Some(err);
                    break;
                }

                let mut trusted: BTreeSet<&str> = BTreeSet::new();
                if is_trusted_or_above(&policy, &ver.by) {
                    trusted.insert(&ver.by);
                }
                for cs in &ver.cosign {
                    if is_trusted_or_above(&policy, &cs.by) {
                        trusted.insert(&cs.by);
                    }
                }
                if trusted.len() < 2 {
                    policy.frozen = Some(format!("version {} reroot needs at least 2 trusted signers", ver.v));
                    break;
                }

                if let Some((lead, days)) = (!checked).then(|| policy.leads()).unwrap_or_default()
                    .into_iter()
                    .filter_map(|l| lead_seen_days_ago(&l).filter(|&d| d < 14).map(|d| (l, d)))
                    .next()
                {
                    policy.frozen = Some(format!("can't reroot while lead {lead} was seen {days} days ago"));
                    break;
                }

                if !accepted_reroots.iter().any(|h| h == &ver_hash) {
                    policy.pending_reroot = Some((ver_hash, new_leads));
                    policy.frozen = None;
                    break;
                }

                policy.roles.retain(|_, r| r != "lead");
                for lead in new_leads {
                    policy.roles.insert(lead, "lead".into());
                }
            }
            other => {
                policy.frozen = Some(format!("version {} has unknown kind '{other}'", ver.v));
                break;
            }
        }

        policy.head = ver_hash;
        policy.v = ver.v;
    }

    policy
}

fn check_grant(policy: &Policy, by: &str, target: &str, new_role_name: &str, v: u64) -> Result<(), String> {
    if by == target {
        return Err(format!("{by} can't change their own role"));
    }
    let actor_role = policy.role(by);
    if !role_has_action(&actor_role, "grant") {
        return Err(format!("{by} can't grant roles"));
    }
    let Some(new_role) = policy.find_role(new_role_name) else {
        return Err(format!("version {v} names unknown role {new_role_name}"));
    };
    if (policy.is_lead(target) || new_role_name == "lead") && !policy.is_lead(by) {
        return Err(format!("{by} can't change or grant lead"));
    }
    if let Some(ref ceiling_name) = actor_role.grant_up_to {
        let Some(ceiling) = policy.find_role(ceiling_name) else {
            return Err(format!("{by}'s grant ceiling {ceiling_name} doesn't exist"));
        };
        let target_role = policy.role(target);
        if !actions_subset(&target_role, &ceiling) {
            return Err(format!("{by} can't change {target}'s role {}", target_role.name));
        }
        if !actions_subset(&new_role, &ceiling) {
            return Err(format!("{by} can't grant {new_role_name}"));
        }
    }
    Ok(())
}

/// Pick the winning policy from several candidate chains published by teammates.
///
/// Drops candidates that froze unless all froze, detects rewrites against `known_head`,
/// breaks equal-length ties by lower hash at the first differing version, and puts
/// losing-branch versions past the common prefix into `lost`.
#[allow(dead_code)] // the plain form; the app uses best_known
pub fn best(
    repo: &str,
    chains: &[Vec<Version>],
    known_head: Option<&str>,
    pinned_genesis: Option<&str>,
    key_of: &dyn Fn(&str) -> Option<String>,
    lead_seen_days_ago: &dyn Fn(&str) -> Option<u64>,
    accepted_reroots: &[String],
) -> Policy {
    best_known(repo, chains, known_head, pinned_genesis, key_of, lead_seen_days_ago, &|_| false, accepted_reroots, &BTreeSet::new())
}

/// `best` with the hashes this machine already checked (see `walk_known`).
#[allow(clippy::too_many_arguments)]
pub fn best_known(
    repo: &str,
    chains: &[Vec<Version>],
    known_head: Option<&str>,
    pinned_genesis: Option<&str>,
    key_of: &dyn Fn(&str) -> Option<String>,
    lead_seen_days_ago: &dyn Fn(&str) -> Option<u64>,
    host_admin: &dyn Fn(&str) -> bool,
    accepted_reroots: &[String],
    known: &BTreeSet<String>,
) -> Policy {
    if chains.is_empty() {
        return Policy::default();
    }

    struct Cand<'a> {
        chain: &'a [Version],
        hashes: Vec<String>,
        policy: Policy,
    }

    let (mut good, mut frozen): (Vec<Cand<'_>>, Vec<Cand<'_>>) = (Vec::new(), Vec::new());
    for chain in chains {
        let policy = walk_known(repo, chain, pinned_genesis, key_of, lead_seen_days_ago, host_admin, accepted_reroots, known);
        let hashes = chain.iter().map(|v| hash(repo, v)).collect();
        let cand = Cand { chain, hashes, policy };
        if cand.policy.frozen.is_some() { frozen.push(cand); } else { good.push(cand); }
    }

    if good.is_empty() {
        let mut best_idx = 0;
        for i in 1..frozen.len() {
            if frozen[i].policy.v > frozen[best_idx].policy.v { best_idx = i; }
        }
        return frozen.swap_remove(best_idx).policy;
    }

    if let Some(kh) = known_head.filter(|h| !h.is_empty()) {
        let found = good.iter().any(|c| {
            let applied = (c.policy.v as usize).min(c.hashes.len());
            c.hashes[..applied].iter().any(|h| h == kh)
        });
        if !found {
            return Policy {
                frozen: Some("the policy history was rewritten".into()),
                ..Policy::default()
            };
        }
    }

    let mut winner_idx = 0;
    for i in 1..good.len() {
        let (a, b) = (&good[winner_idx], &good[i]);
        let b_wins = if b.policy.v != a.policy.v {
            b.policy.v > a.policy.v
        } else {
            let len = (a.policy.v as usize).min(a.hashes.len()).min(b.hashes.len());
            match (0..len).find(|&k| a.hashes[k] != b.hashes[k]) {
                Some(k) => b.hashes[k] < a.hashes[k],
                None => b.policy.pending_reroot.is_some() && a.policy.pending_reroot.is_none(),
            }
        };
        if b_wins { winner_idx = i; }
    }

    let win_len = (good[winner_idx].policy.v as usize).min(good[winner_idx].hashes.len());
    let win_hashes = &good[winner_idx].hashes[..win_len];
    let win_set: BTreeSet<&str> = win_hashes.iter().map(|s| s.as_str()).collect();

    let mut lost: Vec<Version> = Vec::new();
    let mut seen_lost: BTreeSet<String> = BTreeSet::new();
    for (idx, cand) in good.iter().enumerate() {
        if idx == winner_idx { continue; }
        let clen = (cand.policy.v as usize).min(cand.hashes.len());
        let common = cand.hashes[..clen]
            .iter()
            .zip(win_hashes.iter())
            .take_while(|(a, b)| a == b)
            .count();
        for k in common..clen {
            let h = &cand.hashes[k];
            if !win_set.contains(h.as_str()) && seen_lost.insert(h.clone()) {
                lost.push(cand.chain[k].clone());
            }
        }
    }

    let mut winner = good.swap_remove(winner_idx).policy;
    winner.lost = lost;
    winner
}

#[derive(Clone, Copy)]
enum GlobTok {
    AnyDir,
    DoubleStar,
    Star,
    Question,
    Lit(char),
}

fn tokenize_glob(pattern: &str) -> Vec<GlobTok> {
    let chars: Vec<char> = pattern.chars().collect();
    let mut toks = Vec::with_capacity(chars.len());
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '*' if chars.get(i + 1) == Some(&'*') => {
                while chars.get(i) == Some(&'*') { i += 1; }
                if chars.get(i) == Some(&'/') {
                    toks.push(GlobTok::AnyDir);
                    i += 1;
                } else {
                    toks.push(GlobTok::DoubleStar);
                }
            }
            '*' => { toks.push(GlobTok::Star); i += 1; }
            '?' => { toks.push(GlobTok::Question); i += 1; }
            c => { toks.push(GlobTok::Lit(c)); i += 1; }
        }
    }
    toks
}

/// Match a project-relative path against a glob pattern without regex.
///
/// Supports `**` (any chars incl. `/`), `**/` (zero or more dirs), `*` (any chars except `/`),
/// and `?` (one char except `/`).
pub fn glob(pattern: &str, path: &str) -> bool {
    let toks = tokenize_glob(pattern);
    let s: Vec<char> = path.chars().collect();
    let n = s.len();
    let mut next = vec![false; n + 1];
    next[n] = true;

    for tok in toks.into_iter().rev() {
        let mut curr = vec![false; n + 1];
        match tok {
            GlobTok::Lit(c) => {
                for i in 0..n { curr[i] = s[i] == c && next[i + 1]; }
            }
            GlobTok::Question => {
                for i in 0..n { curr[i] = s[i] != '/' && next[i + 1]; }
            }
            GlobTok::Star => {
                curr[n] = next[n];
                for i in (0..n).rev() { curr[i] = next[i] || (s[i] != '/' && curr[i + 1]); }
            }
            GlobTok::DoubleStar => {
                curr[n] = next[n];
                for i in (0..n).rev() { curr[i] = next[i] || curr[i + 1]; }
            }
            GlobTok::AnyDir => {
                let mut seen_slash = false;
                curr[n] = next[n];
                for i in (0..n).rev() {
                    if s[i] == '/' && next[i + 1] { seen_slash = true; }
                    curr[i] = next[i] || seen_slash;
                }
            }
        }
        next = curr;
    }

    next[0]
}

fn normalize_path(path: &str) -> Option<String> {
    if path.is_empty() || path.starts_with('/') { return None; }
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split('/') {
        match seg {
            "" | "." => continue,
            ".." => { parts.pop()?; }
            s => parts.push(s),
        }
    }
    if parts.is_empty() { None } else { Some(parts.join("/")) }
}

impl Policy {
    pub fn find_role(&self, name: &str) -> Option<Role> {
        builtin_by_name(name).or_else(|| self.custom.get(name).cloned())
    }

    pub fn is_lead(&self, login: &str) -> bool {
        self.roles.get(login).map(|r| r.as_str()) == Some("lead") && !self.stopped.contains_key(login)
    }

    /// Return the effective role for `login`, falling back to `"member"`.
    pub fn role(&self, login: &str) -> Role {
        if self.stopped.contains_key(login) {
            if let Some(v) = builtin_by_name("viewer") {
                return v;
            }
        }
        if let Some(name) = self.roles.get(login) {
            if let Some(role) = self.find_role(name) {
                return role;
            }
        }
        builtin_by_name("member").unwrap_or(Role {
            name: "member".into(),
            actions: vec![],
            read: vec![],
            write: vec![],
            grant_up_to: None,
            spend: None,
            sessions: vec![],
            about: String::new(),
        })
    }

    /// Return the logins of all current leads in sorted order.
    pub fn leads(&self) -> Vec<String> {
        self.roles
            .iter()
            .filter(|(login, role)| role.as_str() == "lead" && !self.stopped.contains_key(*login))
            .map(|(login, _)| login.clone())
            .collect()
    }

    /// Decide whether `login` may perform `action`, accounting for local `limit` and `stale` state.
    pub fn allowed(&self, login: &str, action: &str, limit: Option<&Limit>, stale: bool) -> Decision {
        let role = self.role(login);
        if !role_has_action(&role, action) {
            return Decision::Deny(format!("their role {} doesn't allow {}", role.name, action));
        }
        let limit_denies = |act: &str| limit.map_or(false, |l| l.deny.iter().any(|d| d == act));
        if limit_denies(action) {
            return Decision::Deny(format!("you limited {login}: no {action}"));
        }
        if action == "work" {
            let opt_in = limit.map_or(false, |l| l.auto_accept);
            return if role_has_action(&role, "auto-accept") && opt_in && !limit_denies("auto-accept") && !stale {
                Decision::Auto
            } else {
                Decision::Ask
            };
        }
        if action == "ask" {
            return if role_has_action(&role, "ask-auto") && !limit_denies("ask-auto") {
                Decision::Auto
            } else {
                Decision::Ask
            };
        }
        Decision::Auto
    }

    /// Their grant had an end date and it has passed (they count as member).
    pub fn expired(&self, login: &str, now: u64) -> bool {
        self.expires.get(login).is_some_and(|u| now >= *u)
    }

    /// Check whether `login` may `"read"` or `"write"` a project-relative `path`.
    pub fn may(&self, login: &str, kind: &str, path: &str, limit: Option<&Limit>) -> bool {
        let Some(norm) = normalize_path(path) else { return false; };
        if ALWAYS_OFF.iter().copied().chain(self.never.iter().map(String::as_str)).any(|pat| glob(pat, &norm)) { return false; }
        let role = self.role(login);
        let (role_globs, limit_allow, limit_deny): (&[String], Option<&[String]>, &[String]) = match kind {
            "read" => (&role.read, limit.and_then(|l| l.read.as_deref()), limit.map_or(&[], |l| l.deny_read.as_slice())),
            "write" => (&role.write, limit.and_then(|l| l.write.as_deref()), limit.map_or(&[], |l| l.deny_write.as_slice())),
            _ => return false,
        };
        if !role_globs.iter().any(|pat| glob(pat, &norm)) { return false; }
        if let Some(allowed) = limit_allow {
            if !allowed.iter().any(|pat| glob(pat, &norm)) { return false; }
        }
        !limit_deny.iter().any(|pat| glob(pat, &norm))
    }

    /// Summarize a role's capabilities in one plain-language line.
    pub fn describe(&self, role: &Role) -> String {
        let has = |a: &str| role_has_action(role, a);
        let mut parts: Vec<String> = Vec::new();
        let has_higher = ["ask", "work", "run", "handover", "promise", "invite", "remove", "grant"]
            .iter()
            .any(|a| has(a));

        if !has_higher {
            if has("see") { parts.push("see".into()); }
            if has("chat") { parts.push("chat".into()); }
        }
        if has("ask") {
            parts.push(if has("ask-auto") { "ask (answered without you)" } else { "ask" }.into());
        }
        if has("work") { parts.push("send work".into()); }
        if has("auto-accept") { parts.push("auto-accept work".into()); }

        let all_star = |xs: &[String]| xs.len() == 1 && xs[0] == "**";
        if !role.write.is_empty() && !all_star(&role.write) {
            parts.push(format!("change {}", role.write.join(", ")));
        }
        if !role.read.is_empty() && !all_star(&role.read) && role.read != role.write {
            parts.push(format!("read {}", role.read.join(", ")));
        } else if role.write.is_empty() && !role.read.is_empty() {
            parts.push(if all_star(&role.read) {
                "read files".into()
            } else {
                format!("read {}", role.read.join(", "))
            });
        }

        if has("run") { parts.push("run commands".into()); }
        if has("web") && has("work") { parts.push("use the web".into()); }
        if has("see") && !has("transcripts") { parts.push("see who's online (not their chats)".into()); }
        if let Some((r, d)) = role.spend { parts.push(format!("spend up to ${r:.2} a request, ${d:.2} a day")); }
        if !role.sessions.is_empty() { parts.push(format!("only in tabs {}", role.sessions.join(", "))); }
        if has("handover") { parts.push("hand over".into()); }
        if has("promise") { parts.push("make promises".into()); }
        if has("invite") { parts.push("invite".into()); }
        if has("remove") { parts.push("remove members".into()); }
        if has("grant") {
            match &role.grant_up_to {
                Some(up) => parts.push(format!("give roles up to {up}")),
                None => parts.push("give any role".into()),
            }
        }

        if parts.is_empty() {
            "can't do anything".into()
        } else {
            format!("can: {}", parts.join(" · "))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::teamcrypto::sign_pub;
    use serde_json::json;

    const REPO: &str = "acme/widget";

    fn secret(n: u8) -> StaticSecret {
        StaticSecret::from([n; 32])
    }

    fn key_table(entries: &[(&str, &StaticSecret)]) -> BTreeMap<String, String> {
        entries.iter().map(|(name, sec)| ((*name).to_string(), sign_pub(sec))).collect()
    }

    fn make_ver(sec: &StaticSecret, v: u64, prev: &str, kind: &str, by: &str, at: u64, body: Value) -> Version {
        sign(
            REPO,
            sec,
            Version {
                v,
                prev: prev.into(),
                kind: kind.into(),
                by: by.into(),
                at,
                body,
                cosign: vec![],
                sig: String::new(),
            },
        )
    }

    fn genesis_v1(sec: &StaticSecret, by: &str, leads: &[&str]) -> Version {
        make_ver(sec, 1, "", "genesis", by, 1000, json!({ "leads": leads }))
    }

    #[test]
    fn empty_chain_returns_default_policy() {
        let p = walk(REPO, &[], None, &|_| None, &|_| None, &[]);
        assert_eq!(p, Policy::default());
        assert_eq!(p.role("anyone").name, "member");
    }

    #[test]
    fn genesis_ok() {
        let alice = secret(1);
        let keys = key_table(&[("alice", &alice)]);
        let v1 = genesis_v1(&alice, "alice", &["alice", "bob"]);
        let h1 = hash(REPO, &v1);

        let p = walk(REPO, &[v1], Some(&h1), &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p.frozen, None);
        assert_eq!(p.v, 1);
        assert_eq!(p.head, h1);
        assert_eq!(p.genesis, h1);
        assert_eq!(p.leads(), vec!["alice", "bob"]);
        assert_eq!(p.role("alice").name, "lead");
        assert_eq!(p.role("charlie").name, "member");
    }

    #[test]
    fn pinned_genesis_mismatch() {
        let alice = secret(1);
        let keys = key_table(&[("alice", &alice)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);

        let p = walk(REPO, &[v1], Some("deadbeef"), &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p.frozen.as_deref(), Some("the team's first policy differs from the one you pinned"));
        assert_eq!(p.v, 0);
        assert!(p.head.is_empty());
        assert!(p.roles.is_empty());
    }

    #[test]
    fn forged_signature() {
        let (alice, mallory) = (secret(1), secret(99));
        let keys = key_table(&[("alice", &alice), ("mallory", &mallory)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let v2 = make_ver(&mallory, 2, &h1, "grant", "alice", 1010, json!({ "login": "mallory", "role": "lead" }));

        let p = walk(REPO, &[v1, v2], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p.v, 1);
        assert_eq!(p.head, h1);
        assert_eq!(p.role("mallory").name, "member");
        assert!(p.frozen.as_deref().unwrap_or("").contains("isn't signed by alice"));
    }

    #[test]
    fn wrong_prev() {
        let alice = secret(1);
        let keys = key_table(&[("alice", &alice)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let v2 = make_ver(&alice, 2, "wronghash", "grant", "alice", 1010, json!({ "login": "bob", "role": "trusted" }));

        let p = walk(REPO, &[v1, v2], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p.v, 1);
        assert!(p.frozen.as_deref().unwrap_or("").contains("previous version"));
    }

    #[test]
    fn skipped_version_number() {
        let alice = secret(1);
        let keys = key_table(&[("alice", &alice)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let v3 = make_ver(&alice, 3, &h1, "grant", "alice", 1010, json!({ "login": "bob", "role": "trusted" }));

        let p = walk(REPO, &[v1, v3], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p.v, 1);
        assert!(p.frozen.is_some());
    }

    #[test]
    fn member_cannot_grant() {
        let (alice, bob) = (secret(1), secret(2));
        let keys = key_table(&[("alice", &alice), ("bob", &bob)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let v2 = make_ver(&bob, 2, &h1, "grant", "bob", 1010, json!({ "login": "carol", "role": "trusted" }));

        let p = walk(REPO, &[v1, v2], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p.v, 1);
        assert!(p.frozen.is_some());
        assert_eq!(p.role("carol").name, "member");
    }

    #[test]
    fn maintainer_grants_trusted_but_not_maintainer() {
        let (alice, dave) = (secret(1), secret(4));
        let keys = key_table(&[("alice", &alice), ("dave", &dave)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let v2 = make_ver(&alice, 2, &h1, "grant", "alice", 1010, json!({ "login": "dave", "role": "maintainer" }));
        let h2 = hash(REPO, &v2);
        let v3 = make_ver(&dave, 3, &h2, "grant", "dave", 1020, json!({ "login": "eve", "role": "trusted" }));
        let h3 = hash(REPO, &v3);
        let v4 = make_ver(&dave, 4, &h3, "grant", "dave", 1030, json!({ "login": "frank", "role": "maintainer" }));

        let p = walk(REPO, &[v1, v2, v3, v4], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p.v, 3);
        assert_eq!(p.role("eve").name, "trusted");
        assert_eq!(p.role("frank").name, "member");
        assert_eq!(p.frozen.as_deref(), Some("dave can't grant maintainer"));
    }

    #[test]
    fn nobody_changes_own_role() {
        let alice = secret(1);
        let keys = key_table(&[("alice", &alice)]);
        let v1 = genesis_v1(&alice, "alice", &["alice", "bob"]);
        let h1 = hash(REPO, &v1);
        let v2 = make_ver(&alice, 2, &h1, "grant", "alice", 1010, json!({ "login": "alice", "role": "member" }));

        let p = walk(REPO, &[v1, v2], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p.v, 1);
        assert_eq!(p.role("alice").name, "lead");
        assert!(p.frozen.as_deref().unwrap_or("").contains("own role"));
    }

    #[test]
    fn non_lead_cannot_touch_a_lead() {
        let (alice, dave) = (secret(1), secret(4));
        let keys = key_table(&[("alice", &alice), ("dave", &dave)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let v2 = make_ver(&alice, 2, &h1, "grant", "alice", 1010, json!({ "login": "dave", "role": "maintainer" }));
        let h2 = hash(REPO, &v2);
        let v3_demote = make_ver(&dave, 3, &h2, "revoke", "dave", 1020, json!({ "login": "alice" }));
        let v3_promote = make_ver(&dave, 3, &h2, "grant", "dave", 1020, json!({ "login": "eve", "role": "lead" }));

        let p1 = walk(REPO, &[v1.clone(), v2.clone(), v3_demote], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p1.v, 2);
        assert_eq!(p1.role("alice").name, "lead");
        assert!(p1.frozen.is_some());

        let p2 = walk(REPO, &[v1, v2, v3_promote], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p2.v, 2);
        assert_eq!(p2.role("eve").name, "member");
        assert!(p2.frozen.is_some());
    }

    #[test]
    fn revoke_removes_role_entry() {
        let alice = secret(1);
        let keys = key_table(&[("alice", &alice)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let v2 = make_ver(&alice, 2, &h1, "grant", "alice", 1010, json!({ "login": "bob", "role": "trusted" }));
        let h2 = hash(REPO, &v2);
        let v3 = make_ver(&alice, 3, &h2, "revoke", "alice", 1020, json!({ "login": "bob" }));

        let p = walk(REPO, &[v1, v2, v3], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p.frozen, None);
        assert_eq!(p.v, 3);
        assert!(!p.roles.contains_key("bob"));
        assert_eq!(p.role("bob").name, "member");
    }

    #[test]
    fn define_custom_role_grant_and_evaluate() {
        let alice = secret(1);
        let keys = key_table(&[("alice", &alice)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let custom = Role {
            name: "api-dev".into(),
            actions: vec!["see".into(), "chat".into(), "ask".into(), "ask-auto".into(), "work".into(), "run".into()],
            read: vec!["**".into()],
            write: vec!["src/api/**".into()],
            grant_up_to: None,
            spend: None,
            sessions: vec![],
            about: "Works on the API folder.".into(),
        };
        let v2 = make_ver(&alice, 2, &h1, "define-role", "alice", 1010, json!({ "role": custom }));
        let h2 = hash(REPO, &v2);
        let v3 = make_ver(&alice, 3, &h2, "grant", "alice", 1020, json!({ "login": "zoe", "role": "api-dev" }));

        let p = walk(REPO, &[v1, v2, v3], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p.frozen, None);
        assert_eq!(p.role("zoe").name, "api-dev");
        assert_eq!(p.allowed("zoe", "ask", None, false), Decision::Auto);
        assert_eq!(p.allowed("zoe", "run", None, false), Decision::Auto);
        assert!(matches!(p.allowed("zoe", "invite", None, false), Decision::Deny(_)));
        assert!(p.may("zoe", "write", "src/api/routes.rs", None));
        assert!(!p.may("zoe", "write", "src/ui/app.rs", None));
        assert!(p.may("zoe", "read", "src/ui/app.rs", None));
        let desc = p.describe(&p.role("zoe"));
        assert!(desc.contains("change src/api/**"));
        assert!(desc.contains("run commands"));
    }

    #[test]
    fn delete_role_reverts_holders() {
        let alice = secret(1);
        let keys = key_table(&[("alice", &alice)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let custom = Role {
            name: "docs-only".into(),
            actions: vec!["see".into(), "chat".into(), "ask".into(), "work".into()],
            read: vec!["docs/**".into()],
            write: vec!["docs/**".into()],
            grant_up_to: None,
            spend: None,
            sessions: vec![],
            about: String::new(),
        };
        let v2 = make_ver(&alice, 2, &h1, "define-role", "alice", 1010, json!({ "role": custom }));
        let h2 = hash(REPO, &v2);
        let v3 = make_ver(&alice, 3, &h2, "grant", "alice", 1020, json!({ "login": "sam", "role": "docs-only" }));
        let h3 = hash(REPO, &v3);
        let v4 = make_ver(&alice, 4, &h3, "delete-role", "alice", 1030, json!({ "name": "docs-only" }));

        let p = walk(REPO, &[v1, v2, v3, v4], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p.frozen, None);
        assert_eq!(p.v, 4);
        assert!(!p.custom.contains_key("docs-only"));
        assert!(!p.roles.contains_key("sam"));
        assert_eq!(p.role("sam").name, "member");
    }

    #[test]
    fn redefining_or_deleting_builtin_refused() {
        let alice = secret(1);
        let keys = key_table(&[("alice", &alice)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let fake_member = Role {
            name: "member".into(),
            actions: vec!["see".into()],
            read: vec![],
            write: vec![],
            grant_up_to: None,
            spend: None,
            sessions: vec![],
            about: String::new(),
        };
        let v2_redef = make_ver(&alice, 2, &h1, "define-role", "alice", 1010, json!({ "role": fake_member }));
        let v2_del = make_ver(&alice, 2, &h1, "delete-role", "alice", 1010, json!({ "name": "trusted" }));

        let p1 = walk(REPO, &[v1.clone(), v2_redef], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p1.v, 1);
        assert!(p1.frozen.as_deref().unwrap_or("").contains("built-in"));

        let p2 = walk(REPO, &[v1, v2_del], None, &|l| keys.get(l).cloned(), &|_| None, &[]);
        assert_eq!(p2.v, 1);
        assert!(p2.frozen.as_deref().unwrap_or("").contains("built-in"));
    }

    #[test]
    fn reroot_one_signer_refused() {
        let (alice, bob) = (secret(1), secret(2));
        let keys = key_table(&[("alice", &alice), ("bob", &bob)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let v2 = make_ver(&alice, 2, &h1, "grant", "alice", 1010, json!({ "login": "bob", "role": "trusted" }));
        let h2 = hash(REPO, &v2);
        let v3 = make_ver(&bob, 3, &h2, "reroot", "bob", 2000, json!({ "leads": ["bob"] }));

        let p = walk(REPO, &[v1, v2, v3], None, &|l| keys.get(l).cloned(), &|_| Some(20), &[]);
        assert_eq!(p.v, 2);
        assert!(p.frozen.as_deref().unwrap_or("").contains("2 trusted"));
        assert_eq!(p.pending_reroot, None);
    }

    #[test]
    fn reroot_pending_until_accepted_then_applied() {
        let (alice, bob, carol) = (secret(1), secret(2), secret(3));
        let keys = key_table(&[("alice", &alice), ("bob", &bob), ("carol", &carol)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let v2 = make_ver(&alice, 2, &h1, "grant", "alice", 1010, json!({ "login": "bob", "role": "trusted" }));
        let h2 = hash(REPO, &v2);
        let v3 = make_ver(&alice, 3, &h2, "grant", "alice", 1020, json!({ "login": "carol", "role": "maintainer" }));
        let h3 = hash(REPO, &v3);
        let mut v4 = make_ver(&bob, 4, &h3, "reroot", "bob", 2000, json!({ "leads": ["bob", "carol"] }));
        cosign(REPO, &carol, "carol", &mut v4);
        let h4 = hash(REPO, &v4);
        let chain = vec![v1, v2, v3, v4];

        let pending = walk(REPO, &chain, None, &|l| keys.get(l).cloned(), &|_| Some(20), &[]);
        assert_eq!(pending.frozen, None);
        assert_eq!(pending.v, 3);
        assert_eq!(pending.leads(), vec!["alice"]);
        assert_eq!(pending.pending_reroot, Some((h4.clone(), vec!["bob".into(), "carol".into()])));

        let applied = walk(REPO, &chain, None, &|l| keys.get(l).cloned(), &|_| Some(20), &[h4.clone()]);
        assert_eq!(applied.frozen, None);
        assert_eq!(applied.pending_reroot, None);
        assert_eq!(applied.v, 4);
        assert_eq!(applied.head, h4);
        assert_eq!(applied.leads(), vec!["bob", "carol"]);
        assert_eq!(applied.role("alice").name, "member");
    }

    #[test]
    fn reroot_refused_if_lead_seen_recently() {
        let (alice, bob, carol) = (secret(1), secret(2), secret(3));
        let keys = key_table(&[("alice", &alice), ("bob", &bob), ("carol", &carol)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let v2 = make_ver(&alice, 2, &h1, "grant", "alice", 1010, json!({ "login": "bob", "role": "trusted" }));
        let h2 = hash(REPO, &v2);
        let v3 = make_ver(&alice, 3, &h2, "grant", "alice", 1020, json!({ "login": "carol", "role": "trusted" }));
        let h3 = hash(REPO, &v3);
        let mut v4 = make_ver(&bob, 4, &h3, "reroot", "bob", 2000, json!({ "leads": ["bob"] }));
        cosign(REPO, &carol, "carol", &mut v4);
        let h4 = hash(REPO, &v4);

        let p = walk(REPO, &[v1, v2, v3, v4], None, &|l| keys.get(l).cloned(), &|_| Some(3), &[h4]);
        assert_eq!(p.v, 3);
        assert!(p.frozen.as_deref().unwrap_or("").contains("3 days ago"));
        assert_eq!(p.leads(), vec!["alice"]);
    }

    #[test]
    fn best_longest_wins_and_tie_by_hash_with_lost() {
        let alice = secret(1);
        let keys = key_table(&[("alice", &alice)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let v2a = make_ver(&alice, 2, &h1, "grant", "alice", 1010, json!({ "login": "bob", "role": "trusted" }));
        let h2a = hash(REPO, &v2a);
        let v2b = make_ver(&alice, 2, &h1, "grant", "alice", 1011, json!({ "login": "carol", "role": "trusted" }));
        let h2b = hash(REPO, &v2b);
        let v3a = make_ver(&alice, 3, &h2a, "grant", "alice", 1020, json!({ "login": "dave", "role": "viewer" }));

        let longest = best(
            REPO,
            &[vec![v1.clone(), v2b.clone()], vec![v1.clone(), v2a.clone(), v3a]],
            Some(&h1),
            Some(&h1),
            &|l| keys.get(l).cloned(),
            &|_| None,
            &[],
        );
        assert_eq!(longest.frozen, None);
        assert_eq!(longest.v, 3);
        assert_eq!(longest.lost, vec![v2b.clone()]);

        let (expected_win, expected_lose) = if h2a < h2b { (h2a, v2b.clone()) } else { (h2b, v2a.clone()) };
        let tied = best(
            REPO,
            &[vec![v1.clone(), v2a], vec![v1, v2b]],
            Some(&h1),
            Some(&h1),
            &|l| keys.get(l).cloned(),
            &|_| None,
            &[],
        );
        assert_eq!(tied.frozen, None);
        assert_eq!(tied.v, 2);
        assert_eq!(tied.head, expected_win);
        assert_eq!(tied.lost, vec![expected_lose]);
    }

    #[test]
    fn best_detects_history_rewrite_and_handles_all_frozen() {
        let alice = secret(1);
        let keys = key_table(&[("alice", &alice)]);
        let v1 = genesis_v1(&alice, "alice", &["alice"]);
        let h1 = hash(REPO, &v1);
        let v2 = make_ver(&alice, 2, &h1, "grant", "alice", 1010, json!({ "login": "bob", "role": "trusted" }));

        let rewritten = best(
            REPO,
            &[vec![v1.clone(), v2.clone()]],
            Some("unknown-old-head-hash"),
            None,
            &|l| keys.get(l).cloned(),
            &|_| None,
            &[],
        );
        assert_eq!(rewritten.v, 0);
        assert!(rewritten.head.is_empty());
        assert_eq!(rewritten.frozen.as_deref(), Some("the policy history was rewritten"));

        let bad_v2 = make_ver(&alice, 2, "badprev", "grant", "alice", 1010, json!({ "login": "bob", "role": "trusted" }));
        let bad_v3 = make_ver(&alice, 3, "badprev", "grant", "alice", 1020, json!({ "login": "carol", "role": "trusted" }));
        let all_frozen = best(
            REPO,
            &[vec![v1.clone(), bad_v2], vec![v1, v2, bad_v3]],
            None,
            None,
            &|l| keys.get(l).cloned(),
            &|_| None,
            &[],
        );
        assert_eq!(all_frozen.v, 2);
        assert!(all_frozen.frozen.is_some());
    }

    #[test]
    fn allowed_table_for_roles_stale_and_auto_accept() {
        let mut p = Policy::default();
        p.roles.insert("v".into(), "viewer".into());
        p.roles.insert("m".into(), "member".into());
        p.roles.insert("t".into(), "trusted".into());
        p.roles.insert("mt".into(), "maintainer".into());

        assert_eq!(p.allowed("v", "see", None, false), Decision::Auto);
        assert_eq!(p.allowed("v", "chat", None, false), Decision::Auto);
        assert!(matches!(p.allowed("v", "ask", None, false), Decision::Deny(_)));
        assert!(matches!(p.allowed("v", "work", None, false), Decision::Deny(_)));

        assert_eq!(p.allowed("m", "ask", None, false), Decision::Ask);
        assert_eq!(p.allowed("m", "work", None, false), Decision::Ask);
        assert!(matches!(p.allowed("m", "run", None, false), Decision::Deny(_)));
        assert!(matches!(p.allowed("m", "promise", None, false), Decision::Deny(_)));

        assert_eq!(p.allowed("t", "ask", None, false), Decision::Auto);
        assert_eq!(p.allowed("t", "work", None, false), Decision::Ask);
        assert_eq!(p.allowed("t", "promise", None, false), Decision::Auto);
        assert!(matches!(p.allowed("t", "run", None, false), Decision::Deny(_)));
        let no_ask_auto = Limit { deny: vec!["ask-auto".into()], ..Limit::default() };
        assert_eq!(p.allowed("t", "ask", Some(&no_ask_auto), false), Decision::Ask);

        assert_eq!(p.allowed("mt", "run", None, false), Decision::Auto);
        assert_eq!(p.allowed("mt", "work", None, false), Decision::Ask);
        let opt_in = Limit { auto_accept: true, ..Limit::default() };
        assert_eq!(p.allowed("mt", "work", Some(&opt_in), false), Decision::Auto);
        assert_eq!(p.allowed("mt", "work", Some(&opt_in), true), Decision::Ask);

        let deny_run = Limit { deny: vec!["run".into()], ..Limit::default() };
        assert_eq!(p.allowed("mt", "run", Some(&deny_run), false), Decision::Deny("you limited mt: no run".into()));
    }

    #[test]
    fn may_always_off_limit_narrowing_and_deny_write() {
        let mut p = Policy::default();
        p.roles.insert("alice".into(), "lead".into());
        p.roles.insert("v".into(), "viewer".into());

        assert!(!p.may("v", "read", "src/main.rs", None));
        assert!(!p.may("v", "write", "src/main.rs", None));

        for blocked in [
            ".env", ".env.local", "api/.env.prod", "tls.pem", "certs/server.pem",
            "private.key", "secrets/prod.key", "id_rsa", "ssh/id_rsa.pub",
            ".git/config", "src/../.env",
        ] {
            assert!(!p.may("alice", "read", blocked, None), "should block read {blocked}");
            assert!(!p.may("alice", "write", blocked, None), "should block write {blocked}");
        }

        let lim = Limit {
            read: Some(vec!["src/**".into()]),
            write: Some(vec!["src/**".into()]),
            deny_read: vec!["src/secret/**".into()],
            deny_write: vec!["src/main.rs".into()],
            ..Limit::default()
        };
        assert!(p.may("alice", "read", "src/lib.rs", Some(&lim)));
        assert!(!p.may("alice", "read", "Cargo.toml", Some(&lim)));
        assert!(!p.may("alice", "read", "src/secret/key.txt", Some(&lim)));
        assert!(p.may("alice", "write", "src/lib.rs", Some(&lim)));
        assert!(!p.may("alice", "write", "src/main.rs", Some(&lim)));
    }

    #[test]
    fn glob_cases() {
        assert!(glob("src/**", "src/a/b.rs"));
        assert!(glob("**/*.rs", "a.rs"));
        assert!(glob("**/*.rs", "src/a/b.rs"));
        assert!(!glob("*.rs", "a/b.rs"));
        assert!(glob("*.rs", "a.rs"));
        assert!(glob("a/**/b", "a/b"));
        assert!(glob("a/**/b", "a/x/y/b"));
        assert!(!glob("a/**/b", "a/xb"));
        assert!(glob("**/.env*", ".env"));
        assert!(glob("**/.env*", "dir/.env.local"));
        assert!(!glob("**/.env*", "foo.env"));
        assert!(glob("?.rs", "a.rs"));
        assert!(!glob("?.rs", "/.rs"));
        assert!(glob("src/**", "src/x/y.rs"));
    }

    #[test]
    fn canonical_sorts_keys_recursively_and_ignores_sig_and_cosign() {
        let mut v1 = Version {
            v: 1,
            prev: String::new(),
            kind: "genesis".into(),
            by: "alice".into(),
            at: 42,
            body: json!({ "z": 1, "a": { "b": 2, "a": 3 } }),
            cosign: vec![],
            sig: "sig1".into(),
        };
        let c1 = canonical(REPO, &v1);
        v1.sig = "different".into();
        v1.cosign.push(Cosign { by: "bob".into(), sig: "cs".into() });
        let c2 = canonical(REPO, &v1);
        assert_eq!(c1, c2);
        let text = String::from_utf8(c1).expect("utf8");
        assert_eq!(
            text,
            "qh policy v1\nacme/widget\n{\"at\":42,\"body\":{\"a\":{\"a\":3,\"b\":2},\"z\":1},\"by\":\"alice\",\"kind\":\"genesis\",\"prev\":\"\",\"v\":1}"
        );
    }
}
