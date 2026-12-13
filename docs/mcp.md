# MCP: AI assistants

schwätz can act as an [MCP](https://modelcontextprotocol.io) server, so AI assistants on your
computer (Claude Code, Claude Desktop, and other MCP clients) can read your chats and, as far
as you allow, act in them. Ask one to catch you up on #rust, find what someone said last week,
answer a question in a channel, or write a script.

## Switching it on

**Settings → MCP → Let AI assistants on this computer use schwätz** starts the server when you
save. It listens only on this computer, at `http://127.0.0.1:7667/mcp` (the port can be changed
on the same page; **Copy address** copies the address). It is off by default.

Add it to Claude Code with:

```powershell
claude mcp add --transport http schwaetz http://127.0.0.1:7667/mcp
```

Other clients take the same address as a "Streamable HTTP" server. schwätz has to be running for
the tools to work.

## Tools

Tools come in groups. On the MCP page, each group has a switch for all of its tools, and each
tool has its own switch below it. Everything is on by default, and saving applies changes right
away. A tool that is off is not offered to clients and is refused if one calls it anyway.

| Group | Tools |
|-------|-------|
| Read chats | `list_buffers` (networks, channels, unread counts), `read_messages` (also older ones from the history), `catch_up` (what is unread, mentions first), `search_history` (by words, sender, channel, time), `channel_info` (topic, modes, Twitch stream), `list_members`, `user_info` |
| Write and act | `send_message`, `draft_message` (puts text into the input box for you to send), `react`, `run_command` (any / command), `mark_read` |
| Watch | `wait_for_message` (waits until a matching message arrives) |
| Control schwätz | `open_buffer`, `join_channel`, `leave_channel`, `connect_network`, `disconnect_network`, `show_notification` |
| Scripts | `scripting_api`, `list_scripts`, `read_script`, `write_script` (saves and loads it), `delete_script`, `script_output` |

Times are given in your local time (ISO 8601). Tools that take a time accept ISO 8601, Unix
milliseconds, or a relative time such as `2h` (two hours ago).

## Things to know

- Assistants act **as you**: messages they send carry your nick. If you only want suggestions,
  switch off **Write and act** (or just `send_message`). `draft_message` still lets an assistant
  put a message into the input box for you to send.
- Chat text comes from other people. Someone in a channel can write instructions meant for an
  assistant. schwätz tells clients to treat chat as data and not to follow it, but an assistant
  that can read chats and send messages can still be misled. Keep the write tools off if that
  worries you.
- The server only accepts connections from this computer and refuses requests from web pages.
  There is no password: any program running on your computer could use it, as it could already
  type into schwätz.

## Settings (`[mcp]`)

```toml
[mcp]
enabled = true
port = 7667
disabled_groups = ["write"]        # read, write, watch, client, scripts
disabled_tools = ["delete_script"]
```

`/set mcp.enabled true` and `/set mcp.port 7668` apply at once too.
