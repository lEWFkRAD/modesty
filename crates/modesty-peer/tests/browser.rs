//! Holds the browser half of the protocol (`modesty-relay/web/crypto.js`) and this crate
//! together. `browser.json` has something made by each; this test opens what the browser made,
//! and `desktop/tests/join-page.test.mjs` opens what this crate made.
//!
//! After a change of the protocol, write both halves again:
//! `WRITE_BROWSER_JSON=1 cargo test -p modesty-peer --test browser`, then
//! `WRITE_BROWSER_JSON=1 node --test desktop/tests/join-page.test.mjs`.

use modesty_peer::{
    open_envelope, open_hello_envelope, seal_envelope, ContactCard, InnerPayload, LinkFace,
    LinkInside, OuterEnvelope, PeerIdentity, TeamLink,
};
use serde_json::{json, Value};

const FILE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/browser.json");
const RELAY: &str = "https://relay.example.com";

fn host() -> PeerIdentity {
    PeerIdentity::from_raw_scalars(&[1; 32], &[2; 32]).unwrap()
}

fn guest() -> PeerIdentity {
    PeerIdentity::from_raw_scalars(&[3; 32], &[4; 32]).unwrap()
}

fn link() -> TeamLink {
    TeamLink {
        id: "abcDEF123456".to_string(),
        secret: "AAECAwQFBgcICQoLDA0ODw".to_string(),
    }
}

fn from_here() -> Value {
    let (host, guest, link) = (host(), guest(), link());
    let token = link.token().unwrap();
    let card = ContactCard::create(&host, "Zoë & Co", RELAY, &token, false).unwrap();
    let inside = LinkInside {
        card: card.to_uri(),
        id: "p1".to_string(),
        title: "Garden club".to_string(),
        room: true,
        ask: false,
        people: vec![LinkFace {
            id: host.peer_id().to_string(),
            name: "Zoë".to_string(),
        }],
        count: 1,
    };
    let note: InnerPayload = serde_json::from_value(json!({
        "kind": "project", "thread_id": "p1", "hop": 0, "max_hops": 6,
        "body": "{\"type\":\"removed\"}", "artifacts": [], "meta": {"requires_human": false},
    }))
    .unwrap();
    let envelope = seal_envelope(&host, guest.peer_id(), &guest.enc_pk_b64(), &note, 3600).unwrap();
    let person =
        |p: &PeerIdentity| json!({"id": p.peer_id(), "ik": p.id_pk_b64(), "ek": p.enc_pk_b64()});
    json!({
        "host": person(&host),
        "guest": person(&guest),
        "url": link.url(RELAY, "Garden club", Some("Zoë")),
        "token": token,
        "sealed": link.seal(&inside).unwrap(),
        "inside": inside,
        "envelope": envelope,
        "sign_in": guest.sign_relay_auth("relay.example.com", "nonce"),
    })
}

#[test]
fn what_a_browser_seals_opens_here() {
    let read = std::fs::read_to_string(FILE).unwrap_or_else(|_| "{}".to_string());
    let mut both: Value = serde_json::from_str(&read).unwrap();
    if std::env::var_os("WRITE_BROWSER_JSON").is_some() {
        both["here"] = from_here();
        std::fs::write(FILE, serde_json::to_string_pretty(&both).unwrap() + "\n").unwrap();
        return;
    }
    let browser = &both["browser"];
    let hello: OuterEnvelope = serde_json::from_value(browser["hello"].clone()).unwrap();
    hello.validate_basic().unwrap();
    let token = link().token().unwrap();
    let (payload, card) = open_hello_envelope(&host(), &hello, false, |inv| {
        assert_eq!(inv, token);
        Ok(())
    })
    .unwrap();
    assert_eq!(
        (card.id.as_str(), card.name.as_str()),
        (guest().peer_id(), "Bén & Co")
    );
    assert_eq!(payload.body, "Hi, it's Ben 👋");
    assert_eq!(payload.meta.extra.unwrap()["guest"], true);

    let note: OuterEnvelope = serde_json::from_value(browser["note"].clone()).unwrap();
    let payload = open_envelope(&host(), &guest().id_pk_b64(), &note).unwrap();
    assert_eq!(payload.artifacts[0].name, "part");
    assert!(
        open_envelope(&host(), &host().id_pk_b64(), &note).is_err(),
        "not from the host"
    );

    let sig = browser["sign_in"].as_str().unwrap();
    let ok = |nonce| {
        modesty_peer::verify_relay_auth(
            &guest().id_pk_b64(),
            guest().peer_id(),
            "relay.example.com",
            nonce,
            sig,
        )
    };
    assert!(ok("nonce").is_ok());
    assert!(ok("other").is_err());
}
