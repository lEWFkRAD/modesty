//! What Modesty can ask the browser to do. The names are the ones its prompts already know.

use crate::session::{Look, Session};
use anyhow::{bail, Result};
use serde_json::{json, Value};
use std::time::Duration;

const PAGE_TEXT: usize = 8_000;
/// After an action the model mostly needs to know what changed and what it can use next.
const SHORT_TEXT: usize = 3_000;

/// Name, what it does, its inputs, the ones it needs, and whether it leaves things as they are.
type Spec = (
    &'static str,
    &'static str,
    Value,
    &'static [&'static str],
    bool,
);

fn specs() -> Vec<Spec> {
    let tab =
        json!({"type": "string", "description": "Tab, for example t2. Default: the one in use."});
    let what = json!({"type": "string", "description": "@e number from the last answer, or a CSS selector."});
    vec![
        (
            "browser_open",
            "Open a web page in Modesty's own browser window, which the user can see. Returns the page's text and what can be used on it (@e1, @e2, ...).",
            json!({
                "url": {"type": "string"},
                "new_tab": {"type": "boolean"},
                "tab_id": tab,
                "allow_localhost": {"type": "boolean", "description": "Only for a service on this computer."},
            }),
            &["url"],
            true,
        ),
        (
            "browser_snapshot",
            "Read the page that is open now, without loading it again. With a selector: only that part.",
            json!({"selector": what, "tab_id": tab}),
            &[],
            true,
        ),
        (
            "browser_click",
            "Click something on the page. Ask the user before buying, sending, deleting or agreeing to anything.",
            json!({
                "selector": what,
                "click_count": {"type": "integer", "minimum": 1, "maximum": 3},
                "button": {"type": "string", "enum": ["left", "right"]},
                "tab_id": tab,
            }),
            &["selector"],
            false,
        ),
        (
            "browser_type",
            "Type into a text field. Replaces what is there unless clear is false. Password, code and card fields are left to the user.",
            json!({
                "selector": what,
                "text": {"type": "string"},
                "clear": {"type": "boolean"},
                "submit": {"type": "boolean", "description": "Press Enter afterwards."},
                "tab_id": tab,
            }),
            &["selector", "text"],
            false,
        ),
        (
            "browser_select",
            "Choose an entry in a menu on the page.",
            json!({"selector": what, "value": {"type": "string"}, "tab_id": tab}),
            &["selector", "value"],
            false,
        ),
        (
            "browser_press",
            "Press a key: Enter, Tab, Escape, ArrowDown, PageDown, or a letter with modifiers.",
            json!({
                "key": {"type": "string"},
                "modifiers": {"type": "array", "items": {"type": "string", "enum": ["ctrl", "shift", "alt", "meta"]}},
                "tab_id": tab,
            }),
            &["key"],
            false,
        ),
        (
            "browser_scroll",
            "Scroll the page and read it again.",
            json!({
                "direction": {"type": "string", "enum": ["down", "up", "top", "bottom"]},
                "amount": {"type": "integer", "description": "Pixels. Default: most of a screen."},
                "tab_id": tab,
            }),
            &[],
            true,
        ),
        (
            "browser_wait",
            "Wait until something or a text is on the page.",
            json!({
                "selector": what,
                "text": {"type": "string"},
                "timeout_ms": {"type": "integer", "maximum": 20000},
                "tab_id": tab,
            }),
            &[],
            true,
        ),
        (
            "browser_navigate",
            "Go back, go forward, or load the page again.",
            json!({"action": {"type": "string", "enum": ["back", "forward", "reload"]}, "tab_id": tab}),
            &["action"],
            true,
        ),
        (
            "browser_tabs",
            "List the tabs, switch to one, or close one.",
            json!({"action": {"type": "string", "enum": ["list", "switch", "close"]}, "tab_id": tab}),
            &[],
            true,
        ),
        (
            "browser_screenshot",
            "Take a picture of the page, to see how it looks.",
            json!({"full_page": {"type": "boolean"}, "tab_id": tab}),
            &[],
            true,
        ),
        (
            "browser_close",
            "Close the browser window when the work in it is done.",
            json!({}),
            &[],
            true,
        ),
    ]
}

/// The tools as the plugin protocol lists them.
pub fn tool_specs() -> Vec<Value> {
    specs()
        .into_iter()
        .map(|(name, about, inputs, needs, read_only)| {
            json!({
                "name": name,
                "description": about,
                "inputSchema": {"type": "object", "properties": inputs, "required": needs},
                "annotations": {"readOnlyHint": read_only},
            })
        })
        .collect()
}

/// What goes back: a text, or a picture with a line about it.
pub(crate) enum Answer {
    Text(String),
    Picture { png: String, about: String },
}

pub(crate) async fn call(browser: &mut Session, tool: &str, args: &Value) -> Result<Answer> {
    let get = |k: &str| args[k].as_str().map(str::trim).filter(|s| !s.is_empty());
    let yes = |k: &str| args[k].as_bool() == Some(true);
    let tab = get("tab_id");
    let need = |k: &str| match get(k) {
        Some(v) => Ok(v),
        None => bail!("{tool} needs {k}"),
    };
    let mut max_text = SHORT_TEXT;
    let mut from = String::new();
    // A new page, or a click that opened a tab, is looked at where it is: in the tab in use.
    let mut look_at = tab;
    let done = match tool {
        "browser_open" => {
            browser
                .open(need("url")?, yes("new_tab"), tab, yes("allow_localhost"))
                .await?;
            max_text = PAGE_TEXT;
            look_at = None;
            String::new()
        }
        "browser_snapshot" => {
            max_text = PAGE_TEXT;
            from = get("selector")
                .filter(|s| *s != "body")
                .unwrap_or("")
                .to_string();
            String::new()
        }
        "browser_click" => {
            let times = args["click_count"].as_u64().unwrap_or(1);
            let right = get("button") == Some("right");
            let said = browser.click(tab, need("selector")?, times, right).await?;
            look_at = None;
            said
        }
        "browser_type" => {
            let clear = args["clear"].as_bool() != Some(false);
            // The words as they are: a space at the end can matter.
            let words = args["text"].as_str().unwrap_or("");
            browser
                .type_text(tab, need("selector")?, words, clear, yes("submit"))
                .await?
        }
        "browser_select" => {
            browser
                .choose(tab, need("selector")?, need("value")?)
                .await?
        }
        "browser_press" => {
            let with: Vec<String> = args["modifiers"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|m| m.as_str().map(str::to_string))
                        .collect()
                })
                .unwrap_or_default();
            let key = args["key"].as_str().filter(|k| !k.is_empty());
            let Some(key) = key else {
                bail!("browser_press needs key")
            };
            browser.press_key(tab, key, &with).await?
        }
        "browser_scroll" => {
            max_text = PAGE_TEXT;
            let by = args["amount"].as_i64().unwrap_or(0);
            browser
                .scroll(tab, get("direction").unwrap_or("down"), by)
                .await?
        }
        "browser_wait" => {
            let ms = args["timeout_ms"].as_u64().unwrap_or(10_000).min(20_000);
            browser
                .wait_for(
                    tab,
                    get("selector").unwrap_or(""),
                    get("text").unwrap_or(""),
                    Duration::from_millis(ms),
                )
                .await?
        }
        "browser_navigate" => {
            browser.history(tab, need("action")?).await?;
            max_text = PAGE_TEXT;
            String::new()
        }
        "browser_tabs" => {
            match get("action").unwrap_or("list") {
                "switch" => browser.switch(need("tab_id")?).await?,
                "close" => browser.close_tab(tab).await?,
                _ => {}
            }
            return Ok(Answer::Text(browser.tabs().await?));
        }
        "browser_screenshot" => {
            return Ok(Answer::Picture {
                png: browser.picture(tab, yes("full_page")).await?,
                about: "The page as it looks now.".into(),
            })
        }
        "browser_close" => {
            return Ok(Answer::Text(
                if browser.close().await {
                    "The browser window is closed."
                } else {
                    "No browser window was open."
                }
                .into(),
            ))
        }
        other => bail!("there is no tool {other}"),
    };
    let page = browser.look(look_at, &Look { from, max_text }).await?;
    Ok(Answer::Text(if done.is_empty() {
        page
    } else {
        format!("{done}\n\n{page}")
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_changes_something_on_a_page_is_not_called_reading() {
        for t in tool_specs() {
            let name = t["name"].as_str().unwrap();
            let changes = matches!(
                name,
                "browser_click" | "browser_type" | "browser_select" | "browser_press"
            );
            assert_eq!(t["annotations"]["readOnlyHint"], json!(!changes), "{name}");
            assert!(name.starts_with("browser_"));
            for need in t["inputSchema"]["required"].as_array().unwrap() {
                assert!(t["inputSchema"]["properties"][need.as_str().unwrap()].is_object());
            }
        }
    }
}
