//! How things are shown, kept between runs. Nothing from the archive.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Screens left out of the cards. New ones are shown.
    pub hidden: BTreeSet<String>,
}

fn path() -> Option<PathBuf> {
    let base = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir),
        None => PathBuf::from(std::env::var_os("HOME")?).join(".config"),
    };
    Some(base.join("wayrecall/app.json"))
}

impl Prefs {
    /// The defaults, if there are none or they cannot be read.
    pub fn load() -> Self {
        path()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let saved = (|| -> anyhow::Result<()> {
            let Some(path) = path() else { return Ok(()) };
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            let part = path.with_extension("part");
            fs::write(&part, serde_json::to_vec_pretty(self)?)?;
            Ok(fs::rename(part, path)?)
        })();
        if let Err(e) = saved {
            eprintln!("saving the preferences: {e:#}");
        }
    }

    pub fn shows(&self, screen: &str) -> bool {
        !self.hidden.contains(screen)
    }

    /// Whether the box may be cleared: one screen at least stays.
    pub fn may_hide(&self, screen: &str, all: &[String]) -> bool {
        all.iter().any(|s| s != screen && self.shows(s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_screen_stays() {
        let all = ["A".to_owned(), "B".to_owned()];
        let mut prefs = Prefs::default();
        assert!(prefs.may_hide("A", &all));
        prefs.hidden.insert("A".into());
        assert!(!prefs.shows("A") && !prefs.may_hide("B", &all));
        // One that is not there any more does not count.
        assert!(!prefs.may_hide("B", &all[1..]));
        assert!(serde_json::from_str::<Prefs>("{}").unwrap() == Prefs::default());
    }
}
