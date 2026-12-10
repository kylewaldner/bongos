//! The tray icon: while the server is on (`server.enabled`) and `server.tray` is on, the instance
//! publishes a tray item with a menu of [`TrayItem::NewWindow`], which brings up a window through
//! [`crate::ensure_window`] as the [`EnsureWindow`] action does, and [`TrayItem::Quit`], which
//! quits as [`Quit`] does: its question shows in the window used last, one opening first when none
//! is open. That is the way back to a window after the last one closed where there is no dock.
//!
//! The item goes out through a [`TrayHost`]: on Linux a StatusNotifierItem with a
//! `com.canonical.dbusmenu` menu on the session bus, and a fake in tests. Where no tray can be
//! shown (no session bus, or no StatusNotifierWatcher on it) that is logged once and the instance
//! runs on without it. Turning either setting off takes the item down; while the server is off
//! nothing is published.

use std::any::Any;
use std::rc::Rc;
use std::sync::Arc;

use anyhow::Result;
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, Global, Task};
use settings::{Settings as _, SettingsStore};

use crate::ServerSettings;
use crate::quit::{self, Quit};
use crate::survival::EnsureWindow;

/// An entry of the tray's menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrayItem {
    /// Brings up a window: focuses the one used last, or opens one.
    NewWindow,
    /// Quits, asking first about what quitting would lose.
    Quit,
}

impl TrayItem {
    /// The menu, in order.
    pub const MENU: [TrayItem; 2] = [TrayItem::NewWindow, TrayItem::Quit];

    /// The entry's label.
    pub fn label(self) -> &'static str {
        match self {
            TrayItem::NewWindow => "New Window",
            TrayItem::Quit => "Quit",
        }
    }

    /// The entry's id in the published menu; 0 is the menu itself.
    pub fn id(self) -> i32 {
        match self {
            TrayItem::NewWindow => 1,
            TrayItem::Quit => 2,
        }
    }

    /// The entry with the menu id `id`.
    pub fn from_id(id: i32) -> Option<Self> {
        Self::MENU.into_iter().find(|item| item.id() == id)
    }
}

/// Hands a chosen menu entry to the instance, from any thread.
pub type Activate = Arc<dyn Fn(TrayItem) + Send + Sync>;

/// A published tray item. Dropping it takes the item down.
pub type Published = Box<dyn Any + Send>;

/// Where the tray item goes: the desktop's tray, or a fake in tests.
pub trait TrayHost: 'static {
    /// Publishes an item with `menu`, handing each chosen entry to `activate`. Fails when there is
    /// no tray to publish to.
    fn publish(
        &self,
        menu: &'static [TrayItem],
        activate: Activate,
        cx: &mut App,
    ) -> Task<Result<Published>>;
}

/// Where the tray item stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayState {
    /// Off: the server or `server.tray` is off.
    Disabled,
    /// Being published.
    Publishing,
    /// Shown in the desktop's tray.
    Published,
    /// Wanted, but there is no tray to show it in.
    Unavailable,
}

struct Tray {
    host: Rc<dyn TrayHost>,
    activate: Activate,
    state: TrayState,
    published: Option<Published>,
    /// Bumped each time the item is wanted again or taken down, so a late publish that is no
    /// longer wanted is dropped.
    generation: u64,
    /// How many times a missing tray was logged: once at most.
    unavailable_logged: usize,
}

impl Global for Tray {}

/// The real tray where there is one: the session bus's StatusNotifierItem on Linux. Builds with
/// tests (including other crates' tests, through `test-support`) never publish to a real bus.
pub(crate) fn system_host() -> Option<Rc<dyn TrayHost>> {
    if cfg!(any(test, feature = "test-support")) {
        return None;
    }
    #[cfg(target_os = "linux")]
    {
        Some(Rc::new(linux::SessionBusTray))
    }
    #[cfg(not(target_os = "linux"))]
    {
        None
    }
}

/// Publishes the tray item through `host` while the settings want it, from now on.
pub(crate) fn init(host: Rc<dyn TrayHost>, cx: &mut App) {
    let (chosen_tx, mut chosen) = mpsc::unbounded::<TrayItem>();
    cx.set_global(Tray {
        host,
        activate: Arc::new(move |item| {
            chosen_tx.unbounded_send(item).ok();
        }),
        state: TrayState::Disabled,
        published: None,
        generation: 0,
        unavailable_logged: 0,
    });
    cx.spawn(async move |cx| {
        while let Some(item) = chosen.next().await {
            cx.update(|cx| choose(item, cx));
        }
    })
    .detach();
    cx.observe_global::<SettingsStore>(follow_settings).detach();
    follow_settings(cx);
}

/// Where the tray item stands; [`TrayState::Disabled`] when no tray was set up.
pub fn state(cx: &App) -> TrayState {
    cx.try_global::<Tray>()
        .map_or(TrayState::Disabled, |tray| tray.state)
}

/// How many times a missing tray was logged.
#[cfg(test)]
pub(crate) fn unavailable_logged(cx: &App) -> usize {
    cx.try_global::<Tray>()
        .map_or(0, |tray| tray.unavailable_logged)
}

/// Runs a chosen entry. What the actions' handlers do is run here directly, outside any window:
/// dispatched through the active window, the handlers would run while that window is being
/// updated, so neither focusing it nor asking in it could, and a dispatch to a window that is
/// gone is dropped. The actions themselves are dispatched only when no quit host is installed.
fn choose(item: TrayItem, cx: &mut App) {
    if state(cx) != TrayState::Published {
        return;
    }
    match item {
        TrayItem::NewWindow => match quit::host(cx) {
            Some(host) => host.ensure_window(cx).detach(),
            None => cx.dispatch_action(&EnsureWindow),
        },
        TrayItem::Quit => {
            if quit::takes_over(cx) {
                quit::quit(cx);
            } else {
                cx.dispatch_action(&Quit);
            }
        }
    }
}

fn follow_settings(cx: &mut App) {
    let settings = ServerSettings::get_global(cx);
    let wanted = settings.enabled && settings.tray;
    let tray = cx.global_mut::<Tray>();
    if !wanted {
        if tray.state != TrayState::Disabled {
            tray.generation += 1;
            tray.state = TrayState::Disabled;
            tray.published = None;
        }
        return;
    }
    if tray.state != TrayState::Disabled {
        return;
    }
    tray.generation += 1;
    tray.state = TrayState::Publishing;
    let generation = tray.generation;
    let host = tray.host.clone();
    let activate = tray.activate.clone();
    let publishing = host.publish(&TrayItem::MENU, activate, cx);
    cx.spawn(async move |cx| {
        let result = publishing.await;
        cx.update(|cx| {
            let tray = cx.global_mut::<Tray>();
            if tray.generation != generation {
                // Taken down meanwhile: the late item goes with `result`.
                return;
            }
            match result {
                Ok(published) => {
                    tray.published = Some(published);
                    tray.state = TrayState::Published;
                }
                Err(error) => {
                    tray.state = TrayState::Unavailable;
                    if tray.unavailable_logged == 0 {
                        tray.unavailable_logged += 1;
                        log::warn!("no system tray to show the bongos icon in, running without one: {error:#}");
                    }
                }
            }
        });
    })
    .detach();
}

#[cfg(target_os = "linux")]
mod linux {
    //! The StatusNotifierItem (`org.kde.StatusNotifierItem`) and its `com.canonical.dbusmenu`
    //! menu on the session bus, registered with the bus's StatusNotifierWatcher.

    use std::collections::HashMap;

    use anyhow::{Context as _, Result};
    use gpui::{App, AppContext as _, Task};
    use zbus::interface;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, StructureBuilder, Type, Value};

    use super::{Activate, Published, TrayHost, TrayItem};

    const ITEM_PATH: &str = "/StatusNotifierItem";
    const MENU_PATH: &str = "/MenuBar";
    const WATCHER: &str = "org.kde.StatusNotifierWatcher";

    pub(super) struct SessionBusTray;

    impl TrayHost for SessionBusTray {
        fn publish(
            &self,
            menu: &'static [TrayItem],
            activate: Activate,
            cx: &mut App,
        ) -> Task<Result<Published>> {
            cx.background_spawn(async move {
                let connection = publish(menu, activate).await?;
                Ok(Box::new(connection) as Published)
            })
        }
    }

    async fn publish(menu: &'static [TrayItem], activate: Activate) -> Result<zbus::Connection> {
        let name = format!("org.kde.StatusNotifierItem-{}-1", std::process::id());
        let connection = zbus::connection::Builder::session()
            .context("no session bus")?
            .name(name.as_str())?
            .serve_at(
                ITEM_PATH,
                StatusNotifierItem {
                    activate: activate.clone(),
                },
            )?
            .serve_at(MENU_PATH, DbusMenu { menu, activate })?
            .build()
            .await
            .context("connecting to the session bus")?;
        connection
            .call_method(
                Some(WATCHER),
                "/StatusNotifierWatcher",
                Some(WATCHER),
                "RegisterStatusNotifierItem",
                &(name.as_str(),),
            )
            .await
            .context("no StatusNotifierWatcher on the session bus")?;
        Ok(connection)
    }

    struct StatusNotifierItem {
        activate: Activate,
    }

    type Pixmaps = Vec<(i32, i32, Vec<u8>)>;

    #[interface(name = "org.kde.StatusNotifierItem")]
    impl StatusNotifierItem {
        /// A click on the icon brings up a window.
        fn activate(&self, _x: i32, _y: i32) {
            (self.activate)(TrayItem::NewWindow);
        }

        fn secondary_activate(&self, _x: i32, _y: i32) {}

        fn context_menu(&self, _x: i32, _y: i32) {}

        fn scroll(&self, _delta: i32, _orientation: String) {}

        #[zbus(property)]
        fn category(&self) -> String {
            "ApplicationStatus".into()
        }

        #[zbus(property)]
        fn id(&self) -> String {
            "bongos".into()
        }

        #[zbus(property)]
        fn title(&self) -> String {
            "bongos".into()
        }

        #[zbus(property)]
        fn status(&self) -> String {
            "Active".into()
        }

        #[zbus(property)]
        fn window_id(&self) -> i32 {
            0
        }

        #[zbus(property)]
        fn icon_name(&self) -> String {
            "bongos".into()
        }

        #[zbus(property)]
        fn icon_pixmap(&self) -> Pixmaps {
            Vec::new()
        }

        #[zbus(property)]
        fn overlay_icon_name(&self) -> String {
            String::new()
        }

        #[zbus(property)]
        fn attention_icon_name(&self) -> String {
            String::new()
        }

        #[zbus(property)]
        fn tool_tip(&self) -> (String, Pixmaps, String, String) {
            (String::new(), Vec::new(), "bongos".into(), String::new())
        }

        #[zbus(property)]
        fn item_is_menu(&self) -> bool {
            false
        }

        #[zbus(property)]
        fn menu(&self) -> OwnedObjectPath {
            OwnedObjectPath::try_from(MENU_PATH).expect("a valid object path")
        }
    }

    struct DbusMenu {
        menu: &'static [TrayItem],
        activate: Activate,
    }

    type Properties = HashMap<String, OwnedValue>;

    /// A menu node: its id, its properties and its children (each a node in a variant).
    #[derive(serde::Serialize, Type)]
    struct Layout(i32, Properties, Vec<OwnedValue>);

    fn owned(value: Value<'_>) -> OwnedValue {
        value
            .try_to_owned()
            .expect("menu values hold no file descriptor")
    }

    impl DbusMenu {
        fn properties(&self, id: i32, names: &[String]) -> Option<Properties> {
            let mut properties = Properties::default();
            if id == 0 {
                properties.insert("children-display".into(), owned(Value::from("submenu")));
            } else {
                let item = TrayItem::from_id(id).filter(|item| self.menu.contains(item))?;
                properties.insert("label".into(), owned(Value::from(item.label())));
                properties.insert("enabled".into(), owned(Value::from(true)));
                properties.insert("visible".into(), owned(Value::from(true)));
            }
            if !names.is_empty() {
                properties.retain(|name, _| names.contains(name));
            }
            Some(properties)
        }

        fn node(&self, id: i32, depth: i32, names: &[String]) -> zbus::fdo::Result<Layout> {
            let properties = self
                .properties(id, names)
                .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no menu item {id}")))?;
            let mut children = Vec::new();
            if id == 0 && depth != 0 {
                for item in self.menu {
                    let child = self.node(item.id(), depth - 1, names)?;
                    let structure = StructureBuilder::new()
                        .add_field(child.0)
                        .add_field(child.1)
                        .add_field(child.2)
                        .build()
                        .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?;
                    children.push(owned(Value::from(structure)));
                }
            }
            Ok(Layout(id, properties, children))
        }

        fn event_on(&self, id: i32, event: &str) -> bool {
            let Some(item) = TrayItem::from_id(id).filter(|item| self.menu.contains(item)) else {
                return false;
            };
            if event == "clicked" {
                (self.activate)(item);
            }
            true
        }
    }

    #[interface(name = "com.canonical.dbusmenu")]
    impl DbusMenu {
        fn get_layout(
            &self,
            parent_id: i32,
            recursion_depth: i32,
            property_names: Vec<String>,
        ) -> zbus::fdo::Result<(u32, Layout)> {
            Ok((1, self.node(parent_id, recursion_depth, &property_names)?))
        }

        fn get_group_properties(
            &self,
            ids: Vec<i32>,
            property_names: Vec<String>,
        ) -> Vec<(i32, Properties)> {
            let ids = if ids.is_empty() {
                std::iter::once(0)
                    .chain(self.menu.iter().map(|item| item.id()))
                    .collect()
            } else {
                ids
            };
            ids.into_iter()
                .filter_map(|id| Some((id, self.properties(id, &property_names)?)))
                .collect()
        }

        fn get_property(&self, id: i32, name: String) -> zbus::fdo::Result<OwnedValue> {
            self.properties(id, &[])
                .and_then(|mut properties| properties.remove(&name))
                .ok_or_else(|| zbus::fdo::Error::InvalidArgs(format!("no {name} on {id}")))
        }

        fn event(&self, id: i32, event_id: String, _data: OwnedValue, _timestamp: u32) {
            self.event_on(id, &event_id);
        }

        fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
            events
                .into_iter()
                .filter(|(id, event, _, _)| !self.event_on(*id, event))
                .map(|(id, _, _, _)| id)
                .collect()
        }

        fn about_to_show(&self, _id: i32) -> bool {
            false
        }

        fn about_to_show_group(&self, _ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
            (Vec::new(), Vec::new())
        }

        #[zbus(property)]
        fn version(&self) -> u32 {
            3
        }

        #[zbus(property)]
        fn text_direction(&self) -> String {
            "ltr".into()
        }

        #[zbus(property)]
        fn status(&self) -> String {
            "normal".into()
        }

        #[zbus(property)]
        fn icon_theme_path(&self) -> Vec<String> {
            Vec::new()
        }
    }
}
