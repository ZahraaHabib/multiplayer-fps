//! Persistent client-side settings: the list of servers we have connected to.
//!
//! Stored as a tiny tab-separated file in the user's home directory so the
//! bonus connect screen can offer one-key reconnects. Deliberately dependency
//! free (no serde, no `dirs` crate) — a corrupt or missing file just yields an
//! empty history rather than an error the player has to care about.
//!
//! Format, one entry per line, newest first:
//!
//! ```text
//! addr \t username \t alias
//! ```

use std::fs;
use std::path::PathBuf;

/// Maximum servers we remember before dropping the least recently used.
const MAX_ENTRIES: usize = 9;
const FILE_NAME: &str = ".maze_wars_hosts";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostEntry {
    pub addr: String,
    pub name: String,
    /// Optional short label the player can type instead of the address.
    pub alias: String,
}

impl HostEntry {
    /// What to show in the connect screen list.
    pub fn label(&self) -> String {
        if self.alias.is_empty() {
            self.addr.clone()
        } else {
            format!("{} — {}", self.alias, self.addr)
        }
    }
}

#[derive(Default)]
pub struct HostHistory {
    /// Most recently used first.
    pub entries: Vec<HostEntry>,
}

impl HostHistory {
    pub fn load() -> HostHistory {
        let Some(path) = history_path() else {
            return HostHistory::default();
        };
        let Ok(text) = fs::read_to_string(path) else {
            return HostHistory::default();
        };
        HostHistory {
            entries: parse(&text),
        }
    }

    /// Record a successful connection, moving it to the front of the list and
    /// preserving any alias the player had already given it.
    pub fn remember(&mut self, addr: &str, name: &str) {
        let alias = self
            .entries
            .iter()
            .find(|e| e.addr == addr)
            .map(|e| e.alias.clone())
            .unwrap_or_default();
        self.entries.retain(|e| e.addr != addr);
        self.entries.insert(
            0,
            HostEntry {
                addr: addr.to_string(),
                name: name.to_string(),
                alias,
            },
        );
        self.entries.truncate(MAX_ENTRIES);
        self.save();
    }

    pub fn set_alias(&mut self, index: usize, alias: &str) {
        if let Some(entry) = self.entries.get_mut(index) {
            entry.alias = sanitize(alias);
            self.save();
        }
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.entries.len() {
            self.entries.remove(index);
            self.save();
        }
    }

    /// Resolve what the player typed: an alias, a 1-based list number, or a
    /// plain address that we pass straight through.
    pub fn resolve(&self, input: &str) -> Option<String> {
        let key = input.trim();
        if key.is_empty() {
            return None;
        }
        if let Some(e) = self.entries.iter().find(|e| !e.alias.is_empty() && e.alias == key) {
            return Some(e.addr.clone());
        }
        if let Ok(n) = key.parse::<usize>() {
            if n >= 1 && n <= self.entries.len() {
                return Some(self.entries[n - 1].addr.clone());
            }
        }
        None
    }

    fn save(&self) {
        let Some(path) = history_path() else { return };
        let mut out = String::new();
        for e in &self.entries {
            out.push_str(&format!("{}\t{}\t{}\n", e.addr, e.name, e.alias));
        }
        // Best effort: a read-only home directory must not break the game.
        let _ = fs::write(path, out);
    }
}

fn history_path() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)?;
    Some(home.join(FILE_NAME))
}

/// Strip control characters and cap the length of any player-supplied field —
/// the same defensive treatment the server gives names.
fn sanitize(value: &str) -> String {
    value
        .trim()
        .chars()
        .filter(|c| !c.is_control() && *c != '\t')
        .take(24)
        .collect()
}

fn parse(text: &str) -> Vec<HostEntry> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let addr = sanitize(parts.next()?);
            if addr.is_empty() {
                return None;
            }
            Some(HostEntry {
                addr,
                name: sanitize(parts.next().unwrap_or("")),
                alias: sanitize(parts.next().unwrap_or("")),
            })
        })
        .take(MAX_ENTRIES)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history(entries: &[(&str, &str, &str)]) -> HostHistory {
        HostHistory {
            entries: entries
                .iter()
                .map(|(addr, name, alias)| HostEntry {
                    addr: addr.to_string(),
                    name: name.to_string(),
                    alias: alias.to_string(),
                })
                .collect(),
        }
    }

    #[test]
    fn parse_skips_junk_and_keeps_fields() {
        let parsed = parse("10.0.0.1:34254\talice\thome\n\nbroken\n");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].alias, "home");
        assert_eq!(parsed[1].addr, "broken");
        assert_eq!(parsed[1].name, "");
    }

    #[test]
    fn resolve_accepts_alias_and_list_number() {
        let h = history(&[("10.0.0.1:34254", "alice", "home"), ("10.0.0.2:34254", "bob", "")]);
        assert_eq!(h.resolve("home").as_deref(), Some("10.0.0.1:34254"));
        assert_eq!(h.resolve("2").as_deref(), Some("10.0.0.2:34254"));
        assert_eq!(h.resolve("3"), None);
        assert_eq!(h.resolve("192.168.0.5"), None, "plain addresses pass through");
    }
}
