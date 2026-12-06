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
    /// Held with the wheel over the time of a scene, to see more or less
    /// of it around the pointer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_zoom: Option<Modifier>,
    /// Held with the wheel over the time of a scene, to go earlier or later.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_pan: Option<Modifier>,
    /// Held with the wheel over the time of a scene, to move the moment
    /// shown a little, as a jog wheel.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_jog: Option<Modifier>,
}

/// What the wheel does over the time of a scene, by the key held: each key
/// one thing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WheelKeys {
    pub zoom: Modifier,
    pub pan: Modifier,
    pub jog: Modifier,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WheelDoes {
    Zoom,
    Pan,
    Jog,
}

impl WheelKeys {
    pub fn get(&self, does: WheelDoes) -> Modifier {
        match does {
            WheelDoes::Zoom => self.zoom,
            WheelDoes::Pan => self.pan,
            WheelDoes::Jog => self.jog,
        }
    }

    fn slot(&mut self, does: WheelDoes) -> &mut Modifier {
        match does {
            WheelDoes::Zoom => &mut self.zoom,
            WheelDoes::Pan => &mut self.pan,
            WheelDoes::Jog => &mut self.jog,
        }
    }

    /// `does` with `key`; what had it gets the key `does` had.
    pub fn set(&mut self, does: WheelDoes, key: Modifier) {
        let old = self.get(does);
        for other in [WheelDoes::Zoom, WheelDoes::Pan, WheelDoes::Jog] {
            if other != does && self.get(other) == key {
                *self.slot(other) = old;
            }
        }
        *self.slot(does) = key;
    }
}

/// A key held with the wheel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Modifier {
    #[default]
    Alt,
    Ctrl,
    Shift,
}

impl Modifier {
    pub const ALL: [Modifier; 3] = [Modifier::Alt, Modifier::Ctrl, Modifier::Shift];

    pub fn name(self) -> &'static str {
        match self {
            Modifier::Alt => "Alt",
            Modifier::Ctrl => "Ctrl",
            Modifier::Shift => "Shift",
        }
    }

    /// Whether it is held, and no other of them.
    pub fn held(self, m: &eframe::egui::Modifiers) -> bool {
        let ctrl = m.ctrl || m.command;
        match self {
            Modifier::Alt => m.alt && !ctrl && !m.shift,
            Modifier::Ctrl => ctrl && !m.alt && !m.shift,
            Modifier::Shift => m.shift && !ctrl && !m.alt,
        }
    }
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

    /// As chosen, Alt to zoom, Shift to slide and Ctrl to jog otherwise;
    /// never one key for two things.
    pub fn wheel_keys(&self) -> WheelKeys {
        let mut taken = Vec::new();
        let mut pick = |chosen: Option<Modifier>, default: Modifier| {
            let key = chosen
                .filter(|k| !taken.contains(k))
                .or(Some(default).filter(|k| !taken.contains(k)))
                .or_else(|| Modifier::ALL.into_iter().find(|k| !taken.contains(k)))
                .unwrap_or(default);
            taken.push(key);
            key
        };
        WheelKeys {
            zoom: pick(self.time_zoom, Modifier::Alt),
            pan: pick(self.time_pan, Modifier::Shift),
            jog: pick(self.time_jog, Modifier::Ctrl),
        }
    }

    pub fn set_wheel_keys(&mut self, keys: WheelKeys) {
        self.time_zoom = Some(keys.zoom);
        self.time_pan = Some(keys.pan);
        self.time_jog = Some(keys.jog);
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
    fn one_key_one_thing() {
        let mut prefs = Prefs::default();
        let keys = prefs.wheel_keys();
        assert_eq!(
            (keys.zoom, keys.pan, keys.jog),
            (Modifier::Alt, Modifier::Shift, Modifier::Ctrl)
        );
        // Saved before jogging was there: zoom on Ctrl, pan on Alt.
        prefs.time_zoom = Some(Modifier::Ctrl);
        prefs.time_pan = Some(Modifier::Alt);
        let mut keys = prefs.wheel_keys();
        assert_eq!(keys.jog, Modifier::Shift);
        keys.set(WheelDoes::Jog, Modifier::Ctrl);
        assert_eq!(
            (keys.zoom, keys.pan, keys.jog),
            (Modifier::Shift, Modifier::Alt, Modifier::Ctrl)
        );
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
