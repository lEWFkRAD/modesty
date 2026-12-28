//! The one link that lets people into a team or project.
//!
//! `https://<relay>/join/<name>-<id>#<secret>` opens in any browser. The relay keeps a sealed
//! note under `id`. The secret stands after the `#`, which browsers never send, so only someone
//! who holds the whole link can read the note. In it is the contact card of whoever keeps the
//! log, with a token that is good for this team and nothing else.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::crypto::{decode_b64url, encode_b64url, hkdf_sha256, random_bytes};
use crate::error::{PeerError, Result};
use crate::MAX_CARD_NAME_CHARS;

/// How long a link works after it was last looked up in the app.
pub const LINK_TTL_SECS: i64 = 7 * 86_400;
/// Largest sealed note, as text.
pub const MAX_LINK_SEALED: usize = 4 * 1024;

const ID_CHARS: usize = 12;
const NOTE_INFO: &[u8] = b"modesty-link-v1";
const TOKEN_INFO: &[u8] = b"modesty-link-inv-v1";

/// What a link consists of. Both parts are random.
#[derive(Clone, PartialEq, Eq)]
pub struct TeamLink {
    pub id: String,
    pub secret: String,
}

/// The secret lets people in, so it stays out of the debug text.
impl std::fmt::Debug for TeamLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TeamLink")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

/// Someone who is in it already, as the page shows them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkFace {
    pub id: String,
    pub name: String,
}

/// What the page or app learns from a link before anybody is in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkInside {
    /// `modesty://peer?...` of the one who keeps the log.
    pub card: String,
    /// The team or project.
    pub id: String,
    pub title: String,
    /// A team instead of a project.
    #[serde(default)]
    pub room: bool,
    /// Somebody says yes before anyone comes in.
    #[serde(default)]
    pub ask: bool,
    /// A few people who are in it. Empty when somebody has to say yes first.
    #[serde(default)]
    pub people: Vec<LinkFace>,
    /// How many are in it.
    #[serde(default)]
    pub count: usize,
}

pub fn is_link_id_shape(id: &str) -> bool {
    (8..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// The part of the address a person can read. Empty for names without latin letters.
fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() >= 40 {
            break;
        }
    }
    out.trim_end_matches('-').to_string()
}

impl Default for TeamLink {
    fn default() -> Self {
        Self::new()
    }
}

impl TeamLink {
    pub fn new() -> Self {
        let mut id = String::new();
        while id.len() < ID_CHARS {
            let text = encode_b64url(&random_bytes::<16>());
            let left = ID_CHARS - id.len();
            id.extend(text.chars().filter(char::is_ascii_alphanumeric).take(left));
        }
        Self {
            id,
            secret: encode_b64url(&random_bytes::<16>()),
        }
    }

    fn derive(&self, info: &[u8]) -> Result<[u8; 32]> {
        let secret = decode_b64url(&self.secret)?;
        if secret.len() != 16 || !is_link_id_shape(&self.id) {
            return Err(PeerError::InvalidInvite("bad team link".to_string()));
        }
        Ok(hkdf_sha256(&secret, self.id.as_bytes(), info))
    }

    /// The invite token in the card. It follows from the secret, so there is one thing to keep.
    pub fn token(&self) -> Result<String> {
        Ok(encode_b64url(&self.derive(TOKEN_INFO)?[..16]))
    }

    fn aad(&self) -> String {
        format!("modesty-link-v1|{}", self.id)
    }

    pub fn seal(&self, inside: &LinkInside) -> Result<String> {
        let nonce = random_bytes::<12>();
        let cipher = ChaCha20Poly1305::new(&Key::from(self.derive(NOTE_INFO)?));
        let sealed = cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: &serde_json::to_vec(inside)?,
                    aad: self.aad().as_bytes(),
                },
            )
            .map_err(|e| PeerError::Crypto(format!("could not seal the link: {e}")))?;
        let text = encode_b64url(&[&nonce[..], &sealed[..]].concat());
        if text.len() > MAX_LINK_SEALED {
            return Err(PeerError::InvalidInvite(
                "team link is too long".to_string(),
            ));
        }
        Ok(text)
    }

    pub fn open(&self, sealed: &str) -> Result<LinkInside> {
        let bad = || PeerError::Crypto("this link does not fit its note".to_string());
        if sealed.len() > MAX_LINK_SEALED {
            return Err(bad());
        }
        let raw = decode_b64url(sealed)?;
        let (nonce, body) = raw.split_at_checked(12).ok_or_else(bad)?;
        let cipher = ChaCha20Poly1305::new(&Key::from(self.derive(NOTE_INFO)?));
        let plain = cipher
            .decrypt(
                &Nonce::try_from(nonce).map_err(|_| bad())?,
                Payload {
                    msg: body,
                    aad: self.aad().as_bytes(),
                },
            )
            .map_err(|_| bad())?;
        Ok(serde_json::from_slice(&plain)?)
    }

    /// The address to send. `by` is the person who sends it, when that is not whoever keeps
    /// the log.
    pub fn url(&self, relay: &str, title: &str, by: Option<&str>) -> String {
        let slug = slug(title);
        let dash = if slug.is_empty() { "" } else { "-" };
        let mut url = format!(
            "{}/join/{slug}{dash}{}#{}",
            relay.trim_end_matches('/'),
            self.id,
            self.secret
        );
        if let Some(by) = by.map(str::trim).filter(|b| !b.is_empty()) {
            url.push('.');
            url.push_str(&encode_b64url(by.as_bytes()));
        }
        url
    }

    /// The name of the person who sent the link, when it is in there.
    pub fn sender(raw: &str) -> Option<String> {
        let (_, name) = raw.trim().split_once('#')?.1.split_once('.')?;
        let name = String::from_utf8(decode_b64url(name).ok()?).ok()?;
        let name: String = name
            .chars()
            .filter(|c| !c.is_control())
            .take(MAX_CARD_NAME_CHARS)
            .collect();
        Some(name.trim().to_string()).filter(|n| !n.is_empty())
    }

    /// Takes a link apart: the relay it points at, and the link. `None` for any other address.
    pub fn parse(raw: &str) -> Option<(String, Self)> {
        let url = Url::parse(raw.trim()).ok()?;
        if !matches!(url.scheme(), "https" | "http") || !url.username().is_empty() {
            return None;
        }
        let name = url.path().strip_prefix("/join/")?;
        let id = name.rsplit('-').next()?.to_string();
        let secret = url.fragment()?.split('.').next()?.to_string();
        let link = Self { id, secret };
        link.derive(TOKEN_INFO).ok()?;
        Some((url.origin().ascii_serialization(), link))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inside() -> LinkInside {
        LinkInside {
            card: "modesty://peer?v=1".to_string(),
            id: "prj_1".to_string(),
            title: "Garden club".to_string(),
            room: true,
            ask: false,
            people: vec![LinkFace {
                id: "m1_maya".to_string(),
                name: "Maya".to_string(),
            }],
            count: 2,
        }
    }

    #[test]
    fn a_link_carries_everything_that_opens_its_note() {
        let link = TeamLink::new();
        let sealed = link.seal(&inside()).unwrap();
        let url = link.url("https://relay.example.com/", "Garden club!", Some("Zoë"));
        let start = format!("https://relay.example.com/join/garden-club-{}#", link.id);
        assert!(url.starts_with(&start), "{url}");
        let (relay, read) = TeamLink::parse(&url).unwrap();
        assert_eq!(relay, "https://relay.example.com");
        assert_eq!(read, link);
        assert_eq!(read.open(&sealed).unwrap(), inside());
        assert_eq!(read.token().unwrap(), link.token().unwrap());

        let plain = link.url("https://relay.example.com", "花園", None);
        assert!(plain.contains(&format!("/join/{}#", link.id)), "{plain}");
        assert_eq!(TeamLink::parse(&plain).unwrap().1, link);
    }

    #[test]
    fn the_wrong_link_opens_nothing() {
        let link = TeamLink::new();
        let sealed = link.seal(&inside()).unwrap();
        let other = TeamLink::new();
        assert!(other.open(&sealed).is_err());
        // The right secret under another id is another link too.
        let moved = TeamLink {
            id: other.id,
            secret: link.secret.clone(),
        };
        assert!(moved.open(&sealed).is_err());
        assert_ne!(moved.token().unwrap(), link.token().unwrap());
        assert!(link.open("AAAA").is_err());
        assert!(!format!("{link:?}").contains(&link.secret));
    }

    #[test]
    fn only_team_links_are_taken_apart() {
        for no in [
            "https://relay.example.com/join/garden-abc",
            "https://relay.example.com/join/garden-abcdefghijkl#short",
            "https://relay.example.com/other/garden-abcdefghijkl#AAAAAAAAAAAAAAAAAAAAAA",
            "https://me@relay.example.com/join/a-abcdefghijkl#AAAAAAAAAAAAAAAAAAAAAA",
            "modesty://peer?v=1",
            "ftp://relay.example.com/join/a-abcdefghijkl#AAAAAAAAAAAAAAAAAAAAAA",
        ] {
            assert!(TeamLink::parse(no).is_none(), "{no}");
        }
    }
}
