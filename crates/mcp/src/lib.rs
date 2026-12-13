//! An MCP (Model Context Protocol) server for schwätz.
//!
//! When switched on in the settings, schwätz listens on `http://127.0.0.1:<port>/mcp` with MCP's
//! Streamable HTTP transport, so AI assistants on this computer (Claude Code, Claude Desktop and
//! others) can read the user's chats and, as far as the settings allow, act in them. Tools come
//! in groups (see [`catalog`]); each group and each tool can be switched off.
//!
//! The server threads only speak HTTP and JSON-RPC. Tool calls run on the UI thread, which owns
//! the model: [`Server::take_calls`] hands them over and [`tools::call`] runs them.

pub mod args;
pub mod catalog;
pub mod http;
pub mod server;
pub mod tools;

pub use server::{Call, PATH, Server, ToolResult, url};
pub use tools::{Host, Outcome, Waiter};
