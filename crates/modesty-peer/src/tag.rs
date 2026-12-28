//! Tags in the chat of a team or project: "@Sam", "@Modesty", "@Sam's Modesty", "@everyone".
//!
//! They are read from the words themselves and not sent along. So a tag works when it was typed
//! by hand, by a guest in a browser, or by somebody whose version does not know tags. The page
//! for guests reads them the same way (`tagsIn` in `modesty-relay/web/log.js`), and both are
//! tested with the cases in `tests/tags.json`.

use serde::Serialize;

use crate::store::ProjectMember;

/// Most tags read from one message. A team has at most 30 people.
const MAX_TAGS: usize = 35;

/// Somebody who is spoken to in a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Tag {
    /// As it stands in the message, with the "@".
    pub text: String,
    /// `None` for everyone.
    pub who: Option<String>,
    /// The Modesty of that person, not the person.
    pub modesty: bool,
}

impl Tag {
    /// Whether this person should hear about it.
    pub fn is_for(&self, id: &str) -> bool {
        !self.modesty && self.who.as_deref().is_none_or(|who| who == id)
    }

    /// Whether the Modesty of this person was spoken to.
    pub fn asks_modesty_of(&self, id: &str) -> bool {
        self.modesty && self.who.as_deref() == Some(id)
    }
}

/// Somebody the owner can pick from the list that opens behind an "@".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Choice {
    /// What is written into the message, with the "@".
    pub text: String,
    /// The whole name, for the list.
    pub name: String,
    pub kind: ChoiceKind,
    /// `None` for everyone.
    pub who: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChoiceKind {
    /// The Modesty of the one who writes.
    Mine,
    Person,
    Guest,
    /// The Modesty of somebody else.
    Modesty,
    Everyone,
}

/// What can stand behind an "@", in small letters, and who is meant.
struct Label {
    letters: Vec<char>,
    who: Option<String>,
    modesty: bool,
}

/// A curly apostrophe is what a phone types.
fn plain(c: char) -> char {
    match c {
        '\u{2018}' | '\u{2019}' | '\u{02BC}' | '`' => '\'',
        c if c.is_whitespace() => ' ',
        c => c.to_lowercase().next().unwrap_or(c),
    }
}

fn small(text: &str) -> String {
    text.chars().map(plain).collect()
}

/// People with a name that can be told from "Modesty", each with their whole name and, when
/// nobody else has it, their first name.
fn names(people: &[ProjectMember]) -> Vec<(&ProjectMember, String, Option<String>)> {
    let first = |p: &ProjectMember| {
        let word = p.name.split_whitespace().next().unwrap_or_default();
        word.to_string()
    };
    let here = || people.iter().filter(|p| p.joined);
    here()
        .map(|p| {
            let full = p.name.split_whitespace().collect::<Vec<_>>().join(" ");
            let short = first(p);
            let is_own = here()
                .filter(|other| small(&first(other)) == small(&short))
                .count()
                == 1;
            let short = (is_own && short != full && small(&short) != "modesty").then_some(short);
            (p, full, short)
        })
        .filter(|(_, full, _)| !full.is_empty() && small(full) != "modesty")
        .collect()
}

/// A guest has no Modesty and can not speak to one.
fn may_ask(author: &str, people: &[ProjectMember]) -> bool {
    people
        .iter()
        .any(|p| p.id == author && p.joined && !p.guest)
}

fn labels(author: &str, people: &[ProjectMember]) -> Vec<Label> {
    let mut out = Vec::new();
    let mut add = |text: &str, who: Option<&str>, modesty: bool| {
        out.push(Label {
            letters: text.chars().map(plain).collect(),
            who: who.map(str::to_string),
            modesty,
        });
    };
    let asks = may_ask(author, people);
    for (p, full, short) in names(people) {
        for name in std::iter::once(full).chain(short) {
            add(&name, Some(&p.id), false);
            if asks && !p.guest {
                add(&format!("{name}'s modesty"), Some(&p.id), true);
            }
        }
    }
    if asks {
        add("modesty", Some(author), true);
    }
    add("everyone", None, false);
    add("everybody", None, false);
    // The longest first: "@Sam Lee" is not "@Sam".
    out.sort_by_key(|l| std::cmp::Reverse(l.letters.len()));
    out
}

/// How many bytes of `text` this label takes, when it stands there as whole words.
fn length_of(text: &str, letters: &[char]) -> Option<usize> {
    let mut rest = text.char_indices();
    for wanted in letters {
        if plain(rest.next()?.1) != *wanted {
            return None;
        }
    }
    match rest.next() {
        Some((_, next)) if next.is_alphanumeric() || next == '_' => None,
        Some((at, _)) => Some(at),
        None => Some(text.len()),
    }
}

/// Who is spoken to in a message of `author`, in the order they stand there. `people` is
/// everybody in the project. Two people with the same name are both meant.
pub fn tags(text: &str, author: &str, people: &[ProjectMember]) -> Vec<Tag> {
    if !text.contains('@') {
        return Vec::new();
    }
    let labels = labels(author, people);
    let mut out: Vec<Tag> = Vec::new();
    let mut before = None;
    for (at, c) in text.char_indices() {
        // Not in the middle of a word: that is an address, as in a mail or a link.
        let starts = before.is_none_or(|b: char| {
            b.is_whitespace() || "([{\"'\u{201C}\u{201E}\u{2018},:;!?".contains(b)
        });
        before = Some(c);
        if c != '@' || !starts {
            continue;
        }
        let rest = &text[at + 1..];
        let Some((length, found)) = labels
            .iter()
            .find_map(|l| length_of(rest, &l.letters).map(|n| (n, &l.letters)))
        else {
            continue;
        };
        for label in labels.iter().filter(|l| l.letters == *found) {
            let words = &text[at..at + 1 + length];
            let is_new = !out.iter().any(|t| {
                t.who == label.who
                    && t.modesty == label.modesty
                    && t.text.to_lowercase() == words.to_lowercase()
            });
            if is_new && out.len() < MAX_TAGS {
                out.push(Tag {
                    text: words.to_string(),
                    who: label.who.clone(),
                    modesty: label.modesty,
                });
            }
        }
    }
    out
}

/// The list that opens behind an "@": the owner's Modesty, the people, everyone, and the
/// Modestys of the others.
pub fn choices(author: &str, people: &[ProjectMember]) -> Vec<Choice> {
    let asks = may_ask(author, people);
    let mut out: Vec<Choice> = Vec::new();
    if asks {
        out.push(Choice {
            text: "@Modesty".to_string(),
            name: "Modesty".to_string(),
            kind: ChoiceKind::Mine,
            who: Some(author.to_string()),
        });
    }
    let mut others = Vec::new();
    for (p, full, short) in names(people).into_iter().filter(|(p, ..)| p.id != author) {
        let short = short.unwrap_or_else(|| full.clone());
        if asks && !p.guest {
            others.push(Choice {
                text: format!("@{short}'s Modesty"),
                name: format!("{short}'s Modesty"),
                kind: ChoiceKind::Modesty,
                who: Some(p.id.clone()),
            });
        }
        out.push(Choice {
            text: format!("@{short}"),
            name: full,
            kind: if p.guest {
                ChoiceKind::Guest
            } else {
                ChoiceKind::Person
            },
            who: Some(p.id.clone()),
        });
    }
    if out.iter().filter(|c| c.kind != ChoiceKind::Mine).count() > 1 {
        out.push(Choice {
            text: "@Everyone".to_string(),
            name: "Everyone".to_string(),
            kind: ChoiceKind::Everyone,
            who: None,
        });
    }
    out.extend(others);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cases() -> (serde_json::Value, Vec<ProjectMember>) {
        let all: serde_json::Value =
            serde_json::from_str(include_str!("../tests/tags.json")).unwrap();
        let people = all["people"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| ProjectMember {
                id: p["id"].as_str().unwrap().to_string(),
                name: p["name"].as_str().unwrap().to_string(),
                joined: p["here"] != false,
                guest: p["guest"] == true,
            })
            .collect();
        (all, people)
    }

    #[test]
    fn what_the_list_writes_is_read_as_the_same_person() {
        let (all, people) = cases();
        for by in ["jo", "ben"] {
            let list = choices(by, &people);
            for c in &list {
                let found = tags(&format!("Hi {}, look", c.text), by, &people);
                let is_modesty = matches!(c.kind, ChoiceKind::Mine | ChoiceKind::Modesty);
                assert_eq!(found.len(), 1, "{c:?}");
                assert_eq!((&found[0].who, found[0].modesty), (&c.who, is_modesty));
            }
            let texts: Vec<&str> = list.iter().map(|c| c.text.as_str()).collect();
            assert_eq!(serde_json::to_value(&texts).unwrap(), all["choices"][by]);
        }
        assert!(
            choices("jo", &people[..1]).len() == 1,
            "nobody else is here"
        );
    }

    /// The page for guests runs the same cases (`desktop/tests/join-page.test.mjs`).
    #[test]
    fn tags_are_read_from_the_words() {
        let (all, people) = cases();
        for case in all["cases"].as_array().unwrap() {
            let text = case["text"].as_str().unwrap();
            let by = case["by"].as_str().unwrap_or("jo");
            let found = serde_json::to_value(tags(text, by, &people)).unwrap();
            assert_eq!(found, case["tags"], "{by}: {text}");
        }
    }

    #[test]
    fn who_hears_about_a_tag() {
        let tag = |who: Option<&str>, modesty| Tag {
            text: String::new(),
            who: who.map(str::to_string),
            modesty,
        };
        assert!(tag(Some("sam"), false).is_for("sam"));
        assert!(!tag(Some("sam"), false).is_for("jo"));
        assert!(tag(None, false).is_for("jo"), "everyone");
        assert!(
            !tag(Some("sam"), true).is_for("sam"),
            "that is their Modesty"
        );
        assert!(tag(Some("sam"), true).asks_modesty_of("sam"));
        assert!(
            !tag(None, false).asks_modesty_of("sam"),
            "everyone is people"
        );
    }
}
