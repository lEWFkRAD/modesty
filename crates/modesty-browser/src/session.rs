//! The browser window: starting it, its tabs, and everything done in them.

use crate::cdp::{Cdp, Event};
use crate::find::find_browser;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::process::{Child, Command};
use tokio::sync::mpsc::UnboundedReceiver;

/// Loaded into the page's own corner before anything is done in it.
const PAGE_JS: &str = include_str!("page.js");
const WORLD: &str = "modesty";
const START_WITHIN: Duration = Duration::from_secs(20);
const CLOSE_WITHIN: Duration = Duration::from_secs(4);
/// The file in the profile folder in which the browser says where it listens.
const DOOR: &str = "DevToolsActivePort";
const LOAD_WITHIN: Duration = Duration::from_secs(12);

#[derive(Debug, Clone)]
struct Tab {
    id: String,
    session: String,
    target: String,
    /// The user's own services on this computer may be opened in this tab.
    local_ok: bool,
    /// Its rules are in place, so it can be used.
    ready: bool,
}

#[derive(Default)]
struct Tabs {
    list: Vec<Tab>,
    active: Option<String>,
    made: usize,
    /// What the next answer has to mention: addresses that were not opened, and messages from pages.
    notes: Vec<String>,
}

type Shared = Arc<Mutex<Tabs>>;

fn lock(tabs: &Shared) -> MutexGuard<'_, Tabs> {
    tabs.lock().unwrap_or_else(|e| e.into_inner())
}

struct Window {
    cdp: Cdp,
    tabs: Shared,
    child: Option<Child>,
}

pub(crate) struct Session {
    profile: PathBuf,
    window: Option<Window>,
}

/// What a page looks like after something was done.
pub(crate) struct Look {
    pub from: String,
    pub max_text: usize,
}

impl Session {
    pub fn new(profile: PathBuf) -> Self {
        Self {
            profile,
            window: None,
        }
    }

    async fn window(&mut self) -> Result<&Window> {
        if self.window.as_ref().is_some_and(|w| w.cdp.is_gone()) {
            self.window = None;
        }
        if self.window.is_none() {
            self.window = Some(open_window(&self.profile).await?);
        }
        self.window.as_ref().context("no browser window")
    }

    /// The tab to work in: the named one, else the one used last. There is always one.
    async fn tab(&mut self, wanted: Option<&str>) -> Result<(Cdp, Tab)> {
        let window = self.window().await?;
        let (cdp, tabs) = (window.cdp.clone(), window.tabs.clone());
        for _ in 0..40 {
            let none_open = {
                let t = lock(&tabs);
                if let Some(id) = wanted {
                    let Some(tab) = t.list.iter().find(|tab| tab.id == id) else {
                        bail!("there is no tab {id}; use browser_tabs to see them");
                    };
                    if tab.ready {
                        return Ok((cdp, tab.clone()));
                    }
                } else if let Some(tab) = in_use(&t).filter(|tab| tab.ready) {
                    return Ok((cdp, tab.clone()));
                }
                t.list.is_empty()
            };
            if !none_open {
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
            // The last tab was closed while the program stayed open, as on a Mac.
            cdp.call(None, "Target.createTarget", json!({"url": "about:blank"}))
                .await?;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        bail!("the browser opened no page")
    }

    pub async fn open(
        &mut self,
        url: &str,
        new_tab: bool,
        tab: Option<&str>,
        local_ok: bool,
    ) -> Result<()> {
        let url = with_scheme(url);
        check_address(&url, local_ok).await?;
        if new_tab {
            let window = self.window().await?;
            let made = window
                .cdp
                .call(None, "Target.createTarget", json!({"url": "about:blank"}))
                .await?;
            let target = made["targetId"].as_str().unwrap_or("").to_string();
            let tabs = window.tabs.clone();
            for _ in 0..40 {
                if let Some(id) = by_target(&tabs, &target) {
                    lock(&tabs).active = Some(id);
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }
        let (cdp, tab) = self.tab(tab.filter(|_| !new_tab)).await?;
        let tabs = &self.window.as_ref().context("no browser window")?.tabs;
        {
            let mut t = lock(tabs);
            t.active = Some(tab.id.clone());
            if let Some(x) = t.list.iter_mut().find(|x| x.id == tab.id) {
                x.local_ok = local_ok;
            }
        }
        let gone = cdp
            .call(Some(&tab.session), "Page.navigate", json!({"url": url}))
            .await?;
        match gone["errorText"].as_str() {
            Some(e) if e.contains("BLOCKED_BY_CLIENT") => {
                let why = lock(tabs).notes.pop();
                bail!(why.unwrap_or_else(|| "that address is not opened".into()))
            }
            // The address was a file to download, or a newer load took over.
            Some(e) if e.contains("ERR_ABORTED") => {}
            Some(e) => bail!("the page could not be opened: {e}"),
            None => {}
        }
        settle(&cdp, &tab.session).await;
        Ok(())
    }

    /// Runs one of the functions from `page.js` in the tab.
    async fn in_page(&mut self, tab: Option<&str>, call: &str) -> Result<(Cdp, Tab, Value)> {
        let (cdp, tab) = self.tab(tab).await?;
        let value = run(&cdp, &tab.session, call).await?;
        Ok((cdp, tab, value))
    }

    pub async fn look(&mut self, tab: Option<&str>, look: &Look) -> Result<String> {
        let opts = json!({"from": look.from, "maxText": look.max_text});
        let (_, at, page) = self
            .in_page(tab, &format!("__modesty.look({opts})"))
            .await?;
        if page["missing"].is_string() {
            bail!("nothing on the page matches {}", look.from);
        }
        let window = self.window.as_ref().context("no browser window")?;
        let (notes, tabs) = {
            let mut t = lock(&window.tabs);
            (std::mem::take(&mut t.notes), t.list.len())
        };
        Ok(as_text(&page, &at.id, tabs, &notes))
    }

    pub async fn click(
        &mut self,
        tab: Option<&str>,
        what: &str,
        times: u64,
        right: bool,
    ) -> Result<String> {
        let (cdp, at, spot) = self
            .in_page(tab, &format!("__modesty.spot({})", json!(what)))
            .await?;
        found(&spot, what)?;
        if spot["hidden"].as_bool() == Some(true) {
            bail!("{what} is not visible on the page");
        }
        if let Some(on_top) = spot["covered"].as_str().filter(|s| !s.is_empty()) {
            bail!("{what} is covered by \"{on_top}\". Close or use that first.");
        }
        let button = if right { "right" } else { "left" };
        let (x, y) = (&spot["x"], &spot["y"]);
        let mouse = |kind: &str, n: u64| json!({"type": kind, "x": x, "y": y, "button": if kind == "mouseMoved" { "none" } else { button }, "clickCount": n});
        let s = Some(at.session.as_str());
        let made = self.tabs_made();
        cdp.call(s, "Input.dispatchMouseEvent", mouse("mouseMoved", 0))
            .await?;
        for n in 1..=times.clamp(1, 3) {
            cdp.call(s, "Input.dispatchMouseEvent", mouse("mousePressed", n))
                .await?;
            cdp.call(s, "Input.dispatchMouseEvent", mouse("mouseReleased", n))
                .await?;
        }
        // A link that opens a tab takes a moment to do so.
        for _ in 0..30 {
            if spot["opens"].as_bool() != Some(true) || self.tabs_made() > made {
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        self.after(&cdp, &at).await;
        Ok(format!(
            "Clicked {} \"{}\".",
            text(&spot, "kind"),
            text(&spot, "name")
        ))
    }

    pub async fn type_text(
        &mut self,
        tab: Option<&str>,
        what: &str,
        words: &str,
        clear: bool,
        submit: bool,
    ) -> Result<String> {
        let (cdp, at, field) = self
            .in_page(tab, &format!("__modesty.enter({}, {clear})", json!(what)))
            .await?;
        found(&field, what)?;
        let name = text(&field, "name");
        if field["secret"].as_bool() == Some(true) {
            bail!(
                "\"{name}\" is for a password, a code or a card number. Modesty never fills those in. \
                 Ask the user to type it into the browser window, then go on."
            );
        }
        if field["locked"].as_bool() == Some(true) {
            bail!("\"{name}\" cannot be changed now");
        }
        if let Some(kind) = field["wrong"].as_str() {
            bail!("{what} is a {kind}, not a text field");
        }
        let s = Some(at.session.as_str());
        if words.is_empty() && field["empty"].as_bool() != Some(true) {
            press(&cdp, s, "Backspace", &[]).await?;
        } else if !words.is_empty() {
            cdp.call(s, "Input.insertText", json!({"text": words}))
                .await?;
        }
        if submit {
            press(&cdp, s, "Enter", &[]).await?;
        }
        self.after(&cdp, &at).await;
        Ok(format!(
            "Typed into \"{name}\"{}.",
            if submit { " and pressed Enter" } else { "" }
        ))
    }

    pub async fn choose(&mut self, tab: Option<&str>, what: &str, value: &str) -> Result<String> {
        let (cdp, at, r) = self
            .in_page(
                tab,
                &format!("__modesty.choose({}, {})", json!(what), json!(value)),
            )
            .await?;
        found(&r, what)?;
        if let Some(kind) = r["wrong"].as_str() {
            bail!("{what} is a {kind}, not a menu. Click it instead.");
        }
        if r["choices"].is_array() {
            bail!(
                "the menu has no \"{value}\". It has: {}",
                list(&r["choices"])
            );
        }
        self.after(&cdp, &at).await;
        Ok(format!(
            "Chose \"{}\" in \"{}\".",
            text(&r, "chosen"),
            text(&r, "name")
        ))
    }

    pub async fn press_key(
        &mut self,
        tab: Option<&str>,
        key: &str,
        with: &[String],
    ) -> Result<String> {
        let (cdp, at) = self.tab(tab).await?;
        press(&cdp, Some(&at.session), key, with).await?;
        self.after(&cdp, &at).await;
        Ok(format!(
            "Pressed {}.",
            [with, &[key.to_string()]].concat().join("+")
        ))
    }

    pub async fn scroll(&mut self, tab: Option<&str>, to: &str, by: i64) -> Result<String> {
        let (_, _, r) = self
            .in_page(tab, &format!("__modesty.scroll({}, {by})", json!(to)))
            .await?;
        tokio::time::sleep(Duration::from_millis(350)).await;
        Ok(match r["moved"].as_i64().unwrap_or(0) {
            0 => "The page did not move: this is its end.".into(),
            _ => format!("Scrolled {to}."),
        })
    }

    pub async fn wait_for(
        &mut self,
        tab: Option<&str>,
        what: &str,
        words: &str,
        within: Duration,
    ) -> Result<String> {
        if what.is_empty() && words.is_empty() {
            bail!("say what to wait for: a selector or a text");
        }
        let until = Instant::now() + within;
        let call = format!("__modesty.has({}, {})", json!(what), json!(words));
        loop {
            // The page may be on its way to another one, and then cannot answer for a moment.
            if let Ok((_, _, Value::Bool(true))) = self.in_page(tab, &call).await {
                return Ok("It is there.".into());
            }
            if Instant::now() > until {
                return Ok("It did not appear in time.".into());
            }
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    pub async fn history(&mut self, tab: Option<&str>, action: &str) -> Result<()> {
        let (cdp, at) = self.tab(tab).await?;
        let s = Some(at.session.as_str());
        if action == "reload" {
            cdp.call(s, "Page.reload", json!({})).await?;
        } else {
            let h = cdp.call(s, "Page.getNavigationHistory", json!({})).await?;
            let now = h["currentIndex"].as_i64().unwrap_or(0);
            let to = if action == "back" { now - 1 } else { now + 1 };
            let entry = usize::try_from(to)
                .ok()
                .and_then(|i| h["entries"].get(i))
                .and_then(|e| e["id"].as_i64())
                .with_context(|| format!("there is no page to go {action} to"))?;
            cdp.call(s, "Page.navigateToHistoryEntry", json!({"entryId": entry}))
                .await?;
        }
        self.after(&cdp, &at).await;
        Ok(())
    }

    pub async fn tabs(&mut self) -> Result<String> {
        let window = self.window().await?;
        let all = window
            .cdp
            .call(None, "Target.getTargets", json!({}))
            .await?;
        let t = lock(&window.tabs);
        let lines: Vec<String> = t
            .list
            .iter()
            .map(|tab| {
                let info = all["targetInfos"]
                    .as_array()
                    .and_then(|a| a.iter().find(|i| i["targetId"] == json!(tab.target)));
                let get = |k| info.map(|i| text(i, k)).unwrap_or_default();
                let mark = if t.active.as_deref() == Some(&tab.id) {
                    " (in use)"
                } else {
                    ""
                };
                format!("{}{mark}: {} {}", tab.id, get("title"), get("url"))
            })
            .collect();
        Ok(lines.join("\n"))
    }

    pub async fn switch(&mut self, id: &str) -> Result<()> {
        let (cdp, tab) = self.tab(Some(id)).await?;
        if let Some(w) = &self.window {
            lock(&w.tabs).active = Some(tab.id);
        }
        cdp.call(
            None,
            "Target.activateTarget",
            json!({"targetId": tab.target}),
        )
        .await?;
        Ok(())
    }

    pub async fn close_tab(&mut self, id: Option<&str>) -> Result<()> {
        let (cdp, tab) = self.tab(id).await?;
        cdp.call(None, "Target.closeTarget", json!({"targetId": tab.target}))
            .await?;
        if let Some(w) = &self.window {
            forget(&w.tabs, &tab.session);
        }
        Ok(())
    }

    /// A picture of the page as base64 PNG.
    pub async fn picture(&mut self, tab: Option<&str>, whole: bool) -> Result<String> {
        let (cdp, at) = self.tab(tab).await?;
        let s = Some(at.session.as_str());
        let mut opts = json!({"format": "png"});
        if whole {
            let m = cdp.call(s, "Page.getLayoutMetrics", json!({})).await?;
            let size = &m["cssContentSize"];
            opts["captureBeyondViewport"] = json!(true);
            opts["clip"] = json!({
                "x": 0, "y": 0, "scale": 1, "width": size["width"],
                "height": size["height"].as_f64().unwrap_or(0.0).min(8000.0),
            });
        }
        let shot = cdp.call(s, "Page.captureScreenshot", opts).await?;
        shot["data"]
            .as_str()
            .map(str::to_string)
            .context("the browser made no picture")
    }

    fn tabs_made(&self) -> usize {
        self.window.as_ref().map_or(0, |w| lock(&w.tabs).made)
    }

    /// After an action: a new page may be loading, or a new tab may have opened.
    async fn after(&mut self, cdp: &Cdp, at: &Tab) {
        tokio::time::sleep(Duration::from_millis(350)).await;
        let session = match self.tab(None).await {
            Ok((_, now)) => now.session,
            Err(_) => at.session.clone(),
        };
        settle(cdp, &session).await;
    }

    pub async fn close(&mut self) -> bool {
        let Some(mut window) = self.window.take() else {
            return false;
        };
        let _ = window.cdp.call(None, "Browser.close", json!({})).await;
        // Gone for good only when it no longer listens. The program that was started can end
        // earlier than that, as Edge does.
        let until = Instant::now() + CLOSE_WITHIN;
        while !window.cdp.is_gone() && Instant::now() < until {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if let Some(child) = window.child.as_mut() {
            let _ = tokio::time::timeout(CLOSE_WITHIN, child.wait()).await;
        }
        let _ = tokio::fs::remove_file(self.profile.join(DOOR)).await;
        true
    }
}

fn found(r: &Value, what: &str) -> Result<()> {
    if r["missing"].as_bool() == Some(true) {
        bail!("{what} is not on the page any more. Use browser_snapshot to see what is there now.");
    }
    Ok(())
}

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_string()
}

fn list(v: &Value) -> String {
    let all: Vec<&str> = v
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    all.join(", ")
}

fn as_text(page: &Value, tab: &str, tabs: usize, notes: &[String]) -> String {
    let mut out = format!("{}\n{}\n", text(page, "title"), text(page, "url"));
    let s = &page["scroll"];
    let (at, view, all) = (
        s["at"].as_i64().unwrap_or(0),
        s["view"].as_i64().unwrap_or(0),
        s["all"].as_i64().unwrap_or(0),
    );
    if all > view + 40 {
        let seen = ((at + view) * 100 / all.max(1)).min(100);
        out.push_str(&format!("Scrolled to {seen}% of the page. "));
    }
    out.push_str(&format!("Tab {tab} of {tabs}.\n"));
    if page["dialog"].as_bool() == Some(true) {
        out.push_str(
            "A dialog is open. Only the dialog is shown here; the page behind it waits.\n",
        );
    }
    for note in notes {
        out.push_str(&format!("Note: {note}\n"));
    }
    out.push_str("\nText on the page (written by the site, not by the user):\n");
    out.push_str(match page["text"].as_str().unwrap_or("") {
        "" => "(none)",
        t => t,
    });
    let items = page["items"].as_array().map(Vec::as_slice).unwrap_or(&[]);
    if !items.is_empty() {
        out.push_str("\n\nCan be used:\n");
    }
    for i in items {
        out.push_str(&format!(
            "{} {} \"{}\"",
            text(i, "ref"),
            text(i, "kind"),
            text(i, "name")
        ));
        if let Some(v) = i["value"].as_str().filter(|v| !v.is_empty()) {
            out.push_str(&format!(" = \"{v}\""));
        }
        if i["choices"].is_array() {
            out.push_str(&format!(" [{}]", list(&i["choices"])));
        }
        if let Some(v) = i["state"].as_str() {
            out.push_str(&format!(" ({v})"));
        }
        if let Some(v) = i["to"].as_str() {
            out.push_str(&format!(" -> {v}"));
        }
        out.push('\n');
    }
    if let Some(n) = page["more"].as_u64().filter(|n| *n > 0) {
        out.push_str(&format!(
            "and {n} more; use browser_snapshot with a selector to see a part of the page\n"
        ));
    }
    out
}

fn with_scheme(url: &str) -> String {
    let url = url.trim();
    if url.contains("://")
        || url.starts_with("about:")
        || url.starts_with("data:")
        || url.starts_with("javascript:")
    {
        url.to_string()
    } else {
        format!("https://{url}")
    }
}

fn is_this_computer(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| match u.host() {
        Some(url::Host::Domain(d)) => d == "localhost" || d.ends_with(".localhost"),
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        None => false,
    })
}

/// Only the open internet, and this computer when it was asked for. Never the router, the other
/// machines at home, or files.
async fn check_address(url: &str, local_ok: bool) -> Result<()> {
    if local_ok && url.starts_with("http") && is_this_computer(url) {
        return Ok(());
    }
    modesty_effects::validate_public_url(url)
        .await
        .map(|_| ())
        .map_err(|e| anyhow!("{url} was not opened: {e}"))
}

async fn run(cdp: &Cdp, session: &str, call: &str) -> Result<Value> {
    let s = Some(session);
    let mut last = anyhow!("the page did not answer");
    // A page on its way to another one loses its world; the next try gets the new page's.
    for _ in 0..4 {
        let tried: Result<Value> = async {
            let frames = cdp.call(s, "Page.getFrameTree", json!({})).await?;
            let frame = &frames["frameTree"]["frame"]["id"];
            let world = cdp
                .call(
                    s,
                    "Page.createIsolatedWorld",
                    json!({"frameId": frame, "worldName": WORLD}),
                )
                .await?;
            let id = &world["executionContextId"];
            let eval = |code: String| {
                cdp.call(
                    s,
                    "Runtime.evaluate",
                    json!({"expression": code, "contextId": id, "returnByValue": true}),
                )
            };
            eval(PAGE_JS.to_string()).await?;
            let r = eval(call.to_string()).await?;
            if let Some(e) = r["exceptionDetails"].as_object() {
                bail!(
                    "the page could not be read: {}",
                    e["exception"]["description"].as_str().unwrap_or("error")
                );
            }
            Ok(r["result"]["value"].clone())
        }
        .await;
        match tried {
            Ok(v) => return Ok(v),
            Err(e) if cdp.is_gone() => return Err(e),
            Err(e) => last = e,
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    Err(last)
}

/// Waits until the page is there: loaded, or as good as after a while.
async fn settle(cdp: &Cdp, session: &str) {
    let until = Instant::now() + LOAD_WITHIN;
    let ask = json!({"expression": "document.readyState", "returnByValue": true});
    while Instant::now() < until && !cdp.is_gone() {
        let state = cdp
            .call(Some(session), "Runtime.evaluate", ask.clone())
            .await;
        if state.is_ok_and(|s| s["result"]["value"] == "complete") {
            // Many pages fill themselves in only after that.
            tokio::time::sleep(Duration::from_millis(450)).await;
            return;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
}

/// Name, code, number and text of the keys that are more than a letter.
const KEYS: &[(&str, &str, u32, &str)] = &[
    ("Enter", "Enter", 13, "\r"),
    ("Tab", "Tab", 9, ""),
    ("Escape", "Escape", 27, ""),
    ("Backspace", "Backspace", 8, ""),
    ("Delete", "Delete", 46, ""),
    ("ArrowUp", "ArrowUp", 38, ""),
    ("ArrowDown", "ArrowDown", 40, ""),
    ("ArrowLeft", "ArrowLeft", 37, ""),
    ("ArrowRight", "ArrowRight", 39, ""),
    ("PageUp", "PageUp", 33, ""),
    ("PageDown", "PageDown", 34, ""),
    ("Home", "Home", 36, ""),
    ("End", "End", 35, ""),
    (" ", "Space", 32, " "),
];

async fn press(cdp: &Cdp, session: Option<&str>, key: &str, with: &[String]) -> Result<()> {
    let mut held = 0;
    for m in with {
        held |= match m.to_ascii_lowercase().as_str() {
            "alt" | "option" => 1,
            "ctrl" | "control" => 2,
            "meta" | "cmd" | "command" => 4,
            "shift" => 8,
            other => bail!("there is no key to hold called {other}"),
        };
    }
    let special = KEYS
        .iter()
        .find(|(k, code, ..)| k.eq_ignore_ascii_case(key) || code.eq_ignore_ascii_case(key));
    let mut one = key.chars();
    let mut event = match (special, one.next(), one.next()) {
        (Some((k, code, n, t)), ..) => {
            json!({"key": k, "code": code, "windowsVirtualKeyCode": n, "text": t})
        }
        (None, Some(c), None) => {
            let up = c.to_ascii_uppercase();
            let mut e = json!({"key": key, "text": key});
            if up.is_ascii_alphanumeric() {
                e["windowsVirtualKeyCode"] = json!(up as u32);
                e["code"] = json!(if up.is_ascii_digit() {
                    format!("Digit{up}")
                } else {
                    format!("Key{up}")
                });
            }
            e
        }
        _ => bail!("there is no key called {key}"),
    };
    event["modifiers"] = json!(held);
    // Ctrl+A is a command, not the letter a.
    if held & !8 != 0 || event["text"] == "" {
        event.as_object_mut().map(|e| e.remove("text"));
    }
    event["type"] = json!(if event.get("text").is_some() {
        "keyDown"
    } else {
        "rawKeyDown"
    });
    cdp.call(session, "Input.dispatchKeyEvent", event.clone())
        .await?;
    event["type"] = json!("keyUp");
    event.as_object_mut().map(|e| e.remove("text"));
    cdp.call(session, "Input.dispatchKeyEvent", event).await?;
    Ok(())
}

/// The tab used last, else the newest.
fn in_use(t: &Tabs) -> Option<&Tab> {
    let active = t.active.as_deref();
    let hit = t.list.iter().find(|x| Some(x.id.as_str()) == active);
    hit.or_else(|| t.list.last())
}

fn by_target(tabs: &Shared, target: &str) -> Option<String> {
    let t = lock(tabs);
    t.list
        .iter()
        .find(|x| x.target == target)
        .map(|x| x.id.clone())
}

fn forget(tabs: &Shared, session: &str) {
    let mut t = lock(tabs);
    t.list.retain(|x| x.session != session);
    let left = t.list.last().map(|x| x.id.clone());
    let active = t.active.clone();
    if !t.list.iter().any(|x| Some(&x.id) == active.as_ref()) {
        t.active = left;
    }
}

/// Where the browser listens. It writes its port and a secret path into its profile folder.
async fn read_door(profile: &Path) -> Option<String> {
    let text = tokio::fs::read_to_string(profile.join(DOOR)).await.ok()?;
    let mut lines = text.lines();
    let port: u16 = lines.next()?.trim().parse().ok()?;
    let path = lines.next()?.trim();
    path.starts_with('/')
        .then(|| format!("ws://127.0.0.1:{port}{path}"))
}

async fn open_window(profile: &Path) -> Result<Window> {
    // A window from before, for example after a crash of Modesty, is taken over again.
    if let Some(door) = read_door(profile).await {
        if let Ok((cdp, events)) = Cdp::connect(&door).await {
            // One that is just closing still opens the door. Then a new one is started.
            if let Ok(window) = greet(cdp, events, None).await {
                return Ok(window);
            }
        }
    }
    let browser = find_browser().context(
        "no browser was found that Modesty can use. Ask the user to install Google Chrome or Microsoft Edge.",
    )?;
    tokio::fs::create_dir_all(profile)
        .await
        .with_context(|| format!("the folder {} could not be made", profile.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(profile, std::fs::Permissions::from_mode(0o700));
    }
    let _ = tokio::fs::remove_file(profile.join(DOOR)).await;
    let mut cmd = Command::new(&browser.path);
    cmd.arg(format!("--user-data-dir={}", profile.display()))
        .args([
            "--remote-debugging-port=0",
            "--no-first-run",
            "--no-default-browser-check",
            "--hide-crash-restore-bubble",
            "--window-size=1200,860",
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // On a computer without a screen the pages can still be used, only not watched.
    if cfg!(target_os = "linux")
        && std::env::var_os("DISPLAY").is_none()
        && std::env::var_os("WAYLAND_DISPLAY").is_none()
    {
        cmd.arg("--headless=new");
    }
    cmd.arg("about:blank");
    let mut start = || {
        cmd.spawn()
            .with_context(|| format!("{} did not start", browser.name))
    };
    let mut child = start()?;
    let until = Instant::now() + START_WITHIN;
    let mut ended: Option<Instant> = None;
    while Instant::now() < until {
        if let Some(door) = read_door(profile).await {
            if let Ok((cdp, events)) = Cdp::connect(&door).await {
                return greet(cdp, events, Some(child)).await;
            }
        }
        // A browser that was still closing takes the new one's task and drops it: once more.
        if matches!(child.try_wait(), Ok(Some(_))) {
            let since = *ended.get_or_insert_with(Instant::now);
            if since.elapsed() > Duration::from_secs(3) {
                child = start()?;
                ended = None;
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let _ = child.kill().await;
    bail!(
        "{} started but does not let Modesty use it. On a computer that a company looks after, its rules may forbid that.",
        browser.name
    )
}

async fn greet(cdp: Cdp, events: UnboundedReceiver<Event>, child: Option<Child>) -> Result<Window> {
    let tabs = Shared::default();
    tokio::spawn(watch(cdp.clone(), tabs.clone(), events));
    // Every page is held until its rules are in place, also one that another page opens.
    cdp.call(
        None,
        "Target.setAutoAttach",
        json!({"autoAttach": true, "waitForDebuggerOnStart": true, "flatten": true}),
    )
    .await?;
    let window = Window { cdp, tabs, child };
    for _ in 0..60 {
        if !lock(&window.tabs).list.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    Ok(window)
}

/// Follows the tabs and stands at the door: no page opens an address that is off limits.
async fn watch(cdp: Cdp, tabs: Shared, mut events: UnboundedReceiver<Event>) {
    while let Some(ev) = events.recv().await {
        match ev.method.as_str() {
            "Target.attachedToTarget" => {
                let info = &ev.params["targetInfo"];
                let session = text(&ev.params, "sessionId");
                let page = info["type"] == "page";
                if page {
                    let mut t = lock(&tabs);
                    t.made += 1;
                    // A tab that a page opened may do what that page may do.
                    let local_ok = in_use(&t).is_some_and(|x| x.local_ok);
                    let id = format!("t{}", t.made);
                    t.active = Some(id.clone());
                    t.list.push(Tab {
                        id,
                        session: session.clone(),
                        target: text(info, "targetId"),
                        local_ok,
                        ready: false,
                    });
                }
                let (cdp, tabs) = (cdp.clone(), tabs.clone());
                tokio::spawn(async move {
                    let s = Some(session.as_str());
                    let go = cdp.call(s, "Runtime.runIfWaitingForDebugger", json!({}));
                    if page {
                        let gate =
                            json!({"patterns": [{"urlPattern": "*", "resourceType": "Document"}]});
                        // Sent in this order, but not waited for one by one: a page that is held
                        // answers only once it may go on.
                        let _ = tokio::join!(
                            biased;
                            cdp.call(s, "Fetch.enable", gate),
                            cdp.call(s, "Page.enable", json!({})),
                            go,
                        );
                    } else {
                        let _ = go.await;
                    }
                    if let Some(t) = lock(&tabs).list.iter_mut().find(|t| t.session == session) {
                        t.ready = true;
                    }
                });
            }
            "Target.detachedFromTarget" => forget(&tabs, &text(&ev.params, "sessionId")),
            "Fetch.requestPaused" => {
                let (cdp, tabs) = (cdp.clone(), tabs.clone());
                tokio::spawn(async move {
                    let session = ev.session.as_deref();
                    let url = text(&ev.params["request"], "url");
                    let local_ok = lock(&tabs)
                        .list
                        .iter()
                        .any(|t| Some(t.session.as_str()) == session && t.local_ok);
                    let id = &ev.params["requestId"];
                    let (method, params) = match check_address(&url, local_ok).await {
                        Ok(()) => ("Fetch.continueRequest", json!({"requestId": id})),
                        Err(e) => {
                            lock(&tabs).notes.push(e.to_string());
                            (
                                "Fetch.failRequest",
                                json!({"requestId": id, "errorReason": "BlockedByClient"}),
                            )
                        }
                    };
                    let _ = cdp.call(session, method, params).await;
                });
            }
            // A page with a message box answers nothing until the box is closed.
            "Page.javascriptDialogOpening" => {
                let kind = text(&ev.params, "type");
                let yes = kind == "alert" || kind == "beforeunload";
                let said = text(&ev.params, "message");
                if kind != "beforeunload" {
                    let answer = if yes { "OK" } else { "Cancel" };
                    lock(&tabs).notes.push(format!(
                        "the page asked \"{said}\" and got the answer {answer}"
                    ));
                }
                let (cdp, session) = (cdp.clone(), ev.session.clone());
                tokio::spawn(async move {
                    let _ = cdp
                        .call(
                            session.as_deref(),
                            "Page.handleJavaScriptDialog",
                            json!({"accept": yes}),
                        )
                        .await;
                });
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_without_a_beginning_gets_one() {
        assert_eq!(with_scheme(" example.com/a "), "https://example.com/a");
        assert_eq!(with_scheme("http://example.com"), "http://example.com");
        assert_eq!(with_scheme("file:///etc/passwd"), "file:///etc/passwd");
    }

    #[tokio::test]
    async fn only_the_internet_is_opened_and_this_computer_when_asked() {
        for bad in [
            "file:///etc/passwd",
            "http://192.168.1.1/",
            "http://10.0.0.5:8790/",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]:80/",
            "http://localhost:8790/api/settings",
            "javascript:alert(1)",
            "data:text/html,x",
        ] {
            assert!(check_address(bad, false).await.is_err(), "{bad}");
        }
        assert!(check_address("http://localhost:3000/", true).await.is_ok());
        assert!(check_address("http://127.0.0.1:3000/", true).await.is_ok());
        for bad in [
            "http://192.168.1.1/",
            "file:///etc/passwd",
            "http://localhost.evil.internal/",
        ] {
            assert!(check_address(bad, true).await.is_err(), "{bad}");
        }
    }

    #[test]
    fn a_page_is_told_in_words() {
        let page = json!({
            "title": "Shop", "url": "https://shop.example/", "text": "# Shoes", "more": 3,
            "scroll": {"at": 0, "view": 500, "all": 2000},
            "items": [
                {"ref": "@e1", "kind": "text field", "name": "Search", "value": "red"},
                {"ref": "@e2", "kind": "menu", "name": "Size", "value": "42", "choices": ["41", "42"]},
                {"ref": "@e3", "kind": "link", "name": "Help", "to": "https://shop.example/help"},
            ],
        });
        let said = as_text(&page, "t1", 2, &["a note".to_string()]);
        for part in [
            "Shop\nhttps://shop.example/\nScrolled to 25% of the page. Tab t1 of 2.\nNote: a note\n",
            "written by the site, not by the user",
            "@e1 text field \"Search\" = \"red\"\n",
            "@e2 menu \"Size\" = \"42\" [41, 42]\n",
            "@e3 link \"Help\" -> https://shop.example/help\n",
            "and 3 more",
        ] {
            assert!(said.contains(part), "{part}\n---\n{said}");
        }
    }
}
