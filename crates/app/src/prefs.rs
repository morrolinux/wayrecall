//! How things are shown, kept between runs. Nothing from the archive.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Prefs {
    /// Screens left out of the cards. New ones are shown.
    pub hidden: BTreeSet<String>,
    /// The monitor on each connector, as last seen on this PC: unplugged,
    /// it keeps its name.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub monitors: BTreeMap<String, String>,
    /// Screens called by their monitor instead of their connector; unset,
    /// wherever monitors are known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monitor_names: Option<bool>,
    /// Hours a day at the PC, for the estimate of the space used.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hours: Option<f32>,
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

    /// Whether screens are called by their monitor.
    pub fn by_monitor(&self) -> bool {
        self.monitor_names.unwrap_or(!self.monitors.is_empty())
    }

    /// What a screen is called here. Two monitors alike are told apart by
    /// their connectors.
    pub fn label(&self, screen: &str) -> String {
        match self.monitors.get(screen).filter(|_| self.by_monitor()) {
            Some(monitor) if self.monitors.values().filter(|m| *m == monitor).count() > 1 => {
                format!("{monitor} ({screen})")
            }
            Some(monitor) => monitor.clone(),
            None => screen.to_owned(),
        }
    }

    /// Learns the monitors connected now. Whether anything changed.
    pub fn learn(&mut self, monitors: &[(String, String)]) -> bool {
        let before = self.monitors.clone();
        self.monitors.extend(monitors.iter().cloned());
        self.monitors != before
    }

    pub fn hours(&self) -> f32 {
        self.hours.unwrap_or(8.0)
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

    #[test]
    fn monitors_name_screens() {
        let mut prefs = Prefs::default();
        assert_eq!(prefs.label("DP-1"), "DP-1");
        assert!(!prefs.by_monitor());
        let seen = [
            ("DP-1".to_owned(), "Dell U2720Q".to_owned()),
            ("DP-2".to_owned(), "Dell U2720Q".to_owned()),
            ("HDMI-A-1".to_owned(), "LG 27GL850".to_owned()),
        ];
        assert!(prefs.learn(&seen));
        assert!(prefs.by_monitor());
        assert_eq!(prefs.label("DP-2"), "Dell U2720Q (DP-2)");
        assert_eq!(prefs.label("HDMI-A-1"), "LG 27GL850");
        assert_eq!(prefs.label("eDP-1"), "eDP-1");
        prefs.monitor_names = Some(false);
        assert_eq!(prefs.label("HDMI-A-1"), "HDMI-A-1");
    }
}
