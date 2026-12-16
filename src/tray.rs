//! The icon in the tray, with a menu to pause recording and to forget the
//! last minutes: a StatusNotifierItem and its com.canonical.dbusmenu, on the
//! session bus. Where the desktop shows no tray (GNOME without an extension)
//! nothing changes; `pause` and `forget` do the same from a terminal.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use wayrecall_core::control::{Paths, Pause, State, Status};
use wayrecall_core::store::Store;
use zbus::object_server::SignalEmitter;
use zbus::wire::{OwnedObjectPath, OwnedVariant, Structure, Type, Variant};
use zbus::{connection, fdo, interface, Connection};

use crate::control::{forgotten, stamp, Wake};

/// Width, height and ARGB bytes: none, the icon is named.
type Pixmaps = Vec<(i32, i32, Vec<u8>)>;

const ITEM_PATH: &str = "/StatusNotifierItem";
const MENU_PATH: &str = "/MenuBar";
const WATCHER: &str = "org.kde.StatusNotifierWatcher";
/// How often the tray is looked for: a bar may start, or start again.
const LOOK_FOR_TRAY: Duration = Duration::from_secs(5);
/// Forgetting waits for the recorder, which may be capturing.
const FORGET_TIME: Duration = Duration::from_secs(30);

/// What the menu shows.
#[derive(Clone, Debug, PartialEq)]
struct Shown {
    /// None until the recorder says.
    status: Option<Status>,
    pause: Vec<u32>,
    forget: Vec<u32>,
    /// Of the menu's layout: a host asks again when it changes.
    revision: u32,
}

/// What a click asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ask {
    /// Minutes, or until resumed.
    Pause(Option<u32>),
    Resume,
    Forget(u32),
    Open,
}

// Ids of the menu's entries.
const STATE: i32 = 1;
const PAUSE: i32 = 2;
const RESUME: i32 = 3;
const FORGET: i32 = 4;
const OPEN: i32 = 5;
const LINE_1: i32 = 6;
const LINE_2: i32 = 7;
/// Then one for each choice of minutes.
const PAUSE_FOR: i32 = 100;
const PAUSE_UNTIL_RESUMED: i32 = 199;
const FORGET_LAST: i32 = 200;

/// The recorder's side: says how it is, and the tray runs on its own.
pub struct Tray {
    status: tokio::sync::watch::Sender<Option<Status>>,
}

impl Tray {
    /// A failure is said once: it is no reason to stop recording.
    pub fn start(paths: Paths, store: Store, wake: mpsc::Sender<Wake>) -> Self {
        let (status, seen) = tokio::sync::watch::channel(None);
        std::thread::spawn(move || {
            let served = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .context("starting the tray")
                .and_then(|runtime| runtime.block_on(serve(paths, store, wake, seen)));
            if let Err(e) = served {
                eprintln!("no icon in the tray: {e:#}");
            }
        });
        Self { status }
    }

    pub fn show(&self, status: Status) {
        self.status.send_if_modified(|shown| {
            let changed = *shown != Some(status);
            *shown = Some(status);
            changed
        });
    }
}

async fn serve(
    paths: Paths,
    store: Store,
    wake: mpsc::Sender<Wake>,
    mut seen: tokio::sync::watch::Receiver<Option<Status>>,
) -> Result<()> {
    let settings = store.settings()?;
    let shown = Arc::new(Mutex::new(Shown {
        status: None,
        pause: settings.pause_minutes,
        forget: settings.forget_minutes,
        revision: 1,
    }));
    let (asks, mut asked) = tokio::sync::mpsc::unbounded_channel();
    let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
    let bus = connection::Builder::session()
        .name(name.as_str())
        .serve_at(
            ITEM_PATH,
            Item {
                shown: shown.clone(),
            },
        )
        .serve_at(
            MENU_PATH,
            Menu {
                shown: shown.clone(),
                store,
                asks,
            },
        )
        .build()
        .await
        .context("on the session bus")?;

    // What the recorder says goes to the icon and the menu.
    let on_status = {
        let (bus, shown) = (bus.clone(), shown.clone());
        tokio::spawn(async move {
            while seen.changed().await.is_ok() {
                let status = *seen.borrow_and_update();
                let revision = {
                    let mut shown = shown.lock().unwrap_or_else(|e| e.into_inner());
                    shown.status = status;
                    shown.revision += 1;
                    shown.revision
                };
                let _ = changed(&bus, revision).await;
            }
        })
    };

    // Clicks.
    let on_click = tokio::spawn(async move {
        while let Some(ask) = asked.recv().await {
            let (paths, wake) = (paths.clone(), wake.clone());
            // Files and waiting: not on the bus's thread.
            tokio::task::spawn_blocking(move || {
                if let Err(e) = act(ask, &paths, &wake) {
                    eprintln!("tray: {e:#}");
                    crate::service::notify_text(&format!("Wayrecall: {e:#}"));
                }
            });
        }
    });

    // A tray may come, go and come again.
    let dbus = fdo::DBusProxy::new(&bus).await?;
    let mut registered_with = None;
    let mut said = false;
    loop {
        if on_status.is_finished() || on_click.is_finished() {
            return Ok(());
        }
        let owner = dbus
            .get_name_owner(WATCHER.try_into()?)
            .await
            .ok()
            .map(|o| o.to_string());
        if owner.is_some() && owner != registered_with {
            let done = bus
                .call_method(
                    Some(WATCHER),
                    "/StatusNotifierWatcher",
                    Some(WATCHER),
                    "RegisterStatusNotifierItem",
                    &(name.as_str(),),
                )
                .await;
            match done {
                Ok(_) => registered_with = owner,
                Err(e) => eprintln!("the tray refused the icon: {e}"),
            }
        } else if owner.is_none() {
            if !said {
                eprintln!("no tray on this desktop for now: `wayrecall pause` and `forget` work");
                said = true;
            }
            registered_with = None;
        }
        tokio::time::sleep(LOOK_FOR_TRAY).await;
    }
}

/// Tells hosts that the icon and the menu changed.
async fn changed(bus: &Connection, revision: u32) -> Result<()> {
    let item = bus.object_server().interface::<_, Item>(ITEM_PATH).await?;
    let emitter = item.signal_emitter();
    Item::new_icon(emitter).await?;
    Item::new_tool_tip(emitter).await?;
    let menu = bus.object_server().interface::<_, Menu>(MENU_PATH).await?;
    Menu::layout_updated(menu.signal_emitter(), revision, 0).await?;
    Ok(())
}

fn act(ask: Ask, paths: &Paths, wake: &mpsc::Sender<Wake>) -> Result<()> {
    // Looked at at once; the answer is not needed.
    let look = || wake.send(Wake::Asked(mpsc::channel().0));
    match ask {
        Ask::Pause(minutes) => {
            let until = minutes
                .map(|m| crate::now_ms().map(|now| now + u64::from(m) * 60_000))
                .transpose()?;
            paths.set_pause(Some(Pause::until(until)))?;
            let _ = look();
        }
        Ask::Resume => {
            paths.set_pause(None)?;
            let _ = look();
        }
        Ask::Forget(minutes) => {
            let (tx, rx) = mpsc::channel();
            wake.send(Wake::Forget(minutes, tx))
                .ok()
                .context("the recorder is stopping")?;
            let forgot = rx
                .recv_timeout(FORGET_TIME)
                .context("the recorder did not answer")?
                .map_err(anyhow::Error::msg)?;
            crate::service::notify_text(&capital(&forgotten(&forgot)));
        }
        Ask::Open => open_app()?,
    }
    Ok(())
}

fn capital(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|c| c.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The app, beside the recorder or in PATH; outside the service, which
/// would take it down with itself.
fn open_app() -> Result<()> {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(|d| d.join("wayrecall-app")));
    let in_path = std::env::var_os("PATH")
        .into_iter()
        .flat_map(|p| std::env::split_paths(&p).collect::<Vec<_>>())
        .map(|d| d.join("wayrecall-app"));
    let app: PathBuf = beside
        .into_iter()
        .chain(in_path)
        .find(|p| p.is_file())
        .context("wayrecall-app is neither beside the recorder nor in PATH")?;
    let mut command = if crate::service::in_service() {
        let mut c = std::process::Command::new("systemd-run");
        c.args(["--user", "--quiet", "--collect", "--"]).arg(&app);
        c
    } else {
        std::process::Command::new(&app)
    };
    let mut child = command
        .stdin(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("starting {}", app.display()))?;
    std::thread::spawn(move || child.wait());
    Ok(())
}

struct Item {
    shown: Arc<Mutex<Shown>>,
}

impl Item {
    fn shown(&self) -> Shown {
        self.shown.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

#[interface(name = "org.kde.StatusNotifierItem")]
impl Item {
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }

    #[zbus(property)]
    fn id(&self) -> &str {
        "wayrecall"
    }

    #[zbus(property)]
    fn title(&self) -> &str {
        "Wayrecall"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }

    #[zbus(property)]
    fn window_id(&self) -> i32 {
        0
    }

    #[zbus(property)]
    fn icon_name(&self) -> &str {
        icon(self.shown().status)
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn overlay_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn attention_icon_name(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn icon_pixmap(&self) -> Pixmaps {
        Vec::new()
    }

    #[zbus(property)]
    fn tool_tip(&self) -> (String, Pixmaps, String, String) {
        (
            String::new(),
            Vec::new(),
            "Wayrecall".into(),
            describe(self.shown().status),
        )
    }

    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn menu(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from(MENU_PATH).expect("a valid path")
    }

    /// The menu is all there is.
    fn activate(&self, _x: i32, _y: i32) {}

    fn secondary_activate(&self, _x: i32, _y: i32) {}

    fn context_menu(&self, _x: i32, _y: i32) {}

    fn scroll(&self, _delta: i32, _orientation: &str) {}

    #[zbus(signal)]
    async fn new_icon(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn new_tool_tip(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}

fn icon(status: Option<Status>) -> &'static str {
    match status.map(|s| s.state) {
        Some(State::Recording) => "media-record",
        _ => "media-playback-pause",
    }
}

fn describe(status: Option<Status>) -> String {
    let Some(status) = status else {
        return "Starting".into();
    };
    match (status.state, status.until_ms) {
        (State::Recording, _) => "Recording".into(),
        (State::Paused, Some(ms)) => format!("Paused until {}", stamp(ms)),
        (State::Paused, None) => "Paused until resumed".into(),
        (State::Locked, _) => "Paused while the screen is locked".into(),
        (State::Full, _) => "Paused: the bucket is not taking what waits".into(),
    }
}

/// "5 minutes", "1 hour", "90 minutes".
fn minutes(m: u32) -> String {
    match m {
        1 => "1 minute".into(),
        60 => "1 hour".into(),
        m if m % 60 == 0 => format!("{} hours", m / 60),
        m => format!("{m} minutes"),
    }
}

/// One entry of the menu, with those under it.
struct Entry {
    id: i32,
    properties: HashMap<String, OwnedVariant>,
    children: Vec<Entry>,
}

fn variant<'a>(value: impl Into<Variant<'a>>) -> OwnedVariant {
    value
        .into()
        .try_into_owned()
        .expect("plain values have no file descriptor")
}

impl Entry {
    fn new(id: i32, label: &str) -> Self {
        let mut properties = HashMap::new();
        properties.insert("label".into(), variant(label));
        Self {
            id,
            properties,
            children: Vec::new(),
        }
    }

    fn line(id: i32) -> Self {
        let mut properties = HashMap::new();
        properties.insert("type".into(), variant("separator"));
        Self {
            id,
            properties,
            children: Vec::new(),
        }
    }

    fn disabled(mut self) -> Self {
        self.properties.insert("enabled".into(), variant(false));
        self
    }

    fn hidden(mut self, hidden: bool) -> Self {
        if hidden {
            self.properties.insert("visible".into(), variant(false));
        }
        self
    }

    fn icon(mut self, name: &str) -> Self {
        self.properties.insert("icon-name".into(), variant(name));
        self
    }

    fn under(mut self, children: Vec<Entry>) -> Self {
        self.properties
            .insert("children-display".into(), variant("submenu"));
        self.children = children;
        self
    }

    fn find(&self, id: i32) -> Option<&Entry> {
        if self.id == id {
            return Some(self);
        }
        self.children.iter().find_map(|c| c.find(id))
    }

    /// Only the properties asked for, or all.
    fn properties(&self, names: &[String]) -> HashMap<String, OwnedVariant> {
        self.properties
            .iter()
            .filter(|(k, _)| names.is_empty() || names.contains(k))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect()
    }

    /// Down to `depth` levels below; all if negative.
    fn layout(&self, depth: i32, names: &[String]) -> Layout {
        let children = if depth == 0 {
            Vec::new()
        } else {
            self.children
                .iter()
                .map(|c| c.layout(depth - 1, names).into_variant())
                .collect()
        };
        Layout(self.id, self.properties(names), children)
    }
}

/// (ia{sv}av): an entry, its properties and those under it, each a variant
/// of the same.
#[derive(Type)]
struct Layout(i32, HashMap<String, OwnedVariant>, Vec<OwnedVariant>);

impl zbus::export::serde::Serialize for Layout {
    fn serialize<S: zbus::export::serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        (self.0, &self.1, &self.2).serialize(s)
    }
}

impl Layout {
    fn into_variant(self) -> OwnedVariant {
        let structure = Structure::builder()
            .add_field(self.0)
            .add_field(self.1)
            .add_field(self.2)
            .build()
            .expect("three fields");
        variant(structure)
    }
}

/// The whole menu, as it is now.
fn menu(shown: &Shown) -> Entry {
    let manual = shown.status.is_some_and(|s| s.state == State::Paused);
    let mut pause: Vec<Entry> = shown
        .pause
        .iter()
        .zip(PAUSE_FOR..)
        .map(|(m, id)| Entry::new(id, &format!("For {}", minutes(*m))))
        .collect();
    pause.push(Entry::new(PAUSE_UNTIL_RESUMED, "Until resumed"));
    let forget = shown
        .forget
        .iter()
        .zip(FORGET_LAST..)
        .map(|(m, id)| {
            let last = match m {
                1 => "The last minute".into(),
                60 => "The last hour".into(),
                m => format!("The last {}", minutes(*m)),
            };
            Entry::new(id, &last)
        })
        .collect();
    Entry::new(0, "").under(vec![
        Entry::new(STATE, &describe(shown.status)).disabled(),
        Entry::line(LINE_1),
        Entry::new(
            PAUSE,
            if manual {
                "Pause instead"
            } else {
                "Pause recording"
            },
        )
        .icon("media-playback-pause")
        .under(pause),
        Entry::new(RESUME, "Resume recording")
            .icon("media-record")
            .hidden(!manual),
        Entry::new(FORGET, "Forget")
            .icon("edit-delete")
            .under(forget),
        Entry::line(LINE_2),
        Entry::new(OPEN, "Open Wayrecall"),
    ])
}

/// What clicking an entry asks for.
fn ask(shown: &Shown, id: i32) -> Option<Ask> {
    let nth = |list: &[u32], first: i32| {
        usize::try_from(id - first)
            .ok()
            .and_then(|i| list.get(i).copied())
    };
    match id {
        RESUME => Some(Ask::Resume),
        OPEN => Some(Ask::Open),
        PAUSE_UNTIL_RESUMED => Some(Ask::Pause(None)),
        id if (PAUSE_FOR..PAUSE_UNTIL_RESUMED).contains(&id) => {
            nth(&shown.pause, PAUSE_FOR).map(|m| Ask::Pause(Some(m)))
        }
        id if id >= FORGET_LAST => nth(&shown.forget, FORGET_LAST).map(Ask::Forget),
        _ => None,
    }
}

struct Menu {
    shown: Arc<Mutex<Shown>>,
    /// For the minutes offered, read again when the menu opens.
    store: Store,
    asks: tokio::sync::mpsc::UnboundedSender<Ask>,
}

impl Menu {
    fn shown(&self) -> Shown {
        self.shown.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn clicked(&self, id: i32, event: &str) {
        if event != "clicked" {
            return;
        }
        if let Some(ask) = ask(&self.shown(), id) {
            let _ = self.asks.send(ask);
        }
    }
}

#[interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    #[zbus(property)]
    fn text_direction(&self) -> &str {
        "ltr"
    }

    #[zbus(property)]
    fn status(&self) -> &str {
        "normal"
    }

    #[zbus(property)]
    fn icon_theme_path(&self) -> Vec<String> {
        Vec::new()
    }

    #[zbus(out_args("revision", "layout"))]
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        property_names: Vec<String>,
    ) -> fdo::Result<(u32, Layout)> {
        let shown = self.shown();
        let menu = menu(&shown);
        let entry = menu
            .find(parent_id)
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("no entry {parent_id}")))?;
        Ok((
            shown.revision,
            entry.layout(recursion_depth, &property_names),
        ))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        property_names: Vec<String>,
    ) -> Vec<(i32, HashMap<String, OwnedVariant>)> {
        let menu = menu(&self.shown());
        ids.iter()
            .filter_map(|id| menu.find(*id))
            .map(|e| (e.id, e.properties(&property_names)))
            .collect()
    }

    fn get_property(&self, id: i32, name: String) -> fdo::Result<OwnedVariant> {
        menu(&self.shown())
            .find(id)
            .and_then(|e| e.properties.get(&name).cloned())
            .ok_or_else(|| fdo::Error::InvalidArgs(format!("no {name} for {id}")))
    }

    fn event(&self, id: i32, event_id: String, _data: OwnedVariant, _timestamp: u32) {
        self.clicked(id, &event_id);
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedVariant, u32)>) -> Vec<i32> {
        let menu = menu(&self.shown());
        let mut unknown = Vec::new();
        for (id, event, _, _) in events {
            if menu.find(id).is_some() {
                self.clicked(id, &event);
            } else {
                unknown.push(id);
            }
        }
        unknown
    }

    /// The minutes offered may have changed in the settings.
    async fn about_to_show(
        &self,
        id: i32,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> bool {
        if id != 0 {
            return false;
        }
        let Ok(settings) = self.store.settings() else {
            return false;
        };
        let revision = {
            let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
            if shown.pause == settings.pause_minutes && shown.forget == settings.forget_minutes {
                return false;
            }
            shown.pause = settings.pause_minutes;
            shown.forget = settings.forget_minutes;
            shown.revision += 1;
            shown.revision
        };
        let _ = Self::layout_updated(&emitter, revision, 0).await;
        true
    }

    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        let _ = ids;
        (Vec::new(), Vec::new())
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(state: State, until_ms: Option<u64>) -> Shown {
        Shown {
            status: Some(Status { state, until_ms }),
            pause: vec![5, 30, 60],
            forget: vec![5, 120],
            revision: 1,
        }
    }

    fn label(e: &Entry) -> String {
        e.properties
            .get("label")
            .and_then(|v| String::try_from(v.clone()).ok())
            .unwrap_or_default()
    }

    #[test]
    fn the_menu_offers_the_minutes_of_the_settings() {
        let s = shown(State::Recording, None);
        let m = menu(&s);
        let pause = m.find(PAUSE).unwrap();
        let labels: Vec<String> = pause.children.iter().map(label).collect();
        assert_eq!(
            labels,
            [
                "For 5 minutes",
                "For 30 minutes",
                "For 1 hour",
                "Until resumed"
            ]
        );
        let forget: Vec<String> = m.find(FORGET).unwrap().children.iter().map(label).collect();
        assert_eq!(forget, ["The last 5 minutes", "The last 2 hours"]);
        let hour = Shown {
            forget: vec![1, 60],
            ..s.clone()
        };
        let forget: Vec<String> = menu(&hour)
            .find(FORGET)
            .unwrap()
            .children
            .iter()
            .map(label)
            .collect();
        assert_eq!(forget, ["The last minute", "The last hour"]);
        assert_eq!(label(m.find(STATE).unwrap()), "Recording");
        assert!(m.find(RESUME).unwrap().properties.contains_key("visible"));
        assert_eq!(icon(s.status), "media-record");
    }

    #[test]
    fn clicks_ask_for_what_they_say() {
        let s = shown(State::Paused, None);
        assert_eq!(ask(&s, PAUSE_FOR + 1), Some(Ask::Pause(Some(30))));
        assert_eq!(ask(&s, PAUSE_FOR + 3), None);
        assert_eq!(ask(&s, PAUSE_UNTIL_RESUMED), Some(Ask::Pause(None)));
        assert_eq!(ask(&s, FORGET_LAST + 1), Some(Ask::Forget(120)));
        assert_eq!(ask(&s, FORGET_LAST + 2), None);
        assert_eq!(ask(&s, RESUME), Some(Ask::Resume));
        assert_eq!(ask(&s, OPEN), Some(Ask::Open));
        assert_eq!(ask(&s, STATE), None);
        let m = menu(&s);
        assert!(!m.find(RESUME).unwrap().properties.contains_key("visible"));
        assert_eq!(label(m.find(STATE).unwrap()), "Paused until resumed");
        assert_eq!(icon(s.status), "media-playback-pause");
    }

    #[test]
    fn a_layout_goes_as_deep_as_asked() {
        let m = menu(&shown(State::Recording, None));
        let Layout(id, _, children) = m.layout(1, &[]);
        assert_eq!((id, children.len()), (0, 7));
        let Layout(_, _, none) = m.layout(0, &[]);
        assert!(none.is_empty());
        let Layout(_, props, _) = m.find(PAUSE).unwrap().layout(-1, &["label".into()]);
        assert_eq!(props.len(), 1);
        assert_eq!(minutes(1), "1 minute");
        assert_eq!(minutes(90), "90 minutes");
        assert_eq!(minutes(180), "3 hours");
    }
}
