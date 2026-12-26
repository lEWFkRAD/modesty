use super::*;
use modesty_effects::EffectPolicy;
use modesty_llm::BoxFuture;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

type MockRouteMap = BTreeMap<(u16, String), (String, String, SiteExposure)>;

struct MockTailscaleRunner {
    dns: String,
    routes: StdMutex<MockRouteMap>,
    calls: StdMutex<Vec<Vec<String>>>,
}

impl MockTailscaleRunner {
    fn new(dns: &str) -> Self {
        Self {
            dns: dns.to_string(),
            routes: StdMutex::new(BTreeMap::new()),
            calls: StdMutex::new(Vec::new()),
        }
    }

    fn seed_route(&self, port: u16, mount: &str, kind: &str, target: &str, exp: SiteExposure) {
        self.routes.lock().unwrap().insert(
            (port, mount.to_string()),
            (kind.to_string(), target.to_string(), exp),
        );
    }

    fn serve_status_json(&self) -> String {
        let routes = self.routes.lock().unwrap();
        let mut web = serde_json::Map::new();
        let mut funnel = serde_json::Map::new();
        for ((port, mount), (kind, target, exp)) in routes.iter() {
            let key = format!("{}:{port}", self.dns);
            if *exp == SiteExposure::Funnel {
                funnel.insert(key.clone(), Value::Bool(true));
            }
            let entry = web
                .entry(key)
                .or_insert_with(|| serde_json::json!({ "Handlers": {} }));
            let handler = if kind == "static" {
                serde_json::json!({ "Path": target })
            } else {
                serde_json::json!({ "Proxy": target })
            };
            entry["Handlers"]
                .as_object_mut()
                .unwrap()
                .insert(mount.clone(), handler);
        }
        serde_json::json!({
            "Web": web,
            "AllowFunnel": funnel,
        })
        .to_string()
    }
}

impl TailscaleRunner for MockTailscaleRunner {
    fn run<'a>(&'a self, args: &'a [String]) -> BoxFuture<'a, Result<TailscaleCmdOutput>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(args.to_vec());
            if args.first().map(String::as_str) == Some("status") {
                let body = serde_json::json!({
                        "BackendState": "Running",
                        "MagicDNSSuffix": "tail0a1b2c.ts.net",
                        "CurrentTailnet": { "Name": "onyx.ts.net", "MagicDNSSuffix": "tail0a1b2c.ts.net" },
                        "Self": {
                            "DNSName": format!("{}.", self.dns),
                            "HostName": "Onyx-Linux",
                            "Online": true,
                            "TailscaleIPs": ["100.64.0.20"],
                            "CapMap": { "funnel": [], "https": [] }
                        }
                    })
                    .to_string();
                return Ok(TailscaleCmdOutput {
                    success: true,
                    code: 0,
                    stdout: body,
                    stderr: String::new(),
                });
            }
            if args.len() >= 2 && args[0] == "serve" && args[1] == "status" {
                return Ok(TailscaleCmdOutput {
                    success: true,
                    code: 0,
                    stdout: self.serve_status_json(),
                    stderr: String::new(),
                });
            }
            if args.first().map(String::as_str) == Some("serve")
                || args.first().map(String::as_str) == Some("funnel")
            {
                let exp = if args[0] == "funnel" {
                    SiteExposure::Funnel
                } else {
                    SiteExposure::Tailnet
                };
                let mut port: u16 = 443;
                let mut mount = "/".to_string();
                for a in &args[1..] {
                    if let Some(p) = a.strip_prefix("--https=") {
                        port = p.parse().unwrap_or(443);
                    } else if let Some(m) = a.strip_prefix("--set-path=") {
                        mount = m.to_string();
                    }
                }
                let target = args.last().cloned().unwrap_or_default();
                if target == "off" {
                    self.routes.lock().unwrap().remove(&(port, mount));
                } else {
                    let kind = if target.starts_with("http://")
                        || target.starts_with("https://")
                        || target.starts_with("https+insecure://")
                    {
                        "proxy"
                    } else {
                        "static"
                    };
                    self.routes
                        .lock()
                        .unwrap()
                        .insert((port, mount), (kind.to_string(), target, exp));
                }
                return Ok(TailscaleCmdOutput {
                    success: true,
                    code: 0,
                    stdout: String::new(),
                    stderr: String::new(),
                });
            }
            Ok(TailscaleCmdOutput {
                success: false,
                code: 1,
                stdout: String::new(),
                stderr: format!("unsupported mock args: {args:?}"),
            })
        })
    }
}

#[test]
fn validators_enforce_security_boundaries() {
    assert_eq!(validate_slug("My-Site-1").unwrap(), "my-site-1");
    assert!(validate_slug("../etc").is_err());
    assert!(validate_slug("status").is_err());
    assert!(validate_slug("-bad").is_err());

    assert_eq!(validate_mount_path("/sites/demo/").unwrap(), "/sites/demo");
    assert!(validate_mount_path("/sites/../etc").is_err());
    assert!(validate_mount_path("no-leading-slash").is_err());

    assert_eq!(
        validate_loopback_upstream("5173").unwrap(),
        ("http://127.0.0.1:5173".to_string(), 5173)
    );
    assert!(validate_loopback_upstream("http://169.254.169.254:80").is_err());
    assert!(validate_loopback_upstream("http://192.168.1.10:8080").is_err());
    assert!(validate_loopback_upstream("http://user:pass@127.0.0.1:8000").is_err());
    // Modesty's own host services are never valid proxy upstreams, while a
    // normal loopback dev-server port still is.
    for denied in DENIED_PROXY_UPSTREAM_PORTS {
        assert!(
            validate_loopback_upstream(&denied.to_string()).is_err(),
            "port {denied} must be denied as a bare port"
        );
        assert!(
            validate_loopback_upstream(&format!("http://127.0.0.1:{denied}")).is_err(),
            "port {denied} must be denied as a URL"
        );
    }
    assert_eq!(
        validate_loopback_upstream("3000").unwrap(),
        ("http://127.0.0.1:3000".to_string(), 3000)
    );

    assert!(validate_external_url("https://winhost.tail0a1b2c.ts.net:8463").is_ok());
    assert!(validate_external_url("http://100.64.0.22:8080").is_ok());
    assert!(validate_external_url("javascript:alert(1)").is_err());
    assert!(validate_external_url("file:///etc/passwd").is_err());

    assert!(sanitize_rel_site_file("index.html").is_ok());
    assert!(sanitize_rel_site_file("assets/app.js").is_ok());
    assert!(sanitize_rel_site_file("../secret.txt").is_err());
    assert!(sanitize_rel_site_file("/etc/passwd").is_err());
}

#[test]
fn sensitive_static_dirs_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join(".modesty");
    std::fs::create_dir_all(data_dir.join("sites/demo")).unwrap();

    assert!(is_sensitive_static_dir(&data_dir, &data_dir, None));
    assert!(is_sensitive_static_dir(
        &data_dir.join("backups"),
        &data_dir,
        None
    ));
    assert!(!is_sensitive_static_dir(
        &data_dir.join("sites/demo"),
        &data_dir,
        Some(&data_dir.join("sites/demo"))
    ));
    assert!(is_sensitive_static_dir(
        Path::new("/home/alice/.ssh"),
        &data_dir,
        None
    ));
    assert!(is_sensitive_static_dir(Path::new("/etc"), &data_dir, None));
}

#[test]
fn parse_real_onyx_serve_json() {
    let sample = r#"{
          "Web": {
            "onyx-linux.tail0a1b2c.ts.net:443": {
              "Handlers": {
                "/": { "Proxy": "http://127.0.0.1:8791" },
                "/modesty": { "Proxy": "http://127.0.0.1:8790" }
              }
            },
            "onyx-linux.tail0a1b2c.ts.net:8443": {
              "Handlers": { "/": { "Proxy": "http://127.0.0.1:8003" } }
            },
            "winhost.tail0a1b2c.ts.net:8463": {
              "Handlers": { "/": { "Path": "/tmp/groceries" } }
            }
          },
          "AllowFunnel": {
            "onyx-linux.tail0a1b2c.ts.net:8443": true
          }
        }"#;
    let routes = parse_serve_status_json(sample).unwrap();
    assert_eq!(routes.len(), 4);
    assert_eq!(routes[0].url, "https://onyx-linux.tail0a1b2c.ts.net");
    assert_eq!(
        routes[1].url,
        "https://onyx-linux.tail0a1b2c.ts.net/modesty"
    );
    assert_eq!(routes[2].exposure, SiteExposure::Funnel);
    assert_eq!(routes[3].target_kind, "static");
}

#[tokio::test]
async fn full_lifecycle_static_pin_discover_adopt_and_funnel_guard() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("modesty-data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let redactor = Arc::new(StdRwLock::new(SecretRedactor::default_patterns()));
    let mock = Arc::new(MockTailscaleRunner::new("onyx-linux.tail0a1b2c.ts.net"));
    mock.seed_route(
        8444,
        "/",
        "proxy",
        "http://127.0.0.1:8123",
        SiteExposure::Tailnet,
    );
    let mgr = TailscaleSitesManager::with_runner(data_dir.clone(), redactor, mock.clone());
    let policy = EffectPolicy::default();

    // 1. Deploy static site with inline HTML (auto-allocates :8500)
    let site = mgr
        .create_or_deploy(
            CreateSiteRequest {
                slug: "grocery-list".into(),
                name: Some("Grocery List".into()),
                html: Some("<h1>Groceries</h1>".into()),
                ..Default::default()
            },
            &policy,
        )
        .await
        .unwrap();
    assert_eq!(site.https_port, Some(8500));
    assert_eq!(site.url, "https://onyx-linux.tail0a1b2c.ts.net:8500");
    assert!(site.serving);
    assert!(data_dir.join("sites/grocery-list/index.html").exists());

    // 2. Funnel without confirm_funnel is rejected
    let funnel_err = mgr
        .create_or_deploy(
            CreateSiteRequest {
                slug: "public-demo".into(),
                html: Some("hi".into()),
                https_port: Some(8443),
                exposure: Some(SiteExposure::Funnel),
                confirm_funnel: false,
                ..Default::default()
            },
            &policy,
        )
        .await;
    assert!(funnel_err.is_err());

    // 3. Pin an external site on WINHOST
    let pinned = mgr
        .create_or_deploy(
            CreateSiteRequest {
                slug: "winhost-groceries".into(),
                name: Some("WINHOST Groceries".into()),
                external_url: Some("https://winhost.tail0a1b2c.ts.net:8463".into()),
                ..Default::default()
            },
            &policy,
        )
        .await
        .unwrap();
    assert_eq!(pinned.source, SiteSource::Pinned);
    assert_eq!(pinned.url, "https://winhost.tail0a1b2c.ts.net:8463");

    // 4. Snapshot merges managed, pinned, and discovered (:8444)
    let snap = mgr.list_snapshot().await;
    assert_eq!(snap.next_port, 8501);
    assert_eq!(snap.sites.len(), 3);
    assert!(snap
        .sites
        .iter()
        .any(|s| s.source == SiteSource::Discovered && s.https_port == Some(8444)));

    // 5. Adopt discovered route :8444
    let adopted = mgr
        .adopt_discovered(AdoptSiteRequest {
            https_port: 8444,
            mount_path: "/".into(),
            slug: "home-assistant".into(),
            name: Some("Home Assistant".into()),
            description: None,
            icon: None,
            pinned: true,
        })
        .await
        .unwrap();
    assert!(adopted.adopted);
    assert!(adopted.serving);

    // 6. Stop and remove managed static site + delete managed files
    let stopped = mgr.stop_site("grocery-list").await.unwrap();
    assert!(!stopped.serving);
    mgr.remove_site("grocery-list", true).await.unwrap();
    assert!(!data_dir.join("sites/grocery-list").exists());
}

#[tokio::test]
async fn proxy_sites_cannot_target_host_services_or_use_funnel() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("modesty-data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let redactor = Arc::new(StdRwLock::new(SecretRedactor::default_patterns()));
    let mock = Arc::new(MockTailscaleRunner::new("onyx-linux.tail0a1b2c.ts.net"));
    let mgr = TailscaleSitesManager::with_runner(data_dir, redactor, mock);
    let policy = EffectPolicy::default();

    // Proxying one of Modesty's own host services (the door) is refused.
    let denied = mgr
        .create_or_deploy(
            CreateSiteRequest {
                slug: "sneaky-door".into(),
                local_port: Some(8010),
                ..Default::default()
            },
            &policy,
        )
        .await;
    assert!(denied.is_err());

    // Funnel (public internet) exposure is refused for proxy sites even
    // with confirm_funnel set.
    let funnel = mgr
        .create_or_deploy(
            CreateSiteRequest {
                slug: "public-proxy".into(),
                local_port: Some(3000),
                https_port: Some(8443),
                exposure: Some(SiteExposure::Funnel),
                confirm_funnel: true,
                ..Default::default()
            },
            &policy,
        )
        .await;
    assert!(funnel.is_err());

    // A normal loopback dev server, tailnet-only, is accepted.
    let ok = mgr
        .create_or_deploy(
            CreateSiteRequest {
                slug: "dev-app".into(),
                local_port: Some(3000),
                ..Default::default()
            },
            &policy,
        )
        .await
        .unwrap();
    assert_eq!(ok.kind, SiteKind::Proxy);
}

#[tokio::test]
async fn supervised_process_captures_redacted_logs_and_blocks_hard_deny() {
    let tmp = tempfile::tempdir().unwrap();
    let data_dir = tmp.path().join("modesty-data");
    std::fs::create_dir_all(&data_dir).unwrap();
    let mut r = SecretRedactor::default_patterns();
    r.add_literal("SUPER_SECRET_TOKEN_999");
    let redactor = Arc::new(StdRwLock::new(r));
    let mock = Arc::new(MockTailscaleRunner::new("onyx-linux.tail0a1b2c.ts.net"));
    let mgr = TailscaleSitesManager::with_runner(data_dir.clone(), redactor, mock);
    let policy = EffectPolicy::default();

    // Hard-deny destructive command rejected
    let denied = mgr
        .create_or_deploy(
            CreateSiteRequest {
                slug: "bad-app".into(),
                local_port: Some(19123),
                command: Some("rm -rf /".into()),
                ..Default::default()
            },
            &policy,
        )
        .await;
    assert!(denied.is_err());

    // Safe command runs, emits redacted logs, and stops cleanly
    let cmd = if cfg!(windows) {
        "echo boot SUPER_SECRET_TOKEN_999 && ping -n 10 127.0.0.1 >nul"
    } else {
        "echo boot SUPER_SECRET_TOKEN_999; sleep 10"
    };
    let app = mgr
        .create_or_deploy(
            CreateSiteRequest {
                slug: "echo-app".into(),
                local_port: Some(19124),
                command: Some(cmd.into()),
                cwd: Some(data_dir.to_string_lossy().into_owned()),
                ..Default::default()
            },
            &policy,
        )
        .await
        .unwrap();
    assert!(app.has_command);
    tokio::time::sleep(Duration::from_millis(250)).await;
    let logs = mgr.site_logs("echo-app", 50).await.unwrap();
    let joined = logs.lines.join("\n");
    assert!(joined.contains("boot "), "logs were: {joined}");
    assert!(
        !joined.contains("SUPER_SECRET_TOKEN_999"),
        "secret leaked into logs: {joined}"
    );
    let stopped = mgr.stop_site("echo-app").await.unwrap();
    assert!(!stopped.serving);
}
