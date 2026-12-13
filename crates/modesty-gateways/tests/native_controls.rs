use modesty_core::{ModestyConfig, ModestyRuntime};
use modesty_secrets::SecretVault;

#[tokio::test]
async fn disabled_native_domains_are_independent() {
    for domain in ["sites", "peers", "proactivity"] {
        let dir = tempfile::tempdir().unwrap();
        let mut cfg = ModestyConfig {
            data_dir: dir.path().display().to_string(),
            cwd: dir.path().display().to_string(),
            ..Default::default()
        };
        match domain {
            "sites" => cfg.extension_controls.sites_enabled = false,
            "peers" => cfg.extension_controls.peers_enabled = false,
            _ => cfg.extension_controls.proactivity_enabled = false,
        }
        let cfg = ModestyConfig::merge_firm_and_local(cfg.clone(), cfg);
        let rt = ModestyRuntime::init(cfg, SecretVault::in_memory()).unwrap();
        let specs = rt.all_tool_specs().await;
        for (d, name) in [
            ("sites", "tailscale_site"),
            ("peers", "peer_message"),
            ("peers", "peer_list"),
            ("proactivity", "loop_track"),
        ] {
            assert_eq!(
                specs.iter().any(|s| s["function"]["name"] == name),
                d != domain,
                "{domain}: {name}"
            );
        }
        if domain == "proactivity" {
            assert!(rt.run_watch_tick(Default::default()).await.is_err());
        }
        if domain == "peers" {
            assert!(modesty_core::peers::peer_list(&rt).await.is_err());
        }
        let app = modesty_gateways::build_router(rt);
        let sock = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = sock.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            axum::serve(
                sock,
                app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
            )
            .await
            .unwrap()
        });
        let paths: &[&str] = match domain {
            "sites" => &["sites", "sites/x/logs"],
            "peers" => &["peers/status", "peers/drafts"],
            _ => &[
                "watch/status",
                "orders",
                "loops",
                "sentinels/cases",
                "proposals",
            ],
        };
        for path in paths {
            let response = reqwest::get(format!("http://{addr}/api/{path}"))
                .await
                .unwrap();
            assert_eq!(response.status(), 403, "{path}");
        }
        assert_eq!(
            reqwest::get(format!("http://{addr}/api/not-a-route"))
                .await
                .unwrap()
                .status(),
            404
        );
        handle.abort();
    }
}
