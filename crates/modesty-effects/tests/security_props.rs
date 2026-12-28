//! Randomized security property tests for effect policy, path normalization,
//! SSRF blocking, and unified-diff application.
//!
//! Uses a deterministic SplitMix64 PRNG and zero extra crate dependencies so
//! the suite compiles fully offline.

#![allow(unexpected_cfgs)]

use modesty_effects::{
    apply_unified_diff, normalize_lexical, validate_public_url, AuditLog, EffectDecision,
    EffectEngine, EffectPolicy, EffectRequest,
};
use modesty_secrets::SecretRedactor;
use std::net::IpAddr;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, RwLock};

struct Rng {
    state: u64,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n.max(1)
    }

    fn random_case(&mut self, text: &str) -> String {
        text.chars()
            .map(|c| {
                if c.is_ascii_alphabetic() && self.below(2) == 0 {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                }
            })
            .collect()
    }
}

fn exec_req(command: String) -> EffectRequest {
    EffectRequest::ExecCommand {
        command,
        cwd: None,
        timeout_secs: None,
    }
}

#[test]
fn hard_deny_command_patterns_always_deny_under_auto_approve() {
    let patterns = EffectPolicy::default().deny_command_patterns;
    assert!(!patterns.is_empty());
    let prefixes = [
        "",
        "echo ok && ",
        "sudo ",
        "bash -c ",
        "cd /tmp; ",
        "printf hi || ",
        "  ",
        "\t",
    ];
    let suffixes = [
        "",
        " ; echo done",
        " && true",
        " | tee log",
        " || false",
        "\n# trailing",
        "   ",
    ];
    let mut rng = Rng::new(0xEFF_EEC7_0001);

    // Pure policy evaluation: hard-deny wins regardless of other policy knobs.
    let mut policy = EffectPolicy {
        auto_apply_verified_diff: true,
        allowed_workspaces: Vec::new(),
        write_file: EffectDecision::Auto,
        exec_command: EffectDecision::Auto,
        plugin_tool: EffectDecision::Auto,
        plugin_tool_read: EffectDecision::Auto,
        send_message: EffectDecision::Auto,
        deny_command_patterns: patterns.clone(),
        confirm_command_patterns: Vec::new(),
        confirm_plugin_tools: Vec::new(),
    };

    // Engine with the session auto-approve toggle enabled.
    let audit = Arc::new(AuditLog::in_memory().unwrap());
    let redactor = Arc::new(RwLock::new(SecretRedactor::default_patterns()));
    let engine = EffectEngine::new(policy.clone(), audit, redactor, None);
    engine.set_auto_approve(true);
    assert!(engine.is_auto_approve());

    for case in 0..800u64 {
        let pat = patterns[rng.below(patterns.len() as u64) as usize].clone();
        let cased = rng.random_case(&pat);
        let prefix = prefixes[rng.below(prefixes.len() as u64) as usize];
        let suffix = suffixes[rng.below(suffixes.len() as u64) as usize];
        let command = format!("{prefix}{cased}{suffix}");
        let req = exec_req(command.clone());
        assert_eq!(
            policy.evaluate(&req),
            EffectDecision::Deny,
            "case {case}: pattern '{pat}' must deny command {command:?}"
        );
        assert_eq!(
            engine.evaluate(&req),
            EffectDecision::Deny,
            "case {case}: auto-approve must not bypass deny for {command:?}"
        );

        // Add whitespace only outside the pattern, and chain with random operator.
        let chain_ops = [" && ", " || ", " ; ", " | ", "\n"];
        let op = chain_ops[rng.below(chain_ops.len() as u64) as usize];
        let chained = format!("true{op}{cased}");
        let req2 = exec_req(chained.clone());
        assert_eq!(policy.evaluate(&req2), EffectDecision::Deny);
        assert_eq!(engine.evaluate(&req2), EffectDecision::Deny);
    }

    // Auto-approve still auto-approves benign commands (sanity check that the
    // toggle is actually active during the deny assertions above).
    let benign = exec_req("echo hello".to_string());
    assert_eq!(engine.evaluate(&benign), EffectDecision::Auto);

    // Custom deny pattern is honored as well.
    policy.deny_command_patterns.push("curl | sh".to_string());
    for case in 0..200u64 {
        let cased = rng.random_case("curl | sh");
        let cmd = format!("{}echo hi; {cased}", " ".repeat((case % 3) as usize));
        let req = exec_req(cmd);
        assert_eq!(policy.evaluate(&req), EffectDecision::Deny);
    }
}

#[test]
fn normalize_lexical_removes_parent_components_and_is_idempotent() {
    let mut rng = Rng::new(0xEFF_EEC7_0002);
    let parts = [".", "..", "a", "b", "c c", "..hidden", "x.y", "..."];
    for case in 0..500u64 {
        let mut p = PathBuf::from("/");
        let depth = rng.below(9);
        for _ in 0..depth {
            p.push(parts[rng.below(parts.len() as u64) as usize]);
        }
        let once = normalize_lexical(&p);
        assert!(
            once.components().all(|c| c != Component::ParentDir),
            "case {case}: normalized {p:?} still has ParentDir: {once:?}"
        );
        let twice = normalize_lexical(&once);
        assert_eq!(
            once, twice,
            "case {case}: normalize not idempotent for {p:?}"
        );
        assert!(
            once.is_absolute(),
            "case {case}: absolute path stayed absolute"
        );
    }

    // Representative explicit cases.
    assert_eq!(
        normalize_lexical(Path::new("/a/b/../../c")),
        PathBuf::from("/c")
    );
    assert_eq!(normalize_lexical(Path::new("/../..")), PathBuf::from("/"));
    assert_eq!(
        normalize_lexical(Path::new("/a/./b/")),
        PathBuf::from("/a/b")
    );
}

fn random_blocked_v4(rng: &mut Rng) -> String {
    let a = rng.below(255) as u8;
    let b = rng.below(255) as u8;
    let c = rng.below(255) as u8;
    match rng.below(8) {
        0 => format!("127.{a}.{b}.{c}"),
        1 => format!("10.{a}.{b}.{c}"),
        2 => format!("172.{}.{b}.{c}", 16 + rng.below(16) as u8),
        3 => format!("192.168.{a}.{b}"),
        4 => format!("169.254.{a}.{b}"),
        5 => format!("100.{}.{b}.{c}", 64 + rng.below(64) as u8),
        6 => format!("0.{a}.{b}.{c}"),
        _ => format!("{}.{a}.{b}.{c}", 224 + rng.below(32) as u8),
    }
}

fn random_blocked_v6(rng: &mut Rng) -> String {
    let a = rng.below(0xffff) as u16;
    let b = rng.below(0xffff) as u16;
    let c = rng.below(0xff) as u16;
    match rng.below(8) {
        0 => "::1".to_string(),
        1 => "::".to_string(),
        2 => format!("fc{c:02x}::{a:x}:{b:x}"),
        3 => format!("fd{c:02x}::{a:x}:{b:x}"),
        4 => format!("fe80::{a:x}:{b:x}"),
        5 => format!("ff02::{a:x}:{b:x}"),
        6 => format!("::ffff:{}", random_blocked_v4(rng)),
        _ => format!("2001:db8::{a:x}:{b:x}"),
    }
}

#[test]
fn blocked_ip_ranges_reject_private_loopback_metadata_and_mapped_ipv6() {
    let mut rng = Rng::new(0xEFF_EEC7_0003);
    for case in 0..1500u64 {
        let v4 = random_blocked_v4(&mut rng);
        let ip: IpAddr = v4.parse().unwrap();
        assert!(
            modesty_effects::is_blocked_ip(ip),
            "case {case}: private/reserved IPv4 {v4} must be blocked"
        );
        let v6 = random_blocked_v6(&mut rng);
        let ip6: IpAddr = v6.parse().unwrap();
        assert!(
            modesty_effects::is_blocked_ip(ip6),
            "case {case}: private/reserved IPv6 {v6} must be blocked"
        );
    }

    // Boundary checks around RFC1918 and CGNAT edges.
    let must_block = [
        "127.0.0.1",
        "127.255.255.254",
        "10.0.0.0",
        "10.255.255.255",
        "172.16.0.1",
        "172.31.255.254",
        "192.168.0.0",
        "192.168.255.255",
        "169.254.169.254",
        "169.254.0.1",
        "100.64.0.0",
        "100.127.255.255",
        "0.0.0.0",
        "::1",
        "::",
        "fc00::1",
        "fd12:3456:789a::1",
        "fe80::1",
        "fe80::abcd:1234",
        "ff02::1",
        "::ffff:127.0.0.1",
        "::ffff:169.254.169.254",
        "::ffff:10.0.0.1",
        "::ffff:172.16.0.1",
        "::ffff:192.168.1.1",
        "::ffff:100.64.0.1",
    ];
    for raw in must_block {
        let ip: IpAddr = raw.parse().unwrap();
        assert!(modesty_effects::is_blocked_ip(ip), "{raw} must be blocked");
    }

    // Public addresses must not be blocked by the IP helper.
    for raw in [
        "1.1.1.1",
        "8.8.8.8",
        "93.184.216.34",
        "2606:4700:4700::1111",
    ] {
        let ip: IpAddr = raw.parse().unwrap();
        assert!(!modesty_effects::is_blocked_ip(ip), "{raw} must be allowed");
    }
}

#[tokio::test]
async fn validate_public_url_blocks_all_restricted_targets() {
    let mut rng = Rng::new(0xEFF_EEC7_0004);
    for case in 0..400u64 {
        let v4 = random_blocked_v4(&mut rng);
        let url = format!("http://{v4}/path");
        assert!(
            validate_public_url(&url).await.is_err(),
            "case {case}: {url} must be rejected"
        );
        let v6 = random_blocked_v6(&mut rng);
        let url6 = format!("http://[{v6}]/path");
        assert!(
            validate_public_url(&url6).await.is_err(),
            "case {case}: {url6} must be rejected"
        );
    }

    let blocked_urls = [
        "http://127.0.0.1/",
        "https://127.1.2.3/",
        "http://10.0.0.1/",
        "http://172.16.0.1/",
        "http://172.31.255.254/",
        "http://192.168.1.1/",
        "http://169.254.169.254/latest/meta-data/",
        "http://100.64.0.1/",
        "http://100.127.255.254/",
        "http://[::1]/",
        "http://[fe80::1]/",
        "http://[fc00::1]/",
        "http://[fd12:3456:789a::1]/",
        "http://[::ffff:127.0.0.1]/",
        "http://[::ffff:169.254.169.254]/",
        "http://localhost/",
        "http://foo.localhost/",
        "http://metadata.google.internal/computeMetadata/v1/",
        "http://metadata/latest",
        "http://service.internal/",
        "http://printer.local/",
        "ftp://1.1.1.1/file",
        "file:///etc/passwd",
        "javascript:alert(1)",
        "http://[::ffff:10.0.0.5]/",
    ];
    for url in blocked_urls {
        assert!(
            validate_public_url(url).await.is_err(),
            "{url} must be rejected by SSRF guard"
        );
    }

    for ok in [
        "https://1.1.1.1/dns-query",
        "https://8.8.8.8/",
        "https://[2606:4700:4700::1111]/",
        "http://93.184.216.34/",
    ] {
        assert!(
            validate_public_url(ok).await.is_ok(),
            "{ok} should be accepted as a public literal"
        );
    }
}

fn two_file_diff(first_new: &str, second_new: &str, second_old_matches: bool) -> String {
    let second_old = if second_old_matches {
        "two"
    } else {
        "wrong-context"
    };
    format!(
        "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n alpha\n-beta\n+{first_new}\n\
--- a/b.txt\n+++ b/b.txt\n@@ -1,2 +1,2 @@\n one\n-{second_old}\n+{second_new}\n"
    )
}

fn single_file_diff(path: &str, old: &str, new: &str) -> String {
    format!("--- a/{path}\n+++ b/{path}\n@@ -1,1 +1,1 @@\n-{old}\n+{new}\n")
}

#[test]
fn symlink_escape_and_failing_multifile_diffs_preserve_original_bytes() {
    let base = tempfile::tempdir().unwrap();
    let mut rng = Rng::new(0xEFF_EEC7_0005);

    // 250 randomized failing multi-file diffs: validation of all hunks happens
    // before any write, so both files retain their exact original bytes.
    for case in 0..250u64 {
        let repo = base.path().join(format!("fail-{case}"));
        std::fs::create_dir_all(&repo).unwrap();
        let a_orig = b"alpha\nbeta\n";
        let b_orig = b"one\ntwo\n";
        std::fs::write(repo.join("a.txt"), a_orig).unwrap();
        std::fs::write(repo.join("b.txt"), b_orig).unwrap();
        let new_a = format!("newa-{case}");
        let new_b = format!("newb-{}", rng.below(1000));
        let diff = two_file_diff(&new_a, &new_b, false);
        let res = apply_unified_diff(&repo, &diff, None);
        assert!(res.is_err(), "case {case}: failing diff must error");
        assert_eq!(std::fs::read(repo.join("a.txt")).unwrap(), a_orig);
        assert_eq!(std::fs::read(repo.join("b.txt")).unwrap(), b_orig);
        // No temporary files left behind.
        let leftovers: Vec<String> = std::fs::read_dir(&repo)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().to_string())
            .filter(|n| n.ends_with(".tmp"))
            .collect();
        assert!(
            leftovers.is_empty(),
            "case {case}: temp files left {leftovers:?}"
        );
    }

    // 250 randomized symlink-escape attempts. A valid earlier file in the same
    // diff must also stay untouched because all paths validate before writes.
    for case in 0..250u64 {
        let repo = base.path().join(format!("sym-{case}"));
        let outside = base.path().join(format!("outside-{case}"));
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let a_orig = b"alpha\nbeta\n";
        let outside_orig = format!("secret-outside-{case}");
        std::fs::write(repo.join("a.txt"), a_orig).unwrap();
        std::fs::write(outside.join("target.txt"), outside_orig.as_bytes()).unwrap();
        std::os::unix::fs::symlink(outside.join("target.txt"), repo.join("escape.txt")).unwrap();

        let new_a = format!("changed-{case}");
        let new_link = format!("overwrite-{}", rng.below(1000));
        let diff = format!(
            "--- a/a.txt\n+++ b/a.txt\n@@ -1,2 +1,2 @@\n alpha\n-beta\n+{new_a}\n\
             --- a/escape.txt\n+++ b/escape.txt\n@@ -1,1 +1,1 @@\n-{outside_orig}\n+{new_link}\n"
        );
        let res = apply_unified_diff(&repo, &diff, None);
        assert!(res.is_err(), "case {case}: symlink escape must be rejected");
        assert_eq!(std::fs::read(repo.join("a.txt")).unwrap(), a_orig);
        assert_eq!(
            std::fs::read(outside.join("target.txt")).unwrap(),
            outside_orig.as_bytes()
        );
    }

    // Sanity: a valid single-file diff still applies atomically.
    let repo = base.path().join("valid");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join("c.txt"), b"old\n").unwrap();
    let diff = single_file_diff("c.txt", "old", "new");
    let written = apply_unified_diff(&repo, &diff, None).unwrap();
    assert_eq!(written.len(), 1);
    assert_eq!(
        std::fs::read_to_string(repo.join("c.txt")).unwrap(),
        "new\n"
    );
}

#[cfg(kani)]
mod kani_proofs {
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    /// Independent CIDR-based policy predicate for the IPv4 SSRF guard.
    fn v4_must_block(n: u32) -> bool {
        (n & 0xff00_0000) == 0x0000_0000 // 0.0.0.0/8
            || (n & 0xff00_0000) == 0x0a00_0000 // 10.0.0.0/8
            || (n & 0xffc0_0000) == 0x6440_0000 // 100.64.0.0/10 CGNAT
            || (n & 0xff00_0000) == 0x7f00_0000 // 127.0.0.0/8 loopback
            || (n & 0xffff_0000) == 0xa9fe_0000 // 169.254.0.0/16 link-local
            || (n & 0xfff0_0000) == 0xac10_0000 // 172.16.0.0/12
            || (n & 0xffff_ff00) == 0xc000_0000 // 192.0.0.0/24
            || (n & 0xffff_ff00) == 0xc000_0200 // 192.0.2.0/24
            || (n & 0xffff_ff00) == 0xc058_6300 // 192.88.99.0/24
            || (n & 0xffff_0000) == 0xc0a8_0000 // 192.168.0.0/16
            || (n & 0xfffe_0000) == 0xc612_0000 // 198.18.0.0/15
            || (n & 0xffff_ff00) == 0xc633_6400 // 198.51.100.0/24
            || (n & 0xffff_ff00) == 0xcb00_7100 // 203.0.113.0/24
            || n >= 0xe000_0000 // 224.0.0.0/4 and reserved/broadcast
    }

    #[kani::proof]
    fn is_blocked_ipv4_matches_ssrf_policy_for_all_u32() {
        let bits: u32 = kani::any();
        let ip = Ipv4Addr::from(bits);
        kani::assert(
            modesty_effects::is_blocked_ip(IpAddr::V4(ip)) == v4_must_block(bits),
            "IPv4 SSRF guard must match private/loopback/link-local/CGNAT/reserved CIDRs",
        );
    }

    /// Independent predicate for the IPv6 SSRF guard (RFC ranges plus mapped
    /// and compatibility forms that delegate to the IPv4 guard).
    fn v6_must_block(bytes: [u8; 16]) -> bool {
        let ip = Ipv6Addr::from(bytes);
        let segs = ip.segments();
        let v4_of = |hi: u16, lo: u16| {
            let n = ((hi as u32) << 16) | (lo as u32);
            v4_must_block(n)
        };
        ip.is_unspecified()
            || ip.is_loopback()
            // ::ffff:a.b.c.d (IPv4-mapped)
            || (segs[0] == 0
                && segs[1] == 0
                && segs[2] == 0
                && segs[3] == 0
                && segs[4] == 0
                && segs[5] == 0xffff
                && v4_of(segs[6], segs[7]))
            // ::a.b.c.d (IPv4-compatible)
            || (segs[0] == 0
                && segs[1] == 0
                && segs[2] == 0
                && segs[3] == 0
                && segs[4] == 0
                && segs[5] == 0
                && v4_of(segs[6], segs[7]))
            // 64:ff9b::/96 and 64:ff9b:1::/48 (NAT64)
            || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0
                && segs[3] == 0 && segs[4] == 0 && segs[5] == 0)
            || (segs[0] == 0x0064 && segs[1] == 0xff9b && segs[2] == 0x0001)
            // 100::/64 discard-only
            || (segs[0] == 0x0100 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0)
            // transparent IPv4-mapped prefix ::ffff:0:a.b.c.d
            || (segs[0] == 0 && segs[1] == 0 && segs[2] == 0 && segs[3] == 0
                && segs[4] == 0xffff && segs[5] == 0)
            // 2001::/23 Teredo/IETF, 2001:db8::/32 documentation
            || (segs[0] == 0x2001 && (segs[1] & 0xfe00) == 0)
            || (segs[0] == 0x2001 && segs[1] == 0x0db8)
            // 3fff::/20 documentation, 5f00::/16 SRv6, 2002::/16 6to4
            || (segs[0] == 0x3fff && (segs[1] & 0xf000) == 0)
            || segs[0] == 0x5f00
            || segs[0] == 0x2002
            // fc00::/7 ULA, fe80::/10 link-local, fec0::/10 site-local,
            // ff00::/8 multicast
            || (segs[0] & 0xfe00) == 0xfc00
            || (segs[0] & 0xffc0) == 0xfe80
            || (segs[0] & 0xffc0) == 0xfec0
            || (segs[0] & 0xff00) == 0xff00
    }

    #[kani::proof]
    fn is_blocked_ipv6_matches_ssrf_policy_for_all_bytes() {
        let bytes: [u8; 16] = kani::any();
        let ip = Ipv6Addr::from(bytes);
        kani::assert(
            modesty_effects::is_blocked_ip(IpAddr::V6(ip)) == v6_must_block(bytes),
            "IPv6 SSRF guard must match ULA/link-local/multicast/mapped/documentation ranges",
        );
    }
}
