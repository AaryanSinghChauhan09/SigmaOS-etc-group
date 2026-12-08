#![forbid(unsafe_code)]
// SPDX-License-Identifier: GPL-3.0-or-later
//! SigmaOS-etc-group: /etc/group management (groupadd/groupmod/gpasswd).
//!
//! Parsing via [`etc_passwd::accounts`]; writes follow the shadow-suite
//! convention — `<file>.lock` spinlock + temp-file rename preserving
//! permission bits.

pub use etc_passwd::accounts::{
    parse_group, parse_gshadow, valid_username, AccountError, GroupEntry, GshadowEntry,
};

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// POSIX group name validation (same rules as usernames).
pub fn valid_group_name(name: &str) -> bool {
    valid_username(name)
}

/// First free GID at or above `base` (groupadd picks max+1; we scan the
/// file so deleted high GIDs don't get reused accidentally).
pub fn next_gid(groups: &[GroupEntry], base: u32) -> u32 {
    let max = groups.iter().map(|g| g.gid).max().unwrap_or(0);
    max.max(base - 1) + 1
}

/// Locked, atomic read-modify-write for a colon-separated group file.
pub struct GroupStore {
    path: PathBuf,
}

impl GroupStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// Default /etc/group (env-overridable).
    pub fn system() -> Self {
        let path = std::env::var("SIGMAOS_GROUP").unwrap_or_else(|_| "/etc/group".into());
        Self::new(path)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn load(&self) -> Result<Vec<GroupEntry>, String> {
        let text =
            fs::read_to_string(&self.path).map_err(|e| format!("{}: {e}", self.path.display()))?;
        parse_group(&text).map_err(|e| e.to_string())
    }

    fn lock_path(&self) -> PathBuf {
        let mut p = self.path.clone().into_os_string();
        p.push(".lock");
        PathBuf::from(p)
    }

    fn update<F>(&self, f: F) -> Result<(), String>
    where
        F: FnOnce(&mut Vec<GroupEntry>) -> Result<(), String>,
    {
        let lock = self.lock_path();
        let mut tries = 0;
        loop {
            match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&lock)
            {
                Ok(_) => break,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && tries < 100 => {
                    tries += 1;
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Err(e) => return Err(format!("cannot create {}: {e}", lock.display())),
            }
        }
        let result = (|| -> Result<(), String> {
            let mut entries = self.load()?;
            f(&mut entries)?;
            let mut text = String::new();
            for e in &entries {
                text.push_str(&e.to_line());
                text.push('\n');
            }
            let tmp = self.path.with_extension("group.tmp");
            fs::write(&tmp, text).map_err(|e| format!("write {}: {e}", tmp.display()))?;
            #[cfg(unix)]
            if let Ok(meta) = fs::metadata(&self.path) {
                let _ = fs::set_permissions(&tmp, meta.permissions());
            }
            fs::rename(&tmp, &self.path).map_err(|e| format!("rename: {e}"))?;
            Ok(())
        })();
        let _ = fs::remove_file(&lock);
        result
    }

    /// Add a group (groupadd). `gid` of 0 means auto-assign.
    /// Returns the assigned GID.
    pub fn add(&self, name: &str, gid: u32, members: &[String]) -> Result<u32, String> {
        if !valid_group_name(name) {
            return Err(format!("invalid group name {name:?}"));
        }
        for m in members {
            if !valid_username(m) {
                return Err(format!("invalid member name {m:?}"));
            }
        }
        let mut assigned = 0u32;
        self.update(|entries| {
            if entries.iter().any(|g| g.name == name) {
                return Err(format!("group {name:?} already exists"));
            }
            let gid = if gid == 0 {
                // Regular groups start at 1000 (SYS_GID_MIN convention).
                next_gid(entries, 1000)
            } else {
                if entries.iter().any(|g| g.gid == gid) {
                    return Err(format!("gid {gid} already in use"));
                }
                gid
            };
            assigned = gid;
            entries.push(GroupEntry {
                name: name.to_string(),
                password: "x".to_string(), // gshadow holds the real hash
                gid,
                members: members.to_vec(),
            });
            Ok(())
        })?;
        Ok(assigned)
    }

    /// Remove a group (groupdel). Fails when it is a user's primary
    /// group? We can't check /etc/passwd here — caller's responsibility;
    /// document that `groupdel` semantics apply upstream.
    pub fn remove(&self, name: &str) -> Result<(), String> {
        self.update(|entries| {
            let before = entries.len();
            entries.retain(|g| g.name != name);
            if entries.len() == before {
                return Err(format!("group {name:?} not found"));
            }
            Ok(())
        })
    }

    /// Add a member (gpasswd -a). Idempotent.
    pub fn add_member(&self, group: &str, user: &str) -> Result<(), String> {
        if !valid_username(user) {
            return Err(format!("invalid user name {user:?}"));
        }
        self.update(|entries| {
            let g = entries
                .iter_mut()
                .find(|g| g.name == group)
                .ok_or_else(|| format!("group {group:?} not found"))?;
            if !g.members.iter().any(|m| m == user) {
                g.members.push(user.to_string());
            }
            Ok(())
        })
    }

    /// Remove a member (gpasswd -d).
    pub fn remove_member(&self, group: &str, user: &str) -> Result<(), String> {
        self.update(|entries| {
            let g = entries
                .iter_mut()
                .find(|g| g.name == group)
                .ok_or_else(|| format!("group {group:?} not found"))?;
            let before = g.members.len();
            g.members.retain(|m| m != user);
            if g.members.len() == before {
                return Err(format!("{user} is not a member of {group}"));
            }
            Ok(())
        })
    }

    /// Change GID (groupmod -g). Caller must ensure no passwd entries
    /// reference the old gid (checked via etc-passwd upstream).
    pub fn set_gid(&self, group: &str, gid: u32) -> Result<(), String> {
        self.update(|entries| {
            if entries.iter().any(|g| g.gid == gid && g.name != group) {
                return Err(format!("gid {gid} already in use"));
            }
            let g = entries
                .iter_mut()
                .find(|g| g.name == group)
                .ok_or_else(|| format!("group {group:?} not found"))?;
            g.gid = gid;
            Ok(())
        })
    }

    /// Rename a group (groupmod -n).
    pub fn rename(&self, old: &str, new: &str) -> Result<(), String> {
        if !valid_group_name(new) {
            return Err(format!("invalid group name {new:?}"));
        }
        self.update(|entries| {
            if entries.iter().any(|g| g.name == new) {
                return Err(format!("group {new:?} already exists"));
            }
            let g = entries
                .iter_mut()
                .find(|g| g.name == old)
                .ok_or_else(|| format!("group {old:?} not found"))?;
            g.name = new.to_string();
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "root:x:0:\ndaemon:x:1:\nusers:x:100:alice,bob\n\
                          plugdev:x:46:\n";

    fn store() -> (PathBuf, GroupStore) {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let seq = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("seg-{}-{}", std::process::id(), seq));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("group");
        fs::write(&path, SAMPLE).unwrap();
        (dir, GroupStore::new(path))
    }

    #[test]
    fn next_gid_starts_at_1000() {
        let groups = parse_group(SAMPLE).unwrap();
        assert_eq!(next_gid(&groups, 1000), 1000);
        let mut g2 = groups.clone();
        g2.push(GroupEntry {
            name: "x".into(),
            password: "x".into(),
            gid: 1500,
            members: vec![],
        });
        assert_eq!(next_gid(&g2, 1000), 1501);
    }

    #[test]
    fn add_auto_gid_and_members() {
        let (dir, s) = store();
        let gid = s.add("developers", 0, &["alice".to_string()]).unwrap();
        assert_eq!(gid, 1000);
        let groups = s.load().unwrap();
        let g = groups.iter().find(|g| g.name == "developers").unwrap();
        assert_eq!(g.gid, 1000);
        assert_eq!(g.members, vec!["alice"]);
        assert_eq!(g.password, "x");
        // Duplicate name rejected.
        assert!(s.add("developers", 0, &[]).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn member_ops() {
        let (dir, s) = store();
        s.add_member("users", "carol").unwrap();
        s.add_member("users", "carol").unwrap(); // idempotent
        let g = s
            .load()
            .unwrap()
            .into_iter()
            .find(|g| g.name == "users")
            .unwrap();
        assert_eq!(g.members, vec!["alice", "bob", "carol"]);
        s.remove_member("users", "alice").unwrap();
        assert!(s.remove_member("users", "alice").is_err());
        assert!(s.add_member("nosuch", "x").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn gid_and_rename() {
        let (dir, s) = store();
        s.set_gid("plugdev", 500).unwrap();
        // gid 0 belongs to root -> rejected.
        assert!(s.set_gid("plugdev", 0).is_err());
        s.rename("plugdev", "plugdev2").unwrap();
        let names: Vec<String> = s.load().unwrap().into_iter().map(|g| g.name).collect();
        assert!(names.contains(&"plugdev2".to_string()));
        assert!(!names.contains(&"plugdev".to_string()));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_group() {
        let (dir, s) = store();
        s.remove("daemon").unwrap();
        assert!(s.load().unwrap().iter().all(|g| g.name != "daemon"));
        assert!(s.remove("daemon").is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_bad_names() {
        let (dir, s) = store();
        assert!(s.add("bad name!", 0, &[]).is_err());
        assert!(s.add("ok", 0, &["bad user!".to_string()]).is_err());
        let _ = fs::remove_dir_all(&dir);
    }
}
