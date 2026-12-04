//! Streaming chat backends. Messages stay in Ollama's native shape; the
//! OpenAI-compatible and Anthropic adapters convert them. `on` sees each chunk
//! (thinking?, text) and returns false to abort the stream.
use crate::providers::{Kind, Provider};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub struct Reply {
    pub msg: Value,
    pub prompt: u64,
    pub total: u64,
    /// this call's tokens as the provider reported them
    pub usage: crate::usage::Calls,
    /// ChatGPT plan: share of the current usage window used, when the backend says
    pub plan_pct: Option<f64>,
}

pub enum Error {
    Connect(String),
    Cancelled,
    Other(String),
    /// HTTP 429: the provider's reason, and how long it asked us to wait (Retry-After)
    Limited(String, Option<u64>),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Error::Connect(e) => write!(f, "connect failed: {e}"),
            Error::Cancelled => write!(f, "interrupted"),
            Error::Other(e) => write!(f, "{e}"),
            Error::Limited(e, _) => write!(f, "rate-limited: {e}"),
        }
    }
}

/// The shared HTTP client. It keeps connections open for reuse, so after a switch to another
/// network (WiFi to a hotspot) a kept connection is tied to an address this machine no longer
/// has, and a request on it fails (macOS: "Can't assign requested address", os error 49).
/// So each call checks which local address the default route uses (a syscall, nothing is sent)
/// and starts a fresh client, without the old connections, when it has changed.
pub fn http() -> ureq::Agent {
    static A: std::sync::Mutex<Option<(Option<std::net::IpAddr>, ureq::Agent)>> = std::sync::Mutex::new(None);
    let here = local_addr();
    let mut a = A.lock().unwrap_or_else(|e| e.into_inner());
    match &*a {
        Some((ip, agent)) if *ip == here => agent.clone(),
        _ => {
            let agent = ureq::AgentBuilder::new().timeout_connect(Duration::from_secs(10)).build();
            *a = Some((here, agent.clone()));
            agent
        }
    }
}

/// This machine's address on the default route (IPv4, else IPv6), or None when offline.
fn local_addr() -> Option<std::net::IpAddr> {
    use std::net::UdpSocket;
    // connecting a UDP socket only picks the route; no packet leaves (documentation addresses)
    let v4 = || { let s = UdpSocket::bind("0.0.0.0:0").ok()?; s.connect("192.0.2.1:9").ok()?; s.local_addr().ok() };
    let v6 = || { let s = UdpSocket::bind("[::]:0").ok()?; s.connect("[2001:db8::1]:9").ok()?; s.local_addr().ok() };
    v4().or_else(v6).map(|a| a.ip())
}

/// An error answer as an Error: a 429 becomes `Limited` with the provider's own words (OpenRouter
/// puts the upstream's in error.metadata.raw); anything else keeps its status and body.
pub fn status_error(code: u16, r: ureq::Response) -> Error {
    let wait = r.header("retry-after").and_then(|s| s.trim().parse::<u64>().ok());
    let text = r.into_string().unwrap_or_default();
    if code != 429 {
        return Error::Other(format!("HTTP {code}: {text}"));
    }
    let v: Value = serde_json::from_str(&text).unwrap_or_default();
    let e = &v["error"];
    let why = e["metadata"]["raw"].as_str().or(e["message"].as_str()).or(v["message"].as_str())
        .map(String::from).unwrap_or_else(|| text.chars().take(200).collect());
    Error::Limited(why.trim().chars().take(300).collect(), wait)
}

fn post(url: &str, body: &Value, auth: Option<&str>) -> Result<ureq::Response, Error> {
    let mut req = http().post(url).set("Content-Type", "application/json");
    if let Some(k) = auth {
        req = req.set("Authorization", &format!("Bearer {k}"));
    }
    req.send_string(&body.to_string()).map_err(|e| match e {
        ureq::Error::Status(code, r) => status_error(code, r),
        ureq::Error::Transport(t) => match t.kind() {
            ureq::ErrorKind::ConnectionFailed | ureq::ErrorKind::Dns => Error::Connect(t.to_string()),
            _ => Error::Other(t.to_string()),
        },
    })
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

/// Drop qh-only metadata keys (like `btw`) before sending messages to a backend.
fn strip_meta(messages: &[Value]) -> Vec<Value> {
    messages.iter().map(|m| match m.as_object() {
        Some(o) if o.contains_key("btw") => {
            let mut o = o.clone();
            o.remove("btw");
            Value::Object(o)
        }
        _ => m.clone(),
    }).collect()
}

fn ollama_body(model: &str, messages: &[Value], tools: &[Value], think: &str, ctx: usize, keep_alive: &str) -> Value {
    // gpt-oss takes a level; the other thinking models only on/off
    let flag = match think {
        "" => json!(false),
        "low" | "medium" | "high" if model.starts_with("gpt-oss") => json!(think),
        _ => json!(true),
    };
    let messages = strip_meta(messages);
    let mut body = json!({"model": model, "messages": messages, "stream": true, "think": flag,
                          "keep_alive": keep_alive, "options": {"num_ctx": ctx}});
    if !tools.is_empty() {
        body["tools"] = Value::from(tools.to_vec());
    }
    body
}

#[allow(clippy::too_many_arguments)]
pub fn ollama(host: &str, key: Option<&str>, model: &str, messages: &[Value], tools: &[Value], think: &str, ctx: usize,
              keep_alive: &str, on: &mut dyn FnMut(bool, &str) -> bool) -> Result<Reply, Error> {
    let body = ollama_body(model, messages, tools, think, ctx, keep_alive);
    let r = post(&format!("{}/api/chat", host.trim_end_matches('/')), &body, key)?;
    let (mut content, mut calls, mut prompt, mut total) = (String::new(), Vec::new(), 0, 0);
    let mut usage = crate::usage::Calls::default();
    for line in BufReader::new(r.into_reader()).lines() {
        let line = line.map_err(|e| Error::Other(e.to_string()))?;
        if line.is_empty() {
            continue;
        }
        let chunk: Value = serde_json::from_str(&line).map_err(|e| Error::Other(e.to_string()))?;
        if let Some(e) = chunk.get("error").and_then(|e| e.as_str()) {
            return Err(Error::Other(e.to_string()));
        }
        let m = &chunk["message"];
        let t = s(m, "thinking");
        if !t.is_empty() && !on(true, t) {
            return Err(Error::Cancelled);
        }
        let c = s(m, "content");
        if !c.is_empty() {
            content.push_str(c);
            if !on(false, c) {
                return Err(Error::Cancelled);
            }
        }
        if let Some(tc) = m.get("tool_calls").and_then(|v| v.as_array()) {
            calls.extend(tc.iter().cloned());
        }
        if chunk["done"].as_bool() == Some(true) {
            prompt = chunk["prompt_eval_count"].as_u64().unwrap_or(0);
            total = prompt + chunk["eval_count"].as_u64().unwrap_or(0);
            usage = crate::usage::ollama(&chunk);
        }
    }
    let mut msg = json!({"role": "assistant", "content": content});
    if !calls.is_empty() {
        msg["tool_calls"] = Value::from(calls);
    }
    Ok(Reply { msg, prompt, total, usage, plan_pct: None })
}

fn to_openai(messages: &[Value]) -> Vec<Value> {
    let (mut out, mut ids) = (Vec::new(), std::collections::VecDeque::new());
    for m in messages {
        let role = s(m, "role");
        if let (true, Some(tc)) = (role == "assistant", m.get("tool_calls").and_then(|v| v.as_array())) {
            let calls: Vec<Value> = tc.iter().enumerate().map(|(i, c)| {
                let id = format!("call_{}_{i}", out.len());
                ids.push_back(id.clone());
                let args = &c["function"]["arguments"];
                let args = match args {
                    Value::String(a) => a.clone(),
                    Value::Null => "{}".into(),
                    a => a.to_string(),
                };
                json!({"id": id, "type": "function",
                       "function": {"name": c["function"]["name"], "arguments": args}})
            }).collect();
            let content = Some(s(m, "content")).filter(|c| !c.is_empty());
            out.push(json!({"role": "assistant", "content": content, "tool_calls": calls}));
        } else if role == "tool" {
            let id = ids.pop_front().unwrap_or_else(|| "call_x".into());
            out.push(json!({"role": "tool", "tool_call_id": id, "content": m["content"]}));
            // tool messages can't carry images; a screenshot follows as a user message
            if let Some(imgs) = m["images"].as_array().filter(|a| !a.is_empty()) {
                out.push(json!({"role": "user", "content": image_parts("(screenshot from the tool above)", imgs)}));
            }
        } else if let Some(imgs) = m["images"].as_array().filter(|a| !a.is_empty()) {
            out.push(json!({"role": role, "content": image_parts(s(m, "content"), imgs)}));
        } else {
            out.push(json!({"role": role, "content": m["content"]}));
        }
    }
    out
}

fn image_parts(text: &str, imgs: &[Value]) -> Value {
    let mut parts = vec![json!({"type": "text", "text": text})];
    for i in imgs.iter().filter_map(|i| i.as_str()) {
        parts.push(json!({"type": "image_url", "image_url": {"url": format!("data:{};base64,{i}", crate::image::mime(i))}}));
    }
    Value::from(parts)
}

/// A key that stays the same for one conversation (its system prompt and first message), so
/// OpenAI-style automatic caching routes every turn to the same cache.
pub fn cache_key(messages: &[Value]) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for m in messages.iter().take(2) { m["content"].to_string().hash(&mut h) }
    format!("qh-{:016x}", h.finish())
}

/// Mark one OpenAI-format message as a cache breakpoint (OpenRouter passes `cache_control` on
/// to Anthropic and Gemini): its content becomes text parts, the last one marked.
fn mark_cache(m: &mut Value) {
    let parts = match m["content"].take() {
        Value::String(t) if !t.is_empty() => vec![json!({"type": "text", "text": t})],
        Value::Array(a) => a,
        other => { m["content"] = other; return }
    };
    let mut parts = parts;
    if let Some(last) = parts.iter_mut().rev().find(|p| p["type"] == "text") {
        last["cache_control"] = json!({"type": "ephemeral"});
    }
    m["content"] = Value::from(parts);
}

/// Any OpenAI-compatible /chat/completions server: OpenRouter, OpenAI, Groq, DeepSeek,
/// LM Studio, llama.cpp, vLLM…
pub fn openai(base: &str, key: &str, model: &str, messages: &[Value], tools: &[Value], think: &str,
              on: &mut dyn FnMut(bool, &str) -> bool) -> Result<Reply, Error> {
    let mut msgs = to_openai(messages);
    // OpenRouter's Claude and Gemini models cache only what's marked: the system prompt and the
    // newest message, so each turn reads everything before it from the cache
    let marked = base.contains("openrouter.ai") && (model.starts_with("anthropic/") || model.starts_with("google/"));
    if marked {
        if let Some(m) = msgs.first_mut().filter(|m| m["role"] == "system") { mark_cache(m) }
        if let Some(m) = msgs.last_mut().filter(|m| m["role"] != "system") { mark_cache(m) }
    }
    let mut body = json!({"model": model, "messages": msgs, "stream": true,
                          "stream_options": {"include_usage": true}});
    if base.contains("api.openai.com") {
        body["prompt_cache_key"] = json!(cache_key(messages));
    }
    if !tools.is_empty() {
        body["tools"] = Value::from(tools.to_vec());
    }
    let level = matches!(think, "low" | "medium" | "high");
    if base.contains("openrouter.ai") {
        if think.is_empty() {
            body["reasoning"] = json!({"enabled": false});
        } else if level {
            body["reasoning"] = json!({"effort": think});
        }
    } else if level && base.contains("api.openai.com") {
        body["reasoning_effort"] = json!(think);
    }
    let key = Some(key).filter(|k| !k.is_empty());
    let url = format!("{}/chat/completions", base.trim_end_matches('/'));
    let r = match post(&url, &body, key) {
        // some models (Claude Sonnet 5.5 on OpenRouter) always reason: send it again without "off"
        Err(Error::Other(m)) if body.get("reasoning").is_some() && m.contains("Reasoning is mandatory") => {
            body.as_object_mut().unwrap().remove("reasoning");
            post(&url, &body, key)?
        }
        r => r?,
    };
    let (mut content, mut prompt, mut total) = (String::new(), 0, 0);
    let mut usage = crate::usage::Calls::default();
    let mut calls: BTreeMap<u64, (String, String)> = BTreeMap::new();
    for line in BufReader::new(r.into_reader()).lines() {
        let line = line.map_err(|e| Error::Other(e.to_string()))?;
        let Some(data) = line.strip_prefix("data: ") else { continue };
        if data == "[DONE]" {
            continue;
        }
        let Ok(chunk) = serde_json::from_str::<Value>(data) else { continue };
        if let Some(u) = chunk.get("usage").filter(|u| !u.is_null()) {
            prompt = u["prompt_tokens"].as_u64().unwrap_or(0);
            total = u["total_tokens"].as_u64().unwrap_or(0);
            usage = crate::usage::openai(u);
        }
        for ch in chunk["choices"].as_array().into_iter().flatten() {
            let d = &ch["delta"];
            let t = if s(d, "reasoning").is_empty() { s(d, "reasoning_content") } else { s(d, "reasoning") };
            if !t.is_empty() && !on(true, t) {
                return Err(Error::Cancelled);
            }
            let c = s(d, "content");
            if !c.is_empty() {
                content.push_str(c);
                if !on(false, c) {
                    return Err(Error::Cancelled);
                }
            }
            for tc in d["tool_calls"].as_array().into_iter().flatten() {
                let slot = calls.entry(tc["index"].as_u64().unwrap_or(0)).or_default();
                slot.0.push_str(s(&tc["function"], "name"));
                slot.1.push_str(s(&tc["function"], "arguments"));
            }
        }
    }
    let mut msg = json!({"role": "assistant", "content": content});
    if !calls.is_empty() {
        msg["tool_calls"] = calls.into_values()
            .map(|(name, arguments)| json!({"function": {"name": name, "arguments": arguments}}))
            .collect();
    }
    Ok(Reply { msg, prompt, total, usage, plan_pct: None })
}

/// Ollama-shaped history -> Anthropic Messages: system apart, tool calls as tool_use
/// blocks, results as tool_result blocks in the next user turn.
fn to_anthropic(messages: &[Value]) -> (String, Vec<Value>) {
    let (mut system, mut out): (String, Vec<Value>) = (String::new(), vec![]);
    let mut ids: std::collections::VecDeque<String> = Default::default();
    let push = |out: &mut Vec<Value>, role: &str, blocks: Vec<Value>| {
        if let Some(last) = out.last_mut().filter(|l| l["role"] == role) {
            if let Some(c) = last["content"].as_array_mut() {
                c.extend(blocks);
                return;
            }
        }
        out.push(json!({"role": role, "content": blocks}));
    };
    let images = |m: &Value| -> Vec<Value> {
        m["images"].as_array().into_iter().flatten().filter_map(|i| i.as_str()).map(|i| json!({
            "type": "image", "source": {"type": "base64", "media_type": crate::image::mime(i), "data": i}})).collect()
    };
    for (n, m) in messages.iter().enumerate() {
        match s(m, "role") {
            "system" => system.push_str(s(m, "content")),
            "assistant" => {
                let mut blocks: Vec<Value> = m["anthropic_thinking"].as_array().cloned().unwrap_or_default();
                if !s(m, "content").is_empty() {
                    blocks.push(json!({"type": "text", "text": s(m, "content")}));
                }
                for (i, c) in m["tool_calls"].as_array().into_iter().flatten().enumerate() {
                    let id = format!("toolu_{n}_{i}");
                    ids.push_back(id.clone());
                    let input = match &c["function"]["arguments"] {
                        Value::String(a) => serde_json::from_str(a).unwrap_or(json!({})),
                        Value::Object(_) => c["function"]["arguments"].clone(),
                        _ => json!({}),
                    };
                    blocks.push(json!({"type": "tool_use", "id": id, "name": c["function"]["name"], "input": input}));
                }
                if blocks.is_empty() {
                    blocks.push(json!({"type": "text", "text": "(no reply)"}));
                }
                push(&mut out, "assistant", blocks);
            }
            "tool" => {
                let id = ids.pop_front().unwrap_or_else(|| "toolu_x".into());
                let mut content = vec![json!({"type": "text", "text": s(m, "content")})];
                content.extend(images(m));
                push(&mut out, "user", vec![json!({"type": "tool_result", "tool_use_id": id, "content": content})]);
            }
            _ => {
                let mut blocks = vec![json!({"type": "text", "text": s(m, "content")})];
                blocks.extend(images(m));
                push(&mut out, "user", blocks);
            }
        }
    }
    (system, out)
}

/// Models that refused budget thinking this run: they get adaptive thinking from then on.
fn adaptive_models() -> &'static Mutex<std::collections::HashSet<String>> {
    static M: OnceLock<Mutex<std::collections::HashSet<String>>> = OnceLock::new();
    M.get_or_init(Default::default)
}

/// Budget thinking (`enabled` + budget_tokens) for older Claude models; adaptive + an effort
/// level for the ones that only take that.
fn thinking_body(body: &mut Value, think: &str, adaptive: bool) {
    if adaptive {
        body["thinking"] = json!({"type": "adaptive"});
        let effort = if matches!(think, "low" | "high") { think } else { "medium" };
        body["output_config"] = json!({"effort": effort});
    } else {
        let budget = match think { "low" => 4000, "high" => 14000, _ => 8000 }; // under max_tokens
        body["thinking"] = json!({"type": "enabled", "budget_tokens": budget});
        if let Some(o) = body.as_object_mut() { o.remove("output_config"); }
    }
}

/// Anthropic Messages API with an API key (console.anthropic.com).
pub fn anthropic(base: &str, key: &str, model: &str, messages: &[Value], tools: &[Value], think: &str,
                 on: &mut dyn FnMut(bool, &str) -> bool) -> Result<Reply, Error> {
    let (system, msgs) = to_anthropic(messages);
    let mut body = json!({"model": model, "max_tokens": 16000, "messages": msgs, "stream": true});
    // cache breakpoints: tools, the system prompt and the newest message. Each turn then reads
    // the whole conversation so far from the cache (a tenth of the price) instead of resending it
    let eph = json!({"type": "ephemeral"});
    if !system.is_empty() {
        body["system"] = json!([{"type": "text", "text": system, "cache_control": eph}]);
    }
    if !tools.is_empty() {
        let mut t: Vec<Value> = tools.iter().map(|t| json!({"name": t["function"]["name"],
            "description": t["function"]["description"], "input_schema": t["function"]["parameters"]})).collect();
        if let Some(l) = t.last_mut() { l["cache_control"] = eph.clone() }
        body["tools"] = t.into();
    }
    if let Some(b) = body["messages"].as_array_mut().and_then(|m| m.last_mut()).and_then(|m| m["content"].as_array_mut())
        .and_then(|c| c.iter_mut().rev().find(|b| !matches!(b["type"].as_str(), Some("thinking" | "redacted_thinking")))) {
        b["cache_control"] = eph;
    }
    let adaptive = !think.is_empty() && adaptive_models().lock().unwrap_or_else(|e| e.into_inner()).contains(model);
    if !think.is_empty() {
        thinking_body(&mut body, think, adaptive);
    }
    let url = format!("{}/v1/messages", base.trim_end_matches('/'));
    let send = |body: &Value| http().post(&url).set("Content-Type", "application/json").set("x-api-key", key)
        .set("anthropic-version", "2023-06-01").send_string(&body.to_string()).map_err(|e| match e {
            ureq::Error::Status(code, r) => status_error(code, r),
            ureq::Error::Transport(t) => Error::Connect(t.to_string()),
        });
    let r = match send(&body) {
        // newer models (Opus 5.5, Sonnet 5.5) take only adaptive thinking; older ones only budgets
        Err(Error::Other(m)) if !think.is_empty() && !adaptive && m.contains("thinking.type.adaptive") => {
            adaptive_models().lock().unwrap_or_else(|e| e.into_inner()).insert(model.to_string());
            thinking_body(&mut body, think, true);
            send(&body)?
        }
        r => r?,
    };
    let (mut content, mut prompt, mut out_tokens) = (String::new(), 0u64, 0u64);
    let mut usage = crate::usage::Calls::default();
    let mut calls: Vec<(String, String)> = vec![]; // (name, json input so far)
    let mut current_tool: Option<usize> = None;
    let mut thinking: Vec<Value> = vec![];
    for line in BufReader::new(r.into_reader()).lines() {
        let line = line.map_err(|e| Error::Other(e.to_string()))?;
        let Some(data) = line.strip_prefix("data: ") else { continue };
        let Ok(ev) = serde_json::from_str::<Value>(data) else { continue };
        match s(&ev, "type") {
            "message_start" => {
                let u = &ev["message"]["usage"];
                prompt = u["input_tokens"].as_u64().unwrap_or(0) + u["cache_read_input_tokens"].as_u64().unwrap_or(0)
                    + u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
                usage = crate::usage::anthropic(u);
            }
            "content_block_start" => {
                let b = &ev["content_block"];
                // thinking goes back with the tool results, signature and all, or the API refuses the turn
                match s(b, "type") {
                    "thinking" => thinking.push(json!({"type": "thinking", "thinking": "", "signature": ""})),
                    "redacted_thinking" => thinking.push(b.clone()),
                    _ => {}
                }
                current_tool = (s(b, "type") == "tool_use").then(|| {
                    calls.push((s(b, "name").to_string(), String::new()));
                    calls.len() - 1
                });
            }
            "content_block_delta" => {
                let d = &ev["delta"];
                match s(d, "type") {
                    "text_delta" => {
                        content.push_str(s(d, "text"));
                        if !on(false, s(d, "text")) {
                            return Err(Error::Cancelled);
                        }
                    }
                    "thinking_delta" => {
                        if let Some(t) = thinking.last_mut().filter(|t| t["type"] == "thinking") {
                            t["thinking"] = json!(format!("{}{}", s(t, "thinking"), s(d, "thinking")));
                        }
                        if !on(true, s(d, "thinking")) { return Err(Error::Cancelled) }
                    }
                    "signature_delta" => if let Some(t) = thinking.last_mut().filter(|t| t["type"] == "thinking") {
                        t["signature"] = json!(format!("{}{}", s(t, "signature"), s(d, "signature")));
                    },
                    "input_json_delta" => {
                        if let Some(i) = current_tool {
                            calls[i].1.push_str(s(d, "partial_json"));
                        }
                    }
                    _ => {}
                }
            }
            "message_delta" => out_tokens = ev["usage"]["output_tokens"].as_u64().unwrap_or(out_tokens),
            "error" => return Err(Error::Other(ev["error"]["message"].as_str().unwrap_or("error").to_string())),
            _ => {}
        }
    }
    let mut msg = json!({"role": "assistant", "content": content});
    if !calls.is_empty() {
        msg["tool_calls"] = calls.into_iter().map(|(name, a)| {
            let args: Value = serde_json::from_str(&a).unwrap_or(json!({}));
            json!({"function": {"name": name, "arguments": args}})
        }).collect();
    }
    if !thinking.is_empty() {
        msg["anthropic_thinking"] = Value::from(thinking);
    }
    usage.output = out_tokens;
    Ok(Reply { msg, prompt, total: prompt + out_tokens, usage, plan_pct: None })
}

/// One streamed chat call to whichever provider runs the model.
#[allow(clippy::too_many_arguments)]
/// `think`: "" off, "on" the model's default, or an effort level "low" | "medium" | "high".
pub fn chat(p: &Provider, model: &str, messages: &[Value], tools: &[Value], think: &str, ctx: usize,
            keep_alive: &str, on: &mut dyn FnMut(bool, &str) -> bool) -> Result<Reply, Error> {
    chat_raw(p, model, messages, tools, think, ctx, keep_alive, on).map_err(|e| explain(p, e))
}

/// Turn the errors a newcomer will actually hit into what to do about them.
fn explain(p: &Provider, e: Error) -> Error {
    let n = &p.name;
    match &e {
        Error::Other(m) if !p.local && (m.starts_with("HTTP 401") || m.starts_with("HTTP 403")) => Error::Other(format!(
            "{n} rejected the API key ({}). Fix it with `qh login {n}` (or /provider add {n}), or pick another model with /model.",
            &m[..8])),
        Error::Other(m) if p.local && p.kind == Kind::Ollama && m.starts_with("HTTP 401") => Error::Other(
            "Ollama isn't signed in to ollama.com, which cloud models need: run `ollama signin` (or sign in from the Ollama app).".into()),
        Error::Other(m) if m.starts_with("HTTP 402") => Error::Other(format!(
            "{n} says the account is out of credit (HTTP 402). Top it up, or pick a free/local model with /model.")),
        // Other, not Connect: retrying or falling back can't help when nothing was ever set up
        Error::Connect(_) if p.local && p.kind == Kind::Ollama && !crate::setup::chosen() => Error::Other(
            "No model is set up on this computer yet: run `qh setup` to connect one (a cloud model or local Ollama), or pick one with /model.".into()),
        Error::Connect(m) if p.local && p.kind == Kind::Ollama => Error::Connect(format!(
            "{m}. Ollama isn't answering at {}: start it (`ollama serve` or the Ollama app), or run `qh setup`.", p.base)),
        _ => e,
    }
}

#[allow(clippy::too_many_arguments)]
fn chat_raw(p: &Provider, model: &str, messages: &[Value], tools: &[Value], think: &str, ctx: usize,
            keep_alive: &str, on: &mut dyn FnMut(bool, &str) -> bool) -> Result<Reply, Error> {
    let clean = strip_meta(messages);
    let messages = clean.as_slice();
    if p.kind == Kind::ChatGPT {
        return crate::chatgpt::chat(model, messages, tools, think, on);
    }
    if !p.local && p.key.is_empty() {
        return Err(Error::Other(format!("no key for {}: run /provider add {} (or qh login {})", p.name, p.name, p.name)));
    }
    match p.kind {
        Kind::Ollama => {
            let key = Some(p.key.as_str()).filter(|k| !k.is_empty());
            let caps = crate::tier::caps(&p.base, model);
            let think = if caps.thinking { think } else { "" }; // a model without thinking rejects the flag
            if !tools.is_empty() && !caps.tools {
                let wrapped = crate::textcall::wrap(messages, tools);
                let mut r = ollama(&p.base, key, model, &wrapped, &[], think, ctx, keep_alive, on)?;
                crate::textcall::unwrap(&mut r.msg, tools);
                return Ok(r);
            }
            ollama(&p.base, key, model, messages, tools, think, ctx, keep_alive, on)
        }
        Kind::OpenAI => openai(&p.base, &p.key, model, messages, tools, think, on),
        Kind::Anthropic => anthropic(&p.base, &p.key, model, messages, tools, think, on),
        Kind::ChatGPT => unreachable!("handled above"),
    }
}

/// Worth retrying: the server was briefly unreachable, overloaded or still loading the model.
pub fn transient(e: &Error) -> bool {
    match e {
        Error::Connect(_) => true,
        // worth a wait only when it's short; a long one goes to the fallback model or the user
        Error::Limited(_, wait) => wait.is_none_or(|w| w <= 30),
        Error::Other(m) => {
            let m = m.to_lowercase();
            ["http 429", "http 500", "http 502", "http 503", "http 504", "http 529", "overloaded", "loading model",
             "unexpected eof", "connection reset", "timed out"].iter().any(|k| m.contains(k))
        }
        Error::Cancelled => false,
    }
}

fn tag_names(url: &str, secs: u64) -> Vec<String> {
    let r = http().get(url).timeout(Duration::from_secs(secs)).call();
    let Some(v) = r.ok().and_then(|r| r.into_string().ok()).and_then(|t| serde_json::from_str::<Value>(&t).ok()) else {
        return vec![];
    };
    v["models"].as_array().map(|a| a.iter().filter_map(|m| m["name"].as_str().map(String::from)).collect()).unwrap_or_default()
}

/// Local models plus the ollama.com cloud catalog, named the way the local daemon accepts them
/// (`gpt-oss:20b` → `gpt-oss:20b-cloud`, `glm-5.2` → `glm-5.2:cloud`). The cloud list is fetched once.
pub fn list_models(host: &str) -> Vec<String> {
    static CLOUD: OnceLock<Vec<String>> = OnceLock::new();
    let mut out = tag_names(&format!("{}/api/tags", host.trim_end_matches('/')), 3);
    let cloud = CLOUD.get_or_init(|| {
        let mut v: Vec<String> = tag_names("https://ollama.com/api/tags", 5)
            .into_iter()
            .map(|n| if n.contains(':') { format!("{n}-cloud") } else { format!("{n}:cloud") })
            .collect();
        v.sort();
        v
    });
    for c in cloud {
        if !out.contains(c) {
            out.push(c.clone());
        }
    }
    out
}

pub fn is_cloud(model: &str) -> bool {
    model.ends_with("cloud")
}

/// A cloud model's real context window from Ollama's /api/show, cached per name. Local models
/// keep the configured window (it is what fits in VRAM). `fetch: false` only reads the cache,
/// so the UI never waits on the network.
pub fn cloud_ctx(host: &str, model: &str, fetch: bool) -> Option<usize> {
    static CACHE: OnceLock<std::sync::Mutex<BTreeMap<String, Option<usize>>>> = OnceLock::new();
    if !is_cloud(model) {
        return None;
    }
    let cache = CACHE.get_or_init(Default::default);
    if let Some(v) = cache.lock().unwrap().get(model) {
        return *v;
    }
    if !fetch {
        return None;
    }
    let url = format!("{}/api/show", host.trim_end_matches('/'));
    let v = http()
        .post(&url)
        .timeout(Duration::from_secs(8))
        .send_string(&json!({ "model": model }).to_string())
        .ok()
        .and_then(|r| r.into_string().ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| {
            v["model_info"].as_object()?.iter().find(|(k, _)| k.ends_with(".context_length")).and_then(|(_, n)| n.as_u64())
        })
        .map(|n| n as usize);
    cache.lock().unwrap().insert(model.to_string(), v);
    v
}

#[cfg(test)]
mod image_tests {
    use super::*;

    fn user_with(img: &str) -> Vec<Value> {
        vec![json!({"role": "system", "content": "sys"}),
             json!({"role": "user", "content": "what is this?", "images": [img]})]
    }

    #[test]
    fn openai_sends_images_as_data_urls() {
        let jpg = crate::image::b64(b"\xff\xd8\xff\xe0abc");
        let out = to_openai(&user_with(&jpg));
        let c = &out[1]["content"];
        assert_eq!(c[0], json!({"type": "text", "text": "what is this?"}));
        assert_eq!(c[1]["type"], "image_url");
        assert_eq!(c[1]["image_url"]["url"], format!("data:image/jpeg;base64,{jpg}"));
    }

    #[test]
    fn anthropic_sends_image_blocks() {
        let png = crate::image::b64(b"\x89PNG\r\n\x1a\n");
        let (system, out) = to_anthropic(&user_with(&png));
        assert_eq!(system, "sys");
        let b = &out[0]["content"];
        assert_eq!(b[0]["type"], "text");
        assert_eq!(b[1], json!({"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": png}}));
    }

    #[test]
    fn btw_key_is_stripped_for_all_backends() {
        let msgs = vec![
            json!({"role": "system", "content": "sys"}),
            json!({"role": "user", "content": "[side chat, for context only — no reply needed]\nQ: x\nA: y",
                   "btw": {"title": "btw: test · 1 question"}}),
        ];
        let ol = ollama_body("qwen3", &msgs, &[], "", 8192, "5m");
        assert!(ol["messages"][1].get("btw").is_none(), "ollama: {ol}");
        assert_eq!(ol["messages"][1]["content"], msgs[1]["content"]);
        let oa = to_openai(&msgs);
        assert!(oa[1].get("btw").is_none(), "openai: {oa:?}");
        assert_eq!(oa[1]["content"], msgs[1]["content"]);
        let (_, an) = to_anthropic(&msgs);
        assert!(an[0].get("btw").is_none(), "anthropic: {an:?}");
        assert_eq!(an[0]["content"][0]["text"], msgs[1]["content"]);
    }
}
