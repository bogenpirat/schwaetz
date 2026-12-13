//! The tools driven against the application model with a simulated IRC server and a real
//! history database.

use schwaetz_core::services::ScriptHost;
use schwaetz_core::{App, BufferId, Config, NetworkConfig, NetworkKind};
use schwaetz_mcp::tools::{self, Host, Outcome};
use schwaetz_net::{NetCommand, NetEvent, NetworkId, ServerAddr};
use schwaetz_proto::Message;
use serde_json::{Map, Value, json};

const T0: i64 = 1_700_000_000_000;

struct TestHost {
    app: App,
    net: NetworkId,
    now: i64,
    shown: Vec<BufferId>,
    notes: Vec<(String, String)>,
}

impl Host for TestHost {
    fn app(&mut self) -> &mut App {
        &mut self.app
    }
    fn scripts(&mut self) -> Option<(&mut App, &mut dyn ScriptHost)> {
        None
    }
    fn input(&mut self, buffer: BufferId, text: &str) {
        self.app.input(buffer, text);
    }
    fn set_draft(&mut self, buffer: BufferId, text: &str, focus: bool) {
        self.app.buffer_mut(buffer).unwrap().input.draft = text.to_owned();
        if focus {
            self.show_buffer(buffer);
        }
    }
    fn show_buffer(&mut self, buffer: BufferId) {
        self.app.switch_to(buffer);
        self.shown.push(buffer);
    }
    fn notify(&mut self, title: &str, body: &str) {
        self.notes.push((title.into(), body.into()));
    }
}

impl TestHost {
    /// Connected as "me" to "Test" ("Other" stays disconnected), in #rust with op, voice and bob.
    fn new(name: &str) -> TestHost {
        let mut cfg = Config::default();
        cfg.general.nick = "me".into();
        cfg.general.log_to_files = false;
        cfg.general.scrollback_lines = 8;
        for n in ["Test", "Other"] {
            cfg.networks.push(NetworkConfig {
                name: n.into(),
                kind: NetworkKind::Irc,
                servers: vec!["irc.test:6667".into()],
                ..Default::default()
            });
        }
        let mut app = App::new(cfg);
        app.focused = false;
        app.track_new_lines = true;
        let dir = std::env::temp_dir().join(format!("schwaetz-mcp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = schwaetz_store::Store::open(&dir.join("h.sqlite"), None).unwrap();
        app.set_history(Box::new(store));
        let net = app.network_by_name("Test").unwrap();
        let mut h = TestHost { app, net, now: T0, shown: Vec::new(), notes: Vec::new() };
        h.app.connect(net);
        h.app.take_net_commands();
        let server = ServerAddr { host: "irc.test".into(), port: 6667, tls: false, accept_invalid_certs: false };
        h.app.on_net_event(NetEvent::Connected { id: net, server, tls: None }, h.now);
        h.lines(&[
            ":srv 001 me :Welcome",
            ":srv 005 me CHANTYPES=# PREFIX=(ov)@+ :are supported",
            ":srv 376 me :End of MOTD",
            ":me!u@h JOIN #rust",
            ":srv 353 me = #rust :@op +voice me bob",
            ":srv 366 me #rust :End",
            ":srv 332 me #rust :Rust \x02talk\x02",
            ":srv 333 me #rust op 1700000000",
        ]);
        h.sent();
        h
    }

    fn lines(&mut self, lines: &[&str]) {
        for l in lines {
            self.now += 1000;
            self.app.now = self.now;
            let msg = Message::parse(l).unwrap();
            self.app.on_net_event(NetEvent::Line { id: self.net, msg }, self.now);
        }
    }

    fn sent(&mut self) -> Vec<String> {
        self.app
            .take_net_commands()
            .into_iter()
            .filter_map(|c| match c {
                NetCommand::Send(_, m) => Some(m.to_line()),
                _ => None,
            })
            .collect()
    }

    fn call(&mut self, name: &str, args: Value) -> Result<Value, String> {
        let Value::Object(map) = args else { panic!("args must be an object") };
        match tools::call(self, name, &map) {
            Outcome::Done(r) => r,
            Outcome::Wait(_) => panic!("{name} waits"),
        }
    }

    fn ok(&mut self, name: &str, args: Value) -> Value {
        self.call(name, args).unwrap_or_else(|e| panic!("{name} failed: {e}"))
    }

    fn texts(v: &Value) -> Vec<String> {
        v["messages"].as_array().unwrap().iter().map(|m| m["text"].as_str().unwrap().to_owned()).collect()
    }
}

#[test]
fn list_read_and_catch_up() {
    let mut h = TestHost::new("read");
    h.lines(&[":bob!b@h PRIVMSG #rust :hello all", ":op!o@h PRIVMSG #rust :me: \x02ping\x02"]);

    let list = h.ok("list_buffers", json!({}));
    let test = &list["networks"][0];
    assert_eq!(test["network"], "Test");
    assert_eq!(test["state"], "connected");
    assert_eq!(test["nick"], "me");
    let rust = test["buffers"].as_array().unwrap().iter().find(|b| b["buffer"] == "#rust").unwrap();
    assert_eq!((rust["kind"].as_str(), rust["joined"].as_bool()), (Some("channel"), Some(true)));
    assert_eq!((rust["unread"].as_u64(), rust["highlights"].as_u64()), (Some(2), Some(1)));
    assert_eq!(list["networks"][1]["state"], "disconnected");
    let unread = h.ok("list_buffers", json!({ "unread_only": true, "network": "test" }));
    assert_eq!(unread["networks"].as_array().unwrap().len(), 1);
    assert!(unread["networks"][0]["buffers"].as_array().unwrap().iter().all(|b| b["unread"].as_u64() > Some(0)));

    let read = h.ok("read_messages", json!({ "buffer": "#RUST" }));
    assert_eq!(TestHost::texts(&read), ["hello all", "me: ping"]);
    let last = &read["messages"][1];
    assert_eq!(last["nick"], "op");
    assert_eq!(last["prefix"], "@");
    assert_eq!(last["highlight"], true);
    assert!(last["time"].as_str().unwrap().starts_with("2023-11-1"));
    let with_events = h.ok("read_messages", json!({ "buffer": "#rust", "network": "Test", "include_events": true }));
    assert!(with_events["messages"].as_array().unwrap().iter().any(|m| m["kind"] == "join"));

    let caught = h.ok("catch_up", json!({}));
    let first = &caught["buffers"][0];
    assert_eq!(first["buffer"], "#rust");
    assert_eq!(TestHost::texts(first), ["hello all", "me: ping"]);
    let one = h.ok("catch_up", json!({ "buffer": "#rust", "limit": 1 }));
    assert_eq!(TestHost::texts(&one["buffers"][0]), ["me: ping"]);
    assert_eq!(one["buffers"][0]["older_unread_not_shown"], 1);

    // Marking read empties catch_up.
    assert_eq!(h.ok("mark_read", json!({ "buffer": "#rust" }))["marked"], 1);
    h.lines(&[":bob!b@h PRIVMSG #rust :later"]);
    let caught = h.ok("catch_up", json!({}));
    assert_eq!(TestHost::texts(&caught["buffers"][0]), ["later"]);
    h.ok("mark_read", json!({}));
    assert_eq!(h.ok("catch_up", json!({}))["note"], "Nothing unread.");
}

#[test]
fn reads_page_into_the_history_and_search_filters() {
    let mut h = TestHost::new("history");
    let lines: Vec<String> = (0..20).map(|i| format!(":bob!b@h PRIVMSG #rust :message {i}")).collect();
    h.lines(&lines.iter().map(String::as_str).collect::<Vec<_>>());
    h.lines(&[":op!o@h PRIVMSG #rust :the borrow checker"]);

    // Only 8 lines stay in memory; the rest come from the history.
    let read = h.ok("read_messages", json!({ "buffer": "#rust", "limit": 15 }));
    let texts = TestHost::texts(&read);
    assert_eq!(texts.len(), 15);
    assert_eq!(texts[0], "message 6");
    assert_eq!(texts[14], "the borrow checker");
    // Paging back from the first line returned.
    let before = read["next_before"].clone();
    let older = h.ok("read_messages", json!({ "buffer": "#rust", "limit": 4, "before": before }));
    assert_eq!(TestHost::texts(&older), ["message 2", "message 3", "message 4", "message 5"]);
    // Reading forward from a point in the history.
    let after = older["next_after"].clone();
    let newer = h.ok("read_messages", json!({ "buffer": "#rust", "limit": 3, "after": after }));
    assert_eq!(TestHost::texts(&newer), ["message 6", "message 7", "message 8"]);

    let hits = h.ok("search_history", json!({ "query": "borrow" }));
    assert_eq!(hits["count"], 1);
    assert_eq!(hits["messages"][0]["network"], "Test");
    assert_eq!(hits["messages"][0]["buffer"], "#rust");
    let bob = h.ok("search_history", json!({ "nick": "BOB", "network": "test", "limit": 3 }));
    assert_eq!(TestHost::texts(&bob), ["message 19", "message 18", "message 17"]);
    let window = h.ok("search_history", json!({ "query": "message", "after": T0 + 9_500, "before": T0 + 11_500 }));
    assert_eq!(window["count"], 2, "{window}");
    assert!(h.call("search_history", json!({})).unwrap_err().contains("Give words"));
}

#[test]
fn channel_members_and_people() {
    let mut h = TestHost::new("people");
    h.lines(&[":bob!b@h PRIVMSG #rust :hi"]);
    let info = h.ok("channel_info", json!({ "buffer": "#rust" }));
    assert_eq!(info["topic"], "Rust talk");
    assert_eq!(info["members"], 4);
    assert_eq!(info["topic_set_by"], "op");
    assert_eq!(info["topic_set_at"], schwaetz_core::time::iso8601(T0));
    let members = h.ok("list_members", json!({ "buffer": "#rust" }));
    let nicks: Vec<&str> = members["members"].as_array().unwrap().iter().map(|m| m["nick"].as_str().unwrap()).collect();
    assert_eq!(nicks, ["op", "voice", "bob", "me"]);
    assert_eq!(members["members"][0]["prefix"], "@");
    let filtered = h.ok("list_members", json!({ "buffer": "#rust", "filter": "O" }));
    assert_eq!(filtered["count"], 3);

    let bob = h.ok("user_info", json!({ "nick": "Bob" }));
    assert_eq!(bob["known"], true);
    assert_eq!(bob["networks"][0]["channels"][0]["channel"], "#rust");
    assert_eq!(bob["networks"][0]["last_spoke"][0]["buffer"], "#rust");
    assert_eq!(h.ok("user_info", json!({ "nick": "me" }))["networks"][0]["is_you"], true);
    assert_eq!(h.ok("user_info", json!({ "nick": "nobody" }))["known"], false);
    assert!(h.call("channel_info", json!({ "buffer": "Test" })).unwrap_err().contains("not a channel"));
}

#[test]
fn sending_drafting_and_commands() {
    let mut h = TestHost::new("write");
    let sent = h.ok("send_message", json!({ "network": "Test", "target": "#rust", "text": "/not a command" }));
    assert_eq!(sent["messages"], 1);
    assert_eq!(h.sent(), ["PRIVMSG #rust :/not a command"]);
    h.ok("send_message", json!({ "network": "Test", "target": "bob", "text": "waves", "action": true }));
    assert_eq!(h.sent(), ["PRIVMSG bob :\x01ACTION waves\x01"]);
    let long = "word ".repeat(200);
    let sent = h.ok("send_message", json!({ "network": "Test", "target": "#rust", "text": long }));
    assert!(sent["messages"].as_u64().unwrap() > 1);
    assert_eq!(h.sent().len() as u64, sent["messages"].as_u64().unwrap());
    // No message-tags here: replies and reactions are refused, nothing is sent.
    let e = h
        .call("send_message", json!({ "network": "Test", "target": "#rust", "text": "x", "reply_to": "abc" }))
        .unwrap_err();
    assert!(e.contains("does not support replies"), "{e}");
    let e = h.call("react", json!({ "buffer": "#rust", "msgid": "a", "reaction": "👍" })).unwrap_err();
    assert!(e.contains("reactions"), "{e}");
    let e = h.call("send_message", json!({ "network": "Other", "target": "#x", "text": "x" })).unwrap_err();
    assert!(e.contains("not connected"), "{e}");
    assert!(h.sent().is_empty());

    let rust = h.app.find_buffer(h.net, "#rust").unwrap();
    let d = h.ok("draft_message", json!({ "buffer": "#rust", "text": "how about this?" }));
    assert_eq!(d["drafted"], true);
    assert_eq!(h.app.buffer(rust).unwrap().input.draft, "how about this?");
    assert!(h.sent().is_empty() && h.shown.is_empty());

    let out = h.ok("run_command", json!({ "command": "/topic #rust new topic", "network": "Test" }));
    assert_eq!(out["ran"], "/topic #rust new topic");
    assert_eq!(h.sent(), ["TOPIC #rust :new topic"]);
    let help = h.ok("run_command", json!({ "command": "/help part" }));
    assert!(help["output"].as_array().unwrap().iter().any(|l| l["text"].as_str().unwrap().contains("/part")), "{help}");
    assert!(h.call("run_command", json!({ "command": "hello" })).unwrap_err().contains("starts with /"));

    h.ok("join_channel", json!({ "network": "Test", "channel": "go" }));
    assert_eq!(h.sent(), ["JOIN #go"]);
    let active = h.app.active;
    h.lines(&[":me!u@h JOIN #go"]);
    assert_eq!(h.app.active, active, "joining does not switch the view");
    h.ok("leave_channel", json!({ "network": "Test", "channel": "#go", "message": "bye" }));
    assert_eq!(h.sent(), ["PART #go bye"]);
    assert!(h.call("leave_channel", json!({ "network": "Test", "channel": "#nope" })).unwrap_err().contains("Not in"));

    h.ok("open_buffer", json!({ "buffer": "friend", "network": "Test" }));
    let q = h.app.find_buffer(h.net, "friend").unwrap();
    assert_eq!(h.shown, [q]);
    h.ok("show_notification", json!({ "title": "Done", "body": "it worked" }));
    assert_eq!(h.notes, [("Done".to_owned(), "it worked".to_owned())]);

    h.ok("disconnect_network", json!({ "network": "Test", "message": "later" }));
    let cmds = h.app.take_net_commands();
    assert!(cmds.iter().any(|c| matches!(c, NetCommand::Disconnect(_, Some(m)) if m == "later")));
    let other = h.ok("connect_network", json!({ "network": "other" }));
    assert_eq!(other["state"], "connecting");
    assert!(h.app.take_net_commands().iter().any(|c| matches!(c, NetCommand::Connect(..))));
}

#[test]
fn waiting_for_messages() {
    let mut h = TestHost::new("wait");
    let args: Map<String, Value> =
        serde_json::from_value(json!({ "buffer": "#rust", "pattern": "deploy(ed)?", "timeout_seconds": 30 })).unwrap();
    let Outcome::Wait(w) = tools::call(&mut h, "wait_for_message", &args) else { panic!("should wait") };
    assert_eq!(w.deadline, h.app.now + 30_000);
    h.app.take_new_lines();
    h.lines(&[":bob!b@h PRIVMSG #rust :lunch?", ":op!o@h PRIVMSG #rust :DEPLOYED to prod"]);
    let new = h.app.take_new_lines();
    let hits: Vec<Value> = new.iter().filter_map(|(b, l)| w.check(&h.app, *b, *l)).collect();
    assert_eq!(hits.len(), 1);
    assert_eq!(hits[0]["message"]["text"], "DEPLOYED to prod");
    assert_eq!(hits[0]["message"]["nick"], "op");

    // Own messages don't match unless asked for.
    let args: Map<String, Value> = serde_json::from_value(json!({ "nick": "me" })).unwrap();
    let Outcome::Wait(own) = tools::call(&mut h, "wait_for_message", &args) else { panic!("should wait") };
    let rust = h.app.find_buffer(h.net, "#rust").unwrap();
    h.app.input(rust, "my own words");
    let new = h.app.take_new_lines();
    assert!(!new.is_empty());
    assert!(new.iter().all(|(b, l)| own.check(&h.app, *b, *l).is_none()));

    let bad: Map<String, Value> = serde_json::from_value(json!({ "pattern": "(" })).unwrap();
    assert!(
        matches!(tools::call(&mut h, "wait_for_message", &bad), Outcome::Done(Err(e)) if e.contains("Bad pattern"))
    );
}

#[test]
fn bad_arguments_and_names() {
    let mut h = TestHost::new("errors");
    let err = |h: &mut TestHost, args: Value| h.call("read_messages", args).unwrap_err();
    assert!(err(&mut h, json!({})).contains("\"buffer\" is required"));
    assert!(err(&mut h, json!({ "buffer": "#rust", "colour": 1 })).contains("Unknown argument"));
    assert!(err(&mut h, json!({ "buffer": 5 })).contains("must be a string"));
    assert!(err(&mut h, json!({ "buffer": "#rust", "before": "someday" })).contains("not a time"));
    assert!(err(&mut h, json!({ "buffer": "#nope" })).contains("No buffer"));
    assert!(err(&mut h, json!({ "buffer": "#rust", "network": "Nope" })).contains("Networks: Test, Other"));
    assert!(h.call("list_scripts", json!({})).unwrap_err().contains("unavailable"));
    assert!(h.call("no_such_tool", json!({})).unwrap_err().contains("Unknown tool"));
    // Limits are clamped rather than refused.
    assert!(h.call("read_messages", json!({ "buffer": "#rust", "limit": 100000 })).is_ok());

    // The same channel name on two networks needs the network.
    let other = h.app.network_by_name("Other").unwrap();
    h.app.buffer_for(other, "#rust");
    assert!(err(&mut h, json!({ "buffer": "#rust" })).contains("several networks"));
    assert!(h.call("read_messages", json!({ "buffer": "#rust", "network": "Test" })).is_ok());
}
