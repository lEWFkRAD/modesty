//! What people are called, and what happens when somebody takes a new name.
//!
//! Everybody chooses their own name. Their Modesty tells it to everyone they are connected with,
//! inside a [`Ping`], which every version answers and older ones otherwise ignore. A version that
//! took the name repeats it in its answer; until it does, it is told again once a day. The ping
//! also says what the other side is called here, so somebody who missed a name gets it at once.
//! Whoever keeps the log of a team or project writes the new name into it for the people they
//! are not connected with.
//!
//! [`Ping`]: crate::MessageKind::Ping

use std::collections::HashSet;

use rusqlite::{params, Connection, OptionalExtension};

use super::doors::is_guest;
use super::projects::{append, new_id, MAX_HOURLY_CHANGES};
use super::{PeerContact, PeerStatus, PeerStore};
use crate::error::Result;
use crate::project::ProjectChange;

/// How long to wait for somebody's Modesty to repeat the name before it is told again.
pub const TELL_NAME_AGAIN_SECS: i64 = 86_400;

pub(super) const NAME_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS peer_names (
        peer_id    TEXT PRIMARY KEY,
        -- The owner's name as this person's Modesty repeated it.
        knows      TEXT,
        -- The owner's name as it was last sent to them, and when.
        told       TEXT,
        told_at    INTEGER NOT NULL DEFAULT 0,
        -- What this person was called before, and since when they are not.
        was        TEXT,
        renamed_at INTEGER NOT NULL DEFAULT 0
    );
";

/// Writes a new name into every log kept here. Returns the projects it was new in.
fn rename_in_logs(
    conn: &Connection,
    me: &str,
    member: &str,
    name: &str,
    now: i64,
) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT m.project_id, m.name, m.state = 'active'
         FROM project_members m JOIN projects p USING (project_id)
         WHERE p.host = ?1 AND p.state = 'active' AND m.member = ?2 AND m.name <> ?3
         ORDER BY m.rowid",
    )?;
    let found = stmt
        .query_map(params![me, member, name], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?
        .collect::<rusqlite::Result<Vec<(String, String, bool)>>>()?;
    let mut renamed = Vec::new();
    for (project_id, was, is_in) in found {
        if is_in {
            let what = ProjectChange::Named {
                member: member.to_string(),
                name: name.to_string(),
                was,
            };
            append(conn, &project_id, &new_id(), member, now, &what)?;
        } else {
            // Not in yet, or not any more: nothing for the others to read about.
            conn.execute(
                "UPDATE project_members SET name = ?3 WHERE project_id = ?1 AND member = ?2",
                params![project_id, member, name],
            )?;
        }
        renamed.push(project_id);
    }
    Ok(renamed)
}

impl PeerStore {
    /// The owner goes by this name now. Returns the projects kept here where it was new.
    pub fn take_own_name(&self, me: &str, name: &str, now: i64) -> Result<Vec<String>> {
        let tx = self.write_tx()?;
        let renamed = rename_in_logs(&tx, me, me, name, now)?;
        tx.commit()?;
        Ok(renamed)
    }

    /// Somebody the owner is connected with goes by this name now. `false` when it was not
    /// taken: guests have no name of their own here, and nobody fills the logs with new names.
    pub fn take_name_of(&self, me: &str, peer_id: &str, name: &str, now: i64) -> Result<bool> {
        let tx = self.write_tx()?;
        let before: Option<String> = tx
            .query_row(
                "SELECT display_name FROM peer_contacts WHERE peer_id = ?1 AND status = ?2",
                params![peer_id, PeerStatus::Active.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        let Some(before) = before else {
            return Ok(false);
        };
        let too_busy: bool = tx.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM project_events e JOIN projects p USING (project_id)
                 WHERE p.host = ?1 AND e.author = ?2 AND e.created_at > ?3
                 GROUP BY e.project_id HAVING COUNT(*) >= ?4)",
            params![me, peer_id, now - 3600, MAX_HOURLY_CHANGES],
            |r| r.get(0),
        )?;
        if too_busy || is_guest(&tx, peer_id)? {
            return Ok(false);
        }
        if before != name {
            tx.execute(
                "UPDATE peer_contacts SET display_name = ?2 WHERE peer_id = ?1",
                params![peer_id, name],
            )?;
            tx.execute(
                "INSERT INTO peer_names (peer_id, was, renamed_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT DO UPDATE SET was = excluded.was, renamed_at = excluded.renamed_at",
                params![peer_id, before, now],
            )?;
        }
        rename_in_logs(&tx, me, peer_id, name, now)?;
        // In the teams they keep themselves. An older version could not read it in their log.
        tx.execute(
            "UPDATE project_members SET name = ?2
             WHERE member = ?1 AND project_id IN (SELECT project_id FROM projects WHERE host = ?1)",
            params![peer_id, name],
        )?;
        tx.commit()?;
        Ok(true)
    }

    /// What somebody was called before their last new name, and since when they are not.
    pub fn was_called(&self, peer_id: &str) -> Result<Option<(String, i64)>> {
        Ok(self
            .conn
            .query_row(
                "SELECT was, renamed_at FROM peer_names WHERE peer_id = ?1 AND was IS NOT NULL",
                params![peer_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    /// The next person whose Modesty may not know the owner's name yet, and is not in `skip`.
    pub fn name_to_tell(
        &self,
        name: &str,
        skip: &HashSet<String>,
        now: i64,
    ) -> Result<Option<PeerContact>> {
        let mut stmt = self.conn.prepare(
            "SELECT c.peer_id FROM peer_contacts c LEFT JOIN peer_names n USING (peer_id)
             WHERE c.status = ?1 AND c.peer_id NOT IN (SELECT peer_id FROM peer_guests)
               AND n.knows IS NOT ?2 AND (n.told IS NOT ?2 OR n.told_at <= ?3)
             ORDER BY c.created_at, c.peer_id",
        )?;
        let due = stmt
            .query_map(
                params![
                    PeerStatus::Active.as_str(),
                    name,
                    now - TELL_NAME_AGAIN_SECS
                ],
                |r| r.get(0),
            )?
            .collect::<rusqlite::Result<Vec<String>>>()?;
        match due.into_iter().find(|id| !skip.contains(id)) {
            Some(id) => self.contact_in_teams(&id),
            None => Ok(None),
        }
    }

    /// The relay has the owner's name for this person.
    pub fn name_told(&self, peer_id: &str, name: &str, now: i64) -> Result<()> {
        self.conn.execute(
            "INSERT INTO peer_names (peer_id, told, told_at) VALUES (?1, ?2, ?3)
             ON CONFLICT DO UPDATE SET told = excluded.told, told_at = excluded.told_at",
            params![peer_id, name, now],
        )?;
        Ok(())
    }

    /// What this person's Modesty calls the owner. When that is not `name`, it is told next.
    pub fn owner_is_called(&self, peer_id: &str, called: &str, name: &str) -> Result<()> {
        if called == name {
            return self.name_known(peer_id, name);
        }
        self.conn.execute(
            "UPDATE peer_names SET told = NULL, knows = NULL WHERE peer_id = ?1",
            params![peer_id],
        )?;
        Ok(())
    }

    /// This person's Modesty repeated the owner's name.
    pub fn name_known(&self, peer_id: &str, name: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO peer_names (peer_id, knows) VALUES (?1, ?2)
             ON CONFLICT DO UPDATE SET knows = excluded.knows",
            params![peer_id, name],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::projects::insert_member;
    use super::super::TrustTier;
    use super::*;

    const DAY: i64 = TELL_NAME_AGAIN_SECS;

    fn knows(store: &PeerStore, id: &str, name: &str) {
        store
            .upsert_contact(&PeerContact {
                peer_id: id.to_string(),
                display_name: name.to_string(),
                relay_url: "https://relay.example.com".to_string(),
                id_pk: "ik".to_string(),
                enc_pk: "ek".to_string(),
                trust_tier: TrustTier::AskFirst,
                allowed_scope: None,
                status: PeerStatus::Active,
                max_auto_hops: 6,
                created_at: 1,
                last_seen_at: None,
            })
            .unwrap();
    }

    fn due(store: &PeerStore, name: &str, now: i64) -> Option<String> {
        store
            .name_to_tell(name, &HashSet::new(), now)
            .unwrap()
            .map(|c| c.peer_id)
    }

    #[test]
    fn a_name_is_told_until_it_is_repeated() {
        let store = PeerStore::open_in_memory().unwrap();
        assert_eq!(due(&store, "Jeff", 10), None);
        knows(&store, "m1_sam", "Sam");
        assert_eq!(due(&store, "Jeff", 10).as_deref(), Some("m1_sam"));
        let skip = HashSet::from(["m1_sam".to_string()]);
        assert!(store.name_to_tell("Jeff", &skip, 10).unwrap().is_none());

        // An older version never repeats it, so it is told once a day.
        store.name_told("m1_sam", "Jeff", 10).unwrap();
        assert_eq!(due(&store, "Jeff", 9 + DAY), None);
        assert_eq!(due(&store, "Jeff", 10 + DAY).as_deref(), Some("m1_sam"));
        // A newer name does not wait.
        assert_eq!(due(&store, "Jeffrey", 11).as_deref(), Some("m1_sam"));
        store.name_known("m1_sam", "Jeff").unwrap();
        assert_eq!(due(&store, "Jeff", 10 + 9 * DAY), None);
        assert_eq!(due(&store, "Jeffrey", 11).as_deref(), Some("m1_sam"));

        // Somebody who calls the owner something else does not wait for the next day.
        store.name_told("m1_sam", "Jeffrey", 11).unwrap();
        assert_eq!(due(&store, "Jeffrey", 12), None);
        store.owner_is_called("m1_sam", "Onyx", "Jeffrey").unwrap();
        assert_eq!(due(&store, "Jeffrey", 12).as_deref(), Some("m1_sam"));
        store
            .owner_is_called("m1_sam", "Jeffrey", "Jeffrey")
            .unwrap();
        assert_eq!(due(&store, "Jeffrey", 13), None);

        // Who was removed and comes back is somebody new.
        store.delete_contact("m1_sam").unwrap();
        knows(&store, "m1_sam", "Sam");
        assert_eq!(due(&store, "Jeff", 11).as_deref(), Some("m1_sam"));
        store.block_contact("m1_sam").unwrap();
        assert_eq!(due(&store, "Jeff", 11), None);
    }

    #[test]
    fn a_new_name_reaches_every_log_kept_here_once() {
        let store = PeerStore::open_in_memory().unwrap();
        knows(&store, "m1_sam", "Onyx");
        let new = |title: &str| {
            let project = store.create_project("m1_me", "Jo", title, true, 5).unwrap();
            project.project_id
        };
        let (house, club, trip) = (new("Our house"), new("Club"), new("Trip"));
        insert_member(&store.conn, &house, "m1_sam", "Onyx", "active", false).unwrap();
        insert_member(&store.conn, &club, "m1_sam", "Onyx", "invited", false).unwrap();
        let log = |id: &str| -> Vec<ProjectChange> {
            let talk = store.project_talk(id, 50).unwrap();
            talk.into_iter()
                .map(|e| e.what)
                .filter(|w| matches!(w, ProjectChange::Named { .. }))
                .collect()
        };
        let named = |member: &str, name: &str, was: &str| ProjectChange::Named {
            member: member.to_string(),
            name: name.to_string(),
            was: was.to_string(),
        };

        for _ in 0..2 {
            assert!(store.take_name_of("m1_me", "m1_sam", "Sam", 20).unwrap());
        }
        assert_eq!(log(&house), [named("m1_sam", "Sam", "Onyx")]);
        assert!(log(&club).is_empty() && log(&trip).is_empty());
        for id in [&house, &club] {
            let names = store.project_names(id).unwrap();
            assert!(names.contains(&("m1_sam".to_string(), "Sam".to_string())));
        }
        assert_eq!(
            store.get_contact("m1_sam").unwrap().unwrap().display_name,
            "Sam"
        );
        assert_eq!(
            store.was_called("m1_sam").unwrap(),
            Some(("Onyx".to_string(), 20))
        );
        // It is no news, and nothing to read.
        assert_eq!(store.project_unread(&house, "m1_me").unwrap(), 0);

        let mut own = store.take_own_name("m1_me", "Joanna", 30).unwrap();
        let mut all = vec![house.clone(), club, trip.clone()];
        own.sort();
        all.sort();
        assert_eq!(own, all);
        assert!(store
            .take_own_name("m1_me", "Joanna", 31)
            .unwrap()
            .is_empty());
        assert_eq!(log(&trip), [named("m1_me", "Joanna", "Jo")]);
    }

    #[test]
    fn strangers_and_guests_cannot_take_a_name() {
        let store = PeerStore::open_in_memory().unwrap();
        assert!(!store.take_name_of("m1_me", "m1_who", "Jeff", 20).unwrap());
        knows(&store, "m1_ben", "Ben");
        store
            .conn
            .execute("INSERT INTO peer_guests VALUES ('m1_ben')", [])
            .unwrap();
        assert!(!store.take_name_of("m1_me", "m1_ben", "Jeff", 20).unwrap());
        assert_eq!(due(&store, "Jo", 20), None);
        assert_eq!(
            store.get_contact("m1_ben").unwrap().unwrap().display_name,
            "Ben"
        );
    }
}
