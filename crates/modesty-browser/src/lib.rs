//! A browser that Modesty can use: the Edge or Chrome that is already on this computer, in a
//! window of its own with a profile of its own. The user's tabs, history and passwords stay out
//! of it.
//!
//! `modesty browser-mcp` runs [`serve_stdio`]. The gateway starts it as the plugin `browser`, so
//! the approval rules for plugins hold here too.

mod cdp;
mod find;
mod serve;
mod session;
mod tools;

pub use find::{find_browser, FoundBrowser};
pub use serve::serve_stdio;
pub use tools::tool_specs;

/// The plugin's name. Prompts, approval rules and the work log know its tools by it.
pub const PLUGIN_NAME: &str = "browser";
/// What the program is started with to act as the plugin.
pub const SUBCOMMAND: &str = "browser-mcp";
