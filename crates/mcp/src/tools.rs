//! What the tools do. Everything here runs on the UI thread with the application model at hand
//! ([`Host`]); results are JSON values for the client.

use crate::args::Args;
use crate::catalog::{self, Tool};
use schwaetz_client::ChatKind;
use schwaetz_core::buffer::Buffer;
use schwaetz_core::services::{ScriptHost, SearchQuery};
use schwaetz_core::{App, BufferId, BufferKind, ConnState, Line, LineFlags, LineKind, NotifyLevel, time};
use schwaetz_net::NetworkId;
use schwaetz_proto::{Message, Tags, format};
use serde_json::{Map, Value, json};

/// What the tools need from the UI besides the model.
pub trait Host {
    fn app(&mut self) -> &mut App;
    /// The scripting host and the model it works on, when scripting is available.
    fn scripts(&mut self) -> Option<(&mut App, &mut dyn ScriptHost)>;
    /// Runs text as if typed into a buffer (scripts see it first, then commands and aliases).
    fn input(&mut self, buffer: BufferId, text: &str);
    /// Replaces a buffer's unsent input; with `focus`, also shows the buffer.
    fn set_draft(&mut self, buffer: BufferId, text: &str, focus: bool);
    /// Shows a buffer in the window.
    fn show_buffer(&mut self, buffer: BufferId);
    fn notify(&mut self, title: &str, body: &str);
}

/// The answer to a call: right away, or once a matching message arrives.
pub enum Outcome {
    Done(Result<Value, String>),
    Wait(Waiter),
}

impl From<Result<Value, String>> for Outcome {
    fn from(r: Result<Value, String>) -> Self {
        Outcome::Done(r)
    }
}

/// Runs a tool. Unknown tools and bad arguments are errors for the client to read.
pub fn call(host: &mut dyn Host, name: &str, args: &Map<String, Value>) -> Outcome {
    let Some(tool) = catalog::tool(name) else { return Outcome::Done(Err(format!("Unknown tool: {name}"))) };
    let a = match Args::new(tool, args) {
        Ok(a) => a,
        Err(e) => return Outcome::Done(Err(e)),
    };
    match name {
        "wait_for_message" => match wait_for_message(host.app(), &a) {
            Ok(w) => Outcome::Wait(w),
            Err(e) => Outcome::Done(Err(e)),
        },
        _ => run(host, tool, &a).into(),
    }
}

fn run(host: &mut dyn Host, tool: &Tool, a: &Args) -> Result<Value, String> {
    match tool.name {
        "list_buffers" => list_buffers(host.app(), a),
        "read_messages" => read_messages(host.app(), a),
        "catch_up" => catch_up(host.app(), a),
        "search_history" => search_history(host.app(), a),
        "channel_info" => channel_info(host.app(), a),
        "list_members" => list_members(host.app(), a),
        "user_info" => user_info(host.app(), a),
        "send_message" => send_message(host.app(), a),
        "draft_message" => draft_message(host, a),
        "react" => react(host.app(), a),
        "run_command" => run_command(host, a),
        "mark_read" => mark_read(host.app(), a),
        "open_buffer" => open_buffer(host, a),
        "join_channel" => join_channel(host.app(), a),
        "leave_channel" => leave_channel(host.app(), a),
        "connect_network" => connect_network(host.app(), a),
        "disconnect_network" => disconnect_network(host.app(), a),
        "show_notification" => {
            host.notify(a.req_str("title")?, a.str("body")?.unwrap_or(""));
            Ok(json!({ "shown": true }))
        }
        "scripting_api" => Ok(scripting_api(host)),
        "list_scripts" => with_scripts(host, |app, h| Ok(list_scripts(app, h))),
        "read_script" => with_scripts(host, |app, h| read_script(app, h, a)),
        "write_script" => with_scripts(host, |app, h| write_script(app, h, a)),
        "delete_script" => with_scripts(host, |app, h| delete_script(app, h, a)),
        "script_output" => script_output(host.app(), a),
        other => Err(format!("{other} is not implemented.")),
    }
}

// ----- shared helpers ---------------------------------------------------------------------------

fn kind_name(k: LineKind) -> &'static str {
    match k {
        LineKind::Message => "message",
        LineKind::Action => "action",
        LineKind::Notice => "notice",
        LineKind::Join => "join",
        LineKind::Part => "part",
        LineKind::Quit => "quit",
        LineKind::Kick => "kick",
        LineKind::Nick => "nick",
        LineKind::Mode => "mode",
        LineKind::Topic => "topic",
        LineKind::Invite => "invite",
        LineKind::Status => "status",
        LineKind::Error => "error",
        LineKind::Server => "server",
        LineKind::Motd => "motd",
        LineKind::Ctcp => "ctcp",
        LineKind::System => "system",
        LineKind::Netsplit => "netsplit",
    }
}

fn buffer_kind(k: BufferKind) -> &'static str {
    match k {
        BufferKind::Server => "server",
        BufferKind::Channel => "channel",
        BufferKind::Query => "query",
        BufferKind::Special => "special",
    }
}

fn conn_name(c: ConnState) -> &'static str {
    match c {
        ConnState::Disconnected => "disconnected",
        ConnState::Connecting => "connecting",
        ConnState::Connected => "registering",
        ConnState::Ready => "connected",
    }
}

/// A chat line for the client: formatting removed, flags only when set.
pub fn line_json(l: &Line) -> Value {
    let mut o = Map::new();
    o.insert("time".into(), time::iso8601(l.time).into());
    o.insert("kind".into(), kind_name(l.kind).into());
    if !l.nick.is_empty() {
        o.insert("nick".into(), l.display_nick().into());
        if l.display_nick() != &*l.nick && !l.display_nick().eq_ignore_ascii_case(&l.nick) {
            o.insert("login".into(), (*l.nick).into());
        }
    }
    if let Some(p) = l.prefix {
        o.insert("prefix".into(), p.to_string().into());
    }
    o.insert("text".into(), format::strip(&l.text).into());
    let flag = |o: &mut Map<String, Value>, key: &str, f: u16| {
        if l.flags.has(f) {
            o.insert(key.into(), true.into());
        }
    };
    flag(&mut o, "own", LineFlags::OWN);
    flag(&mut o, "highlight", LineFlags::HIGHLIGHT);
    flag(&mut o, "deleted", LineFlags::DELETED);
    flag(&mut o, "bot", LineFlags::BOT);
    if let Some(x) = l.extra.as_deref() {
        if let Some(m) = &x.msgid {
            o.insert("msgid".into(), m.clone().into());
        }
        if let Some((msgid, nick, excerpt)) = &x.reply_to {
            o.insert("reply_to".into(), json!({ "msgid": msgid, "nick": nick, "excerpt": excerpt }));
        }
        if !x.reactions.is_empty() {
            let r: Vec<Value> = x.reactions.iter().map(|(r, nicks)| json!({ "reaction": r, "by": nicks })).collect();
            o.insert("reactions".into(), r.into());
        }
        if let Some(a) = &x.account {
            o.insert("account".into(), a.clone().into());
        }
    }
    Value::Object(o)
}

/// A line with the buffer it belongs to.
fn located(network: &str, buffer: &str, l: &Line) -> Value {
    let mut v = line_json(l);
    if let Value::Object(o) = &mut v {
        o.insert("network".into(), network.into());
        o.insert("buffer".into(), buffer.into());
    }
    v
}

fn network_name(app: &App, id: BufferId) -> String {
    app.network_of(id).map(|n| n.display_name().to_owned()).unwrap_or_default()
}

fn network_names(app: &App) -> String {
    let names: Vec<&str> = app.network_order().iter().map(|n| n.display_name()).collect();
    if names.is_empty() { "none configured".into() } else { names.join(", ") }
}

fn find_network(app: &App, name: &str) -> Result<NetworkId, String> {
    app.network_by_name(name).ok_or_else(|| format!("No network named \"{name}\". Networks: {}.", network_names(app)))
}

/// Finds a buffer by name, on one network or (when unique) on any.
fn resolve(app: &App, network: Option<&str>, name: &str) -> Result<BufferId, String> {
    if let Some(net_name) = network {
        let net = find_network(app, net_name)?;
        let n = app.network(net).ok_or("The network is gone.")?;
        if name.eq_ignore_ascii_case(n.display_name()) || name.eq_ignore_ascii_case(&n.cfg.name) {
            return Ok(n.server_buffer);
        }
        return app
            .find_buffer(net, name)
            .ok_or_else(|| format!("No buffer \"{name}\" on {}. list_buffers shows what there is.", n.display_name()));
    }
    let matches: Vec<&Buffer> = app
        .buffers()
        .iter()
        .filter(|b| match b.kind {
            BufferKind::Server => app
                .network_of(b.id)
                .is_some_and(|n| n.display_name().eq_ignore_ascii_case(name) || n.cfg.name.eq_ignore_ascii_case(name)),
            _ => b.name.eq_ignore_ascii_case(name),
        })
        .collect();
    match matches[..] {
        [b] => Ok(b.id),
        [] => Err(format!("No buffer named \"{name}\". list_buffers shows what there is.")),
        _ => {
            let nets: Vec<String> = matches.iter().map(|b| network_name(app, b.id)).collect();
            Err(format!("\"{name}\" exists on several networks ({}): give the network.", nets.join(", ")))
        }
    }
}

fn resolve_arg(app: &App, a: &Args) -> Result<BufferId, String> {
    resolve(app, a.str("network")?, a.req_str("buffer")?)
}

fn buffer_json(app: &App, b: &Buffer) -> Value {
    let mut o = json!({
        "buffer": b.name,
        "kind": buffer_kind(b.kind),
        "unread": b.unread,
        "highlights": b.highlights,
    });
    if matches!(b.kind, BufferKind::Channel | BufferKind::Query) {
        o["joined"] = b.joined.into();
    }
    if b.id == app.active {
        o["active"] = true.into();
    }
    if b.notify != NotifyLevel::Default {
        o["notify"] = match b.notify {
            NotifyLevel::All => "all",
            NotifyLevel::HighlightsOnly => "highlights",
            NotifyLevel::Mute => "muted",
            NotifyLevel::Default => "default",
        }
        .into();
    }
    if let Some(s) = &b.stream {
        o["live"] = s.live.into();
        if s.live {
            o["stream"] = s.what().into();
        }
    }
    o
}

/// The buffers a tool works on: one named, all of a network, or all.
fn targets(app: &App, a: &Args) -> Result<Vec<BufferId>, String> {
    let network = a.str("network")?;
    if let Some(name) = a.str("buffer")? {
        return Ok(vec![resolve(app, network, name)?]);
    }
    let net = network.map(|n| find_network(app, n)).transpose()?;
    Ok(app.buffers().iter().filter(|b| net.is_none() || b.network == net).map(|b| b.id).collect())
}

fn is_chat(b: &Buffer) -> bool {
    matches!(b.kind, BufferKind::Channel | BufferKind::Query)
}

fn shown(l: &Line, events: bool) -> bool {
    !l.flags.has(LineFlags::FILTERED) && (events || l.kind.is_message())
}

// ----- read -------------------------------------------------------------------------------------

fn list_buffers(app: &mut App, a: &Args) -> Result<Value, String> {
    let only = a.str("network")?.map(|n| find_network(app, n)).transpose()?;
    let unread_only = a.bool("unread_only")?;
    let order = app.sidebar_order();
    let mut networks = Vec::new();
    for n in app.network_order() {
        if only.is_some_and(|o| o != n.id) {
            continue;
        }
        let buffers: Vec<Value> = order
            .iter()
            .filter_map(|id| app.buffer(*id))
            .filter(|b| b.network == Some(n.id) && (!unread_only || b.unread > 0 || b.highlights > 0))
            .map(|b| buffer_json(app, b))
            .collect();
        let mut o = json!({
            "network": n.display_name(),
            "kind": format!("{:?}", n.cfg.kind).to_lowercase(),
            "state": conn_name(n.conn),
            "nick": n.session.nick(),
            "buffers": buffers,
        });
        if let Some(s) = &n.server {
            o["server"] = format!("{}:{}", s.host, s.port).into();
            o["tls"] = s.tls.into();
        }
        if let Some(e) = n.last_error.as_ref().filter(|_| n.conn != ConnState::Ready) {
            o["last_error"] = e.clone().into();
        }
        networks.push(o);
    }
    let mut out = json!({ "networks": networks });
    if only.is_none() {
        let special: Vec<Value> = app
            .buffers()
            .iter()
            .filter(|b| b.network.is_none() && (!unread_only || b.unread > 0))
            .map(|b| buffer_json(app, b))
            .collect();
        out["client_buffers"] = special.into();
    }
    Ok(out)
}

fn read_messages(app: &mut App, a: &Args) -> Result<Value, String> {
    let id = resolve_arg(app, a)?;
    let limit = a.int("limit")? as usize;
    let before = a.time("before", app.now)?;
    let after = a.time("after", app.now)?;
    let events = a.bool("include_events")?;
    let net = network_name(app, id);
    let b = app.buffer(id).ok_or("The buffer is gone.")?;
    let name = b.name.clone();
    let use_history = is_chat(b) && !net.is_empty();
    if use_history && let Some(h) = app.history_mut() {
        // Lines logged a moment ago are still on their way to the database.
        h.flush();
    }
    let b = app.buffer(id).ok_or("The buffer is gone.")?;
    let in_window =
        |l: &Line| shown(l, events) && before.is_none_or(|t| l.time < t) && after.is_none_or(|t| l.time > t);
    // Oldest time in memory: older lines come from the history.
    let oldest = b.lines.front().map_or(i64::MAX, |l| l.time);
    let memory: Vec<Line> = b.lines.iter().filter(|l| in_window(l)).cloned().collect();
    let forward = after.is_some() && before.is_none();
    let mut lines: Vec<Line> = Vec::new();
    if forward {
        let after = after.unwrap_or(0);
        if use_history && after < oldest {
            let mut from = after;
            while lines.len() < limit {
                let page = app.history_mut().map(|h| h.load_after(&net, &name, from, 200)).unwrap_or_default();
                let Some(last) = page.last().map(|l| l.time) else { break };
                lines.extend(page.into_iter().filter(|l| l.time < oldest && in_window(l)));
                if last >= oldest {
                    break;
                }
                from = last;
            }
        }
        lines.extend(memory);
        lines.truncate(limit);
    } else {
        lines = memory;
        if use_history && lines.len() < limit && after.is_none_or(|t| t < oldest) {
            let mut cutoff = before.map_or(oldest, |t| t.min(oldest));
            let mut older = Vec::new();
            while older.len() + lines.len() < limit {
                let page = app.history_mut().map(|h| h.load_before(&net, &name, cutoff, 200)).unwrap_or_default();
                let Some(first) = page.first().map(|l| l.time) else { break };
                let mut keep: Vec<Line> = page.into_iter().filter(|l| in_window(l)).collect();
                keep.append(&mut older);
                older = keep;
                if after.is_some_and(|t| first <= t) {
                    break;
                }
                cutoff = first;
            }
            older.append(&mut lines);
            lines = older;
        }
        let skip = lines.len().saturating_sub(limit);
        lines.drain(..skip);
    }
    let mut out = json!({
        "network": net,
        "buffer": name,
        "messages": lines.iter().map(line_json).collect::<Vec<_>>(),
    });
    if let (Some(first), Some(last)) = (lines.first(), lines.last()) {
        out["next_before"] = first.time.into();
        out["next_after"] = last.time.into();
    }
    Ok(out)
}

fn catch_up(app: &mut App, a: &Args) -> Result<Value, String> {
    let limit = a.int("limit")? as usize;
    let max = a.int("max_buffers")? as usize;
    let named = a.str("buffer")?.is_some();
    let mut ids: Vec<BufferId> = targets(app, a)?
        .into_iter()
        .filter(|id| app.buffer(*id).is_some_and(|b| named || b.unread > 0 || b.highlights > 0))
        .collect();
    let rank = |app: &App, id: &BufferId| app.buffer(*id).map_or((0, 0), |b| (b.highlights, b.unread));
    ids.sort_by_key(|x| std::cmp::Reverse(rank(app, x)));
    let total = ids.len();
    let mut buffers = Vec::new();
    for id in ids.into_iter().take(max) {
        let Some(b) = app.buffer(id) else { continue };
        let unread: Vec<&Line> = match b.read_marker {
            Some(m) => b.lines.iter().filter(|l| l.time > m && shown(l, false)).collect(),
            None => {
                let mut v: Vec<&Line> = b.lines.iter().filter(|l| shown(l, false)).collect();
                v.drain(..v.len().saturating_sub(b.unread as usize));
                v
            }
        };
        let skip = unread.len().saturating_sub(limit);
        let mut o = json!({
            "network": network_name(app, id),
            "buffer": b.name,
            "unread": b.unread,
            "highlights": b.highlights,
            "messages": unread[skip..].iter().map(|l| line_json(l)).collect::<Vec<_>>(),
        });
        if skip > 0 {
            o["older_unread_not_shown"] = skip.into();
        }
        if let Some(m) = b.read_marker {
            o["read_up_to"] = time::iso8601(m).into();
        }
        buffers.push(o);
    }
    let mut out = json!({ "buffers": buffers });
    if total > max {
        out["more_buffers"] = (total - max).into();
    }
    if total == 0 {
        out["note"] = "Nothing unread.".into();
    }
    Ok(out)
}

fn search_history(app: &mut App, a: &Args) -> Result<Value, String> {
    let now = app.now;
    let network = a.str("network")?;
    let network = network.map(|n| find_network(app, n).map(|id| network_name_of(app, id))).transpose()?;
    let q = SearchQuery {
        text: a.str("query")?.unwrap_or(""),
        network: network.as_deref(),
        buffer: a.str("buffer")?,
        nick: a.str("nick")?,
        after: a.time("after", now)?,
        before: a.time("before", now)?,
        limit: a.int("limit")? as usize,
    };
    if q.text.is_empty() && q.nick.is_none() && q.buffer.is_none() && q.after.is_none() && q.before.is_none() {
        return Err("Give words to search for, or a nick, buffer or time window.".into());
    }
    let h = app.history_mut().ok_or("Searching needs the message history, which is unavailable.")?;
    h.flush();
    let hits = h.find(&q);
    Ok(json!({
        "count": hits.len(),
        "messages": hits.iter().map(|(n, b, l)| located(n, b, l)).collect::<Vec<_>>(),
    }))
}

fn network_name_of(app: &App, id: NetworkId) -> String {
    app.network(id).map(|n| n.display_name().to_owned()).unwrap_or_default()
}

fn channel_info(app: &mut App, a: &Args) -> Result<Value, String> {
    let id = resolve_arg(app, a)?;
    let b = app.buffer(id).ok_or("The buffer is gone.")?;
    if b.kind != BufferKind::Channel {
        return Err(format!("\"{}\" is not a channel.", b.name));
    }
    let n = app.network_of(id).ok_or("The network is gone.")?;
    let mut o = json!({ "network": n.display_name(), "channel": b.name, "joined": b.joined });
    if let Some(c) = n.session.channel(&b.name) {
        if let Some(t) = &c.topic {
            o["topic"] = format::strip(t).into();
        }
        if let Some(by) = &c.topic_set_by {
            o["topic_set_by"] = by.clone().into();
        }
        if let Some(t) = c.topic_time {
            o["topic_set_at"] = time::iso8601(t).into();
        }
        if !c.modes.is_empty() {
            o["modes"] = c.mode_string().into();
        }
        o["members"] = c.members.len().into();
    }
    let typing = b.typing_nicks(app.now);
    if !typing.is_empty() {
        o["typing"] = json!(typing);
    }
    if !b.room_state.is_empty() {
        let rs: Map<String, Value> = b.room_state.iter().map(|(k, v)| (k.clone(), Value::from(v.clone()))).collect();
        o["room_state"] = rs.into();
    }
    if let Some(s) = &b.stream {
        let mut st = json!({ "live": s.live, "title": s.title, "game": s.game });
        if s.live {
            st["viewers"] = s.viewers.into();
            st["started_at"] = s.started_at.clone().into();
        }
        if !s.shared_with.is_empty() {
            st["shared_chat_with"] = json!(s.shared_with);
        }
        o["stream"] = st;
    }
    if let Some(url) = app.twitch_stream_url(id) {
        o["url"] = url.into();
    }
    Ok(o)
}

fn list_members(app: &mut App, a: &Args) -> Result<Value, String> {
    let id = resolve_arg(app, a)?;
    let limit = a.int("limit")? as usize;
    let filter = a.str("filter")?.map(str::to_lowercase);
    let b = app.buffer(id).ok_or("The buffer is gone.")?;
    let n = app.network_of(id).ok_or("The network is gone.")?;
    let c = n.session.channel(&b.name).ok_or_else(|| format!("Not in {} (or it is not a channel).", b.name))?;
    let members: Vec<_> = c
        .sorted_members(n.session.isupport())
        .into_iter()
        .filter(|m| filter.as_ref().is_none_or(|f| m.nick.to_lowercase().contains(f)))
        .collect();
    let list: Vec<Value> = members
        .iter()
        .take(limit)
        .map(|m| {
            let mut o = json!({ "nick": m.nick });
            if !m.prefixes.is_empty() {
                o["prefix"] = m.prefixes.iter().collect::<String>().into();
            }
            if let Some(u) = n.session.user(&m.nick) {
                if let Some(acc) = &u.account {
                    o["account"] = acc.clone().into();
                }
                if let Some(away) = &u.away {
                    o["away"] = away.clone().into();
                }
                if u.bot {
                    o["bot"] = true.into();
                }
            }
            o
        })
        .collect();
    Ok(json!({ "network": n.display_name(), "channel": b.name, "count": members.len(), "members": list }))
}

fn user_info(app: &mut App, a: &Args) -> Result<Value, String> {
    let nick = a.req_str("nick")?;
    let only = a.str("network")?.map(|n| find_network(app, n)).transpose()?;
    let mut found = Vec::new();
    for n in app.network_order() {
        if only.is_some_and(|o| o != n.id) {
            continue;
        }
        let s = &n.session;
        let folded = s.fold(nick);
        let channels: Vec<Value> = s
            .channels()
            .filter_map(|c| c.members.get(&folded).map(|m| (c, m)))
            .map(|(c, m)| {
                let prefix: String = m.prefixes.iter().collect();
                json!({ "channel": c.name, "prefix": prefix })
            })
            .collect();
        let spoke: Vec<Value> = app
            .buffers()
            .iter()
            .filter(|b| b.network == Some(n.id))
            .filter_map(|b| b.last_spoke.get(&folded).map(|t| json!({ "buffer": b.name, "time": time::iso8601(*t) })))
            .collect();
        let user = s.user(nick);
        if user.is_none() && channels.is_empty() && spoke.is_empty() {
            continue;
        }
        let mut o = json!({ "network": n.display_name(), "channels": channels, "last_spoke": spoke });
        if s.is_me(nick) {
            o["is_you"] = true.into();
        }
        if let Some(u) = user {
            o["nick"] = u.nick.clone().into();
            for (k, v) in [
                ("user", &u.user),
                ("host", &u.host),
                ("realname", &u.realname),
                ("account", &u.account),
                ("away", &u.away),
            ] {
                if let Some(v) = v {
                    o[k] = v.clone().into();
                }
            }
            if u.bot {
                o["bot"] = true.into();
            }
        }
        found.push(o);
    }
    if found.is_empty() {
        return Ok(
            json!({ "nick": nick, "known": false, "note": "Not seen in any joined channel. search_history with this nick finds what they said before." }),
        );
    }
    Ok(json!({ "nick": nick, "known": true, "networks": found }))
}

// ----- write ------------------------------------------------------------------------------------

/// The network to send on, connected and allowed to talk.
fn ready_network(app: &App, name: &str) -> Result<NetworkId, String> {
    let id = find_network(app, name)?;
    let n = app.network(id).ok_or("The network is gone.")?;
    if n.conn != ConnState::Ready {
        return Err(format!("{} is not connected (state: {}).", n.display_name(), conn_name(n.conn)));
    }
    if n.is_twitch() && n.session.nick().starts_with("justinfan") {
        return Err(format!("{} is signed in anonymously and can only read.", n.display_name()));
    }
    Ok(id)
}

fn send_message(app: &mut App, a: &Args) -> Result<Value, String> {
    let net = ready_network(app, a.req_str("network")?)?;
    let target = a.req_str("target")?.trim();
    let text = a.text("text")?.unwrap_or("").trim_end_matches(['\r', '\n']);
    if text.trim().is_empty() {
        return Err("The message is empty.".into());
    }
    if target.contains([' ', ',', '\r', '\n']) {
        return Err(format!("\"{target}\" is not a channel or nick."));
    }
    let kind = if a.bool("action")? { ChatKind::Action } else { ChatKind::Privmsg };
    let n = app.network(net).ok_or("The network is gone.")?;
    let mut tags = Tags::new();
    if let Some(msgid) = a.str("reply_to")? {
        if n.is_twitch() {
            tags.insert("reply-parent-msg-id", msgid);
        } else if n.session.has_cap("message-tags") && !n.session.isupport().tag_denied("+draft/reply") {
            tags.insert("+draft/reply", msgid);
        } else {
            return Err(format!("{} does not support replies; send without reply_to.", n.display_name()));
        }
    }
    let messages: usize = text.lines().map(|l| n.session.message_ranges(kind, target, l).len().max(1)).sum();
    let network = n.display_name().to_owned();
    app.send_chat(net, kind, target, text, tags);
    Ok(json!({ "sent": true, "network": network, "target": target, "messages": messages }))
}

fn draft_message(host: &mut dyn Host, a: &Args) -> Result<Value, String> {
    let app = host.app();
    let id = resolve_arg(app, a)?;
    let text = a.text("text")?.unwrap_or("");
    let (network, buffer) = (network_name(app, id), app.buffer(id).map(|b| b.name.clone()).unwrap_or_default());
    host.set_draft(id, text, a.bool("focus")?);
    Ok(json!({
        "drafted": true,
        "network": network,
        "buffer": buffer,
        "note": "The text is in the input box; nothing was sent. The user sends it with Enter.",
    }))
}

fn react(app: &mut App, a: &Args) -> Result<Value, String> {
    let id = resolve_arg(app, a)?;
    let msgid = a.req_str("msgid")?;
    let reaction = a.req_str("reaction")?;
    let b = app.buffer(id).ok_or("The buffer is gone.")?;
    if !is_chat(b) {
        return Err(format!("\"{}\" is not a channel or conversation.", b.name));
    }
    let n = app.network_of(id).ok_or("The network is gone.")?;
    ready_network(app, n.display_name())?;
    if n.is_twitch() || !n.session.has_cap("message-tags") || n.session.isupport().tag_denied("+draft/react") {
        return Err(format!("{} does not support reactions.", n.display_name()));
    }
    app.react(id, msgid, reaction);
    Ok(json!({ "reacted": true }))
}

/// The newest line id in any buffer (line ids only grow).
fn newest_line_id(app: &App) -> u64 {
    app.buffers().iter().filter_map(|b| b.lines.back()).map(|l| l.id).max().unwrap_or(0)
}

fn run_command(host: &mut dyn Host, a: &Args) -> Result<Value, String> {
    let command = a.req_str("command")?.trim();
    if !command.starts_with('/') || command.starts_with("//") {
        return Err("A command starts with /. To send text, use send_message.".into());
    }
    if command.contains(['\r', '\n']) {
        return Err("Run one command at a time.".into());
    }
    let app = host.app();
    let id = match (a.str("buffer")?, a.str("network")?) {
        (Some(_), network) => resolve(app, network, a.req_str("buffer")?)?,
        (None, Some(net)) => {
            let net = find_network(app, net)?;
            app.network(net).map(|n| n.server_buffer).ok_or("The network is gone.")?
        }
        (None, None) => app.active,
    };
    let mark = newest_line_id(app);
    host.input(id, command);
    let app = host.app();
    let mut printed = Vec::new();
    for b in app.buffers() {
        let net = network_name(app, b.id);
        printed.extend(b.lines.iter().filter(|l| l.id > mark).map(|l| (l.id, located(&net, &b.name, l))));
    }
    printed.sort_by_key(|(id, _)| *id);
    let shown: Vec<Value> = printed.into_iter().take(100).map(|(_, v)| v).collect();
    Ok(json!({ "ran": command, "in": app.buffer(id).map(|b| b.name.clone()), "output": shown }))
}

fn mark_read(app: &mut App, a: &Args) -> Result<Value, String> {
    let ids = targets(app, a)?;
    let mut marked = 0;
    for id in ids {
        if app.buffer(id).is_some_and(|b| b.unread > 0 || b.highlights > 0) {
            marked += 1;
        }
        app.mark_read(id);
    }
    Ok(json!({ "marked": marked }))
}

// ----- watch ------------------------------------------------------------------------------------

/// A pending `wait_for_message`.
pub struct Waiter {
    network: Option<NetworkId>,
    buffer: Option<BufferId>,
    pattern: Option<regex_lite::Regex>,
    nick: Option<String>,
    mentions_me: bool,
    include_own: bool,
    /// Unix ms.
    pub deadline: i64,
}

impl Waiter {
    /// The answer if this new line is what is waited for.
    pub fn check(&self, app: &App, buffer: BufferId, line_id: u64) -> Option<Value> {
        if self.buffer.is_some_and(|b| b != buffer) {
            return None;
        }
        let b = app.buffer(buffer)?;
        if self.network.is_some() && b.network != self.network {
            return None;
        }
        let l = b.lines.iter().rev().find(|l| l.id == line_id)?;
        let fits = shown(l, false)
            && !l.flags.has(LineFlags::HISTORY)
            && (self.include_own || !l.flags.has(LineFlags::OWN))
            && (!self.mentions_me || l.flags.has(LineFlags::HIGHLIGHT))
            && self
                .nick
                .as_deref()
                .is_none_or(|n| l.nick.eq_ignore_ascii_case(n) || l.display_nick().eq_ignore_ascii_case(n))
            && self.pattern.as_ref().is_none_or(|p| p.is_match(&format::strip(&l.text)));
        fits.then(|| json!({ "matched": true, "message": located(&network_name(app, buffer), &b.name, l) }))
    }

    pub fn timed_out() -> Value {
        json!({ "matched": false, "timed_out": true })
    }
}

fn wait_for_message(app: &mut App, a: &Args) -> Result<Waiter, String> {
    let network = a.str("network")?.map(|n| find_network(app, n)).transpose()?;
    let buffer = match a.str("buffer")? {
        Some(name) => Some(resolve(app, a.str("network")?, name)?),
        None => None,
    };
    let pattern = match a.str("pattern")? {
        Some(p) => Some(regex_lite::Regex::new(&format!("(?i){p}")).map_err(|e| format!("Bad pattern: {e}"))?),
        None => None,
    };
    Ok(Waiter {
        network,
        buffer,
        pattern,
        nick: a.str("nick")?.map(str::to_owned),
        mentions_me: a.bool("mentions_me")?,
        include_own: a.bool("include_own")?,
        deadline: app.now + a.int("timeout_seconds")? * 1000,
    })
}

// ----- client -----------------------------------------------------------------------------------

fn open_buffer(host: &mut dyn Host, a: &Args) -> Result<Value, String> {
    let app = host.app();
    let name = a.req_str("buffer")?;
    let network = a.str("network")?;
    let id = match resolve(app, network, name) {
        Ok(id) => id,
        Err(e) => {
            // A nick on a given network: open a conversation with them.
            let Some(net) = network.map(|n| find_network(app, n)).transpose()? else { return Err(e) };
            let n = app.network(net).ok_or("The network is gone.")?;
            if n.session.is_channel(name) || n.is_twitch() || name.contains([' ', ',']) {
                return Err(format!("{e} Join a channel with join_channel."));
            }
            app.buffer_for(net, name)
        }
    };
    host.show_buffer(id);
    let app = host.app();
    Ok(json!({ "shown": true, "network": network_name(app, id), "buffer": app.buffer(id).map(|b| b.name.clone()) }))
}

fn channel_name(app: &App, net: NetworkId, name: &str) -> Result<String, String> {
    let n = app.network(net).ok_or("The network is gone.")?;
    if name.is_empty() || name.contains([' ', ',', '\r', '\n', '\x07']) {
        return Err(format!("\"{name}\" is not a channel name."));
    }
    Ok(if n.session.is_channel(name) { name.to_owned() } else { format!("#{name}") })
}

fn join_channel(app: &mut App, a: &Args) -> Result<Value, String> {
    let net = ready_network(app, a.req_str("network")?)?;
    let chan = channel_name(app, net, a.req_str("channel")?)?;
    let mut params = vec![chan.clone()];
    if let Some(key) = a.str("key")? {
        params.push(key.to_owned());
    }
    app.send_raw(net, Message::new("JOIN", params));
    Ok(json!({ "requested": true, "channel": chan, "note": "The server confirms the join shortly." }))
}

fn leave_channel(app: &mut App, a: &Args) -> Result<Value, String> {
    let net = ready_network(app, a.req_str("network")?)?;
    let chan = channel_name(app, net, a.req_str("channel")?)?;
    let n = app.network(net).ok_or("The network is gone.")?;
    if n.session.channel(&chan).is_none() {
        return Err(format!("Not in {chan}."));
    }
    let reason = a.str("message")?.map(str::to_owned).unwrap_or_else(|| app.config.general.part_message.clone());
    let mut params = vec![chan.clone()];
    if !reason.is_empty() {
        params.push(reason);
    }
    app.send_raw(net, Message::new("PART", params));
    Ok(json!({ "left": chan }))
}

fn connect_network(app: &mut App, a: &Args) -> Result<Value, String> {
    let net = find_network(app, a.req_str("network")?)?;
    let n = app.network(net).ok_or("The network is gone.")?;
    let name = n.display_name().to_owned();
    match n.conn {
        ConnState::Disconnected if n.retry_at.is_some() => app.reconnect_now(net),
        ConnState::Disconnected => app.connect(net),
        state => {
            return Ok(
                json!({ "network": name, "state": conn_name(state), "note": "Already connected or connecting." }),
            );
        }
    }
    Ok(json!({ "network": name, "state": "connecting" }))
}

fn disconnect_network(app: &mut App, a: &Args) -> Result<Value, String> {
    let net = find_network(app, a.req_str("network")?)?;
    let n = app.network(net).ok_or("The network is gone.")?;
    let name = n.display_name().to_owned();
    if n.conn == ConnState::Disconnected && n.retry_at.is_none() {
        return Ok(json!({ "network": name, "state": "disconnected", "note": "It was not connected." }));
    }
    app.disconnect(net, a.str("message")?.map(str::to_owned));
    Ok(json!({ "network": name, "state": "disconnected" }))
}

// ----- scripts ----------------------------------------------------------------------------------

const SCRIPT_TYPES: &str = include_str!("../../../docs/schwaetz.d.ts");
const SCRIPT_GUIDE: &str = include_str!("../../../docs/scripting.md");

fn scripting_api(host: &mut dyn Host) -> Value {
    let folder = host.scripts().map(|(_, h)| h.dir().display().to_string());
    json!({ "guide": SCRIPT_GUIDE, "types": SCRIPT_TYPES, "folder": folder })
}

fn with_scripts(
    host: &mut dyn Host,
    f: impl FnOnce(&mut App, &mut dyn ScriptHost) -> Result<Value, String>,
) -> Result<Value, String> {
    let (app, h) = host.scripts().ok_or("Scripting is unavailable in this build of schwätz.")?;
    f(app, h)
}

fn script_json(s: &schwaetz_core::services::ScriptInfo) -> Value {
    let mut o = json!({
        "name": s.name,
        "file": s.file,
        "enabled": s.enabled,
        "running": s.running,
        "network_access": s.network,
        "commands": s.commands.iter().map(|c| format!("/{c}")).collect::<Vec<_>>(),
    });
    if let Some(e) = &s.error {
        o["error"] = e.clone().into();
    }
    o
}

fn list_scripts(app: &mut App, h: &mut dyn ScriptHost) -> Value {
    let list: Vec<Value> = h.list(app).iter().map(script_json).collect();
    json!({ "folder": h.dir().display().to_string(), "scripts": list })
}

/// The script file a name refers to ("greeter" or "greeter.ts").
fn find_script(app: &App, h: &dyn ScriptHost, name: &str) -> Result<schwaetz_core::services::ScriptInfo, String> {
    h.list(app)
        .into_iter()
        .find(|s| s.name.eq_ignore_ascii_case(name) || s.file.eq_ignore_ascii_case(name))
        .ok_or_else(|| format!("No script \"{name}\". list_scripts shows the scripts."))
}

fn read_script(app: &mut App, h: &mut dyn ScriptHost, a: &Args) -> Result<Value, String> {
    let s = find_script(app, h, a.req_str("name")?)?;
    let source = std::fs::read_to_string(h.dir().join(&s.file)).map_err(|e| format!("{}: {e}", s.file))?;
    Ok(json!({ "file": s.file, "source": source }))
}

/// Whether a file name is a plain script name in the scripts folder.
fn valid_script_file(file: &str) -> bool {
    let Some(stem) = file.strip_suffix(".ts").or_else(|| file.strip_suffix(".js")) else { return false };
    !stem.is_empty()
        && !stem.starts_with(['_', '.', '-'])
        && !stem.ends_with(".d")
        && stem.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn write_script(app: &mut App, h: &mut dyn ScriptHost, a: &Args) -> Result<Value, String> {
    let file = a.req_str("file")?.trim();
    if !valid_script_file(file) {
        return Err(
            "The file name must end in .ts or .js and use only letters, digits, - and _ (not starting with _).".into(),
        );
    }
    let source = a.text("source")?.unwrap_or("");
    // Another extension of the same name would load as a second script of that name.
    let stem = &file[..file.len() - 3];
    if let Ok(other) = find_script(app, h, stem)
        && !other.file.eq_ignore_ascii_case(file)
    {
        return Err(format!("{} already exists; write that file or delete it first.", other.file));
    }
    let path = h.dir().join(file);
    let existed = path.exists();
    std::fs::create_dir_all(h.dir()).map_err(|e| e.to_string())?;
    std::fs::write(&path, source).map_err(|e| format!("{}: {e}", path.display()))?;
    h.refresh(app);
    let info = find_script(app, h, file)?;
    let mut o = script_json(&info);
    o["created"] = (!existed).into();
    if !info.enabled {
        o["note"] = "This script is switched off in the settings, so it was not loaded.".into();
    }
    Ok(o)
}

fn delete_script(app: &mut App, h: &mut dyn ScriptHost, a: &Args) -> Result<Value, String> {
    let s = find_script(app, h, a.req_str("name")?)?;
    std::fs::remove_file(h.dir().join(&s.file)).map_err(|e| format!("{}: {e}", s.file))?;
    h.refresh(app);
    Ok(json!({ "deleted": s.file }))
}

fn script_output(app: &mut App, a: &Args) -> Result<Value, String> {
    let limit = a.int("limit")? as usize;
    let b = app.buffer(app.status_buffer).ok_or("The status buffer is gone.")?;
    let lines: Vec<&Line> = b.lines.iter().filter(|l| l.flags.has(LineFlags::SCRIPT)).collect();
    let skip = lines.len().saturating_sub(limit);
    let out: Vec<Value> = lines[skip..]
        .iter()
        .map(|l| json!({ "time": time::iso8601(l.time), "kind": kind_name(l.kind), "text": format::strip(&l.text) }))
        .collect();
    Ok(json!({ "lines": out }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn script_file_names() {
        for ok in ["greeter.ts", "a.js", "my-script_2.ts"] {
            assert!(valid_script_file(ok), "{ok}");
        }
        for bad in ["greeter", ".ts", "_hidden.ts", "../x.ts", "a/b.ts", "a\\b.js", "x.d.ts", "x.py", "a b.ts", "-x.ts"]
        {
            assert!(!valid_script_file(bad), "{bad}");
        }
    }
}
