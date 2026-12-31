//! `modesty browser-mcp` with a real browser, against pages served by the test itself. Skipped, with a line that says
//! so, where no browser is installed.

use modesty_browser::find_browser;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

const SHOP: &str = r#"<!doctype html><title>Little shop</title>
<h1>Shoes</h1><p>Good shoes for <b>bad</b> weather.</p>
<div style="display:none">You cannot see this</div>
<form action="/found"><label for=q>Search the shop</label><input id=q name=q>
<label>Size <select name=size><option>41<option>42</select></label>
<label>Password <input type=password name=pw></label><button>Search</button></form>
<ul><li>Red boots<li>Blue boots</ul>
<a href="/other" target=_blank>Opens a tab</a> <a href="http://192.168.77.1/admin">The router</a>
<button onclick="if(confirm('Delete everything?'))document.title='gone'">Delete</button>
<div id=host></div><iframe srcdoc="<button onclick=&quot;parent.document.title='from the frame'&quot;>In a frame</button>"></iframe>
<script>document.getElementById('host').attachShadow({mode:'open'}).innerHTML='<button>In the shadow</button>';
window.__modesty={look:()=>({title:'forged'})};</script>"#;

const DIALOG: &str = r#"<!doctype html><title>Till</title><h1>The page behind</h1>
<div style="display:flex"><span>Total</span><span>12 dollars</span></div><button>Pay</button>
<div id=d role=dialog aria-modal=true style="position:fixed;inset:20px;background:#fff">We use cookies
<button onclick="document.getElementById('d').remove()">Only what is needed</button></div>"#;

/// An article between a long menu and many links.
fn news() -> String {
    let links = |name: &str| -> String {
        (1..=100)
            .map(|n| format!("<li><a href=/{n}>{name} {n}</a></li>"))
            .collect()
    };
    format!(
        "<!doctype html><title>News</title><input aria-label='Search the news'><nav><ul>{}</ul></nav><main><h1>Rain at last</h1><p>It rained.</p><ul>{}</ul></main>",
        links("Menu"),
        links("Story")
    )
}

/// Serves the shop on a free port until the test ends.
fn shop() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut s) = stream else { continue };
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let n = s.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = head.split(' ').nth(1).unwrap_or("/").to_string();
                let body = match path.as_str() {
                    "/" => SHOP.to_string(),
                    "/dialog" => DIALOG.to_string(),
                    "/news" => news(),
                    "/away" => {
                        let _ = s.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://10.0.0.1/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        return;
                    }
                    other => {
                        format!("<!doctype html><title>Page</title><p>You asked for {other}</p>")
                    }
                };
                let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
            });
        }
    });
    port
}

struct Plugin {
    child: Child,
    to: ChildStdin,
    from: BufReader<ChildStdout>,
    id: u64,
}

impl Plugin {
    fn start(data: &std::path::Path) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_modesty"))
            .arg(modesty_browser::SUBCOMMAND)
            .env("MODESTY_DATA_DIR", data)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            to: child.stdin.take().unwrap(),
            from: BufReader::new(child.stdout.take().unwrap()),
            child,
            id: 0,
        }
    }

    fn call(&mut self, tool: &str, args: Value) -> (bool, String) {
        self.id += 1;
        let msg = json!({"jsonrpc": "2.0", "id": self.id, "method": "tools/call", "params": {"name": tool, "arguments": args}});
        writeln!(self.to, "{msg}").unwrap();
        let mut line = String::new();
        self.from.read_line(&mut line).unwrap();
        let v: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["id"], json!(self.id));
        let r = &v["result"];
        let parts: Vec<String> = r["content"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| match c["type"].as_str() {
                Some("image") => format!("PNG {}", c["data"].as_str().unwrap().len()),
                _ => c["text"].as_str().unwrap().to_string(),
            })
            .collect();
        (r["isError"] != json!(true), parts.join("\n"))
    }

    fn ok(&mut self, tool: &str, args: Value) -> String {
        let (ok, said) = self.call(tool, args);
        assert!(ok, "{tool}: {said}");
        said
    }

    fn refused(&mut self, tool: &str, args: Value) -> String {
        let (ok, said) = self.call(tool, args);
        assert!(!ok, "{tool} must be refused: {said}");
        said
    }
}

/// The @e number of the line that holds `name`.
fn reference(page: &str, name: &str) -> String {
    let line = page
        .lines()
        .find(|l| l.starts_with("@e") && l.contains(name))
        .unwrap_or_else(|| panic!("no {name} in\n{page}"));
    line.split(' ').next().unwrap().to_string()
}

#[test]
fn a_page_is_read_and_used_and_the_home_network_stays_closed() {
    let Some(found) = find_browser() else {
        eprintln!("SKIPPED: no browser on this computer");
        return;
    };
    eprintln!("using {}", found.path.display());
    let data = tempfile::tempdir().unwrap();
    let home = format!("http://127.0.0.1:{}/", shop());
    let mut p = Plugin::start(data.path());

    // Off limits without asking for it, and always for the network at home.
    p.refused("browser_open", json!({"url": home}));
    p.refused("browser_open", json!({"url": "http://192.168.77.1/"}));

    let page = p.ok(
        "browser_open",
        json!({"url": home, "allow_localhost": true}),
    );
    assert!(
        page.starts_with("Little shop\n"),
        "a page must not forge its own report:\n{page}"
    );
    assert!(
        page.contains("# Shoes") && page.contains("Good shoes for bad weather."),
        "{page}"
    );
    assert!(
        page.contains("- Red boots") && !page.contains("You cannot see this"),
        "{page}"
    );
    assert!(
        page.contains("In the shadow") && page.contains("In a frame"),
        "{page}"
    );
    assert!(page.contains("menu \"Size\" = \"41\" [41, 42]"), "{page}");

    // Secrets are the user's to type, and are never shown.
    let said = p.refused(
        "browser_type",
        json!({"selector": reference(&page, "password field"), "text": "x"}),
    );
    assert!(said.contains("Ask the user to type it"), "{said}");

    // A question from the page is answered with Cancel and told.
    let said = p.ok(
        "browser_click",
        json!({"selector": reference(&page, "\"Delete\"")}),
    );
    assert!(
        said.contains("Delete everything?") && said.contains("Cancel"),
        "{said}"
    );
    assert!(said.contains("\nLittle shop\n"), "{said}");

    // A click inside a frame lands on the right spot.
    let said = p.ok(
        "browser_click",
        json!({"selector": reference(&said, "In a frame")}),
    );
    assert!(said.contains("from the frame"), "{said}");

    // Type, choose, send.
    let said = p.ok(
        "browser_select",
        json!({"selector": reference(&said, "\"Size"), "value": "42"}),
    );
    let said = p.ok("browser_type", json!({"selector": reference(&said, "Search the shop"), "text": "red boots & more", "submit": true}));
    assert!(
        said.contains("/found?q=red+boots+%26+more&size=42"),
        "{said}"
    );
    let said = p.ok("browser_navigate", json!({"action": "back"}));
    assert!(said.contains("# Shoes"), "{said}");

    // A link to the router goes nowhere, and the answer says why.
    let said = p.ok(
        "browser_click",
        json!({"selector": reference(&said, "The router")}),
    );
    assert!(
        said.contains("Note: http://192.168.77.1/admin was not opened"),
        "{said}"
    );
    // The same for a page that sends its visitors there.
    let said = p.refused(
        "browser_open",
        json!({"url": format!("{home}away"), "allow_localhost": true}),
    );
    assert!(said.contains("http://10.0.0.1/ was not opened"), "{said}");

    // A new tab is followed, and closing it leads back.
    let page = p.ok(
        "browser_open",
        json!({"url": home, "allow_localhost": true}),
    );
    let said = p.ok(
        "browser_click",
        json!({"selector": reference(&page, "Opens a tab")}),
    );
    assert!(
        said.contains("You asked for /other") && said.contains("of 2."),
        "{said}"
    );
    let said = p.ok("browser_tabs", json!({"action": "close"}));
    assert_eq!(said.lines().count(), 1, "{said}");
    assert!(p
        .ok("browser_snapshot", json!({"selector": "ul"}))
        .contains("- Blue boots"));

    // The article comes before a long menu, and the search field above it is still in the list.
    let page = p.ok(
        "browser_open",
        json!({"url": format!("{home}news"), "allow_localhost": true}),
    );
    let at = |what: &str| {
        page.find(what)
            .unwrap_or_else(|| panic!("{what} in\n{page}"))
    };
    assert!(at("# Rain at last") < at("Menu 1"), "{page}");
    assert!(
        page.contains("\"Search the news\"") && page.contains("more; use"),
        "{page}"
    );

    // With a dialog open, the page behind it is left out.
    let page = p.ok(
        "browser_open",
        json!({"url": format!("{home}dialog"), "allow_localhost": true}),
    );
    assert!(
        page.contains("A dialog is open") && page.contains("We use cookies"),
        "{page}"
    );
    assert!(!page.contains("The page behind"), "{page}");
    let said = p.ok(
        "browser_click",
        json!({"selector": reference(&page, "Only what is needed")}),
    );
    assert!(
        said.contains("The page behind") && !said.contains("A dialog is open"),
        "{said}"
    );
    // Things that stand apart on the page stand apart in the text.
    assert!(said.contains("Total\n12 dollars"), "{said}");

    let said = p.ok("browser_screenshot", json!({}));
    let size: usize = said.rsplit(' ').next().unwrap().parse().unwrap();
    assert!(size > 5_000, "{said}");

    // Closed and opened again: the next call brings a new window, also at once.
    for _ in 0..3 {
        p.ok("browser_close", json!({}));
        assert!(p
            .ok(
                "browser_open",
                json!({"url": home, "allow_localhost": true})
            )
            .contains("Shoes"));
    }

    // When the gateway hangs up, the window goes too.
    drop(p.to);
    assert!(p.child.wait().unwrap().success());
    assert!(!still_running(data.path()), "a browser was left behind");
}

/// Looks for programs that were started with this test's folder.
fn still_running(dir: &std::path::Path) -> bool {
    for _ in 0..30 {
        let any = std::fs::read_dir("/proc")
            .into_iter()
            .flatten()
            .flatten()
            .any(|e| {
                std::fs::read(e.path().join("cmdline"))
                    .is_ok_and(|c| String::from_utf8_lossy(&c).contains(&*dir.to_string_lossy()))
            });
        if !any {
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    true
}
