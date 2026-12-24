use crate::{
    ItemHandle, MultiWorkspace, Pane, SidebarSide, ToggleWorkspaceSidebar,
    sidebar_side_context_menu,
};
use gpui::{
    Anchor, AnyElement, AnyView, App, Context, Decorations, Entity, IntoElement, ParentElement,
    Pixels, Render, SharedString, Styled, Subscription, WeakEntity, Window, px,
};
use settings::{SettingsContent, update_settings_file};
use std::{any::TypeId, sync::Arc};
use theme::CLIENT_SIDE_DECORATION_ROUNDING;
use ui::{ContextMenu, Divider, IconPosition, Tooltip, prelude::*, right_click_menu};

/// Where an item sits in the status bar. The bar draws placed items in the order of this enum,
/// whatever order they were registered in. The variants are declared in drawing order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StatusSlot {
    LeftDock,
    BottomDock,
    NeedsYou,
    Inbox,
    Task,
    SourceNote,
    Workflow,
    PromptsMode,
    KeyHint,
    ExtensionBuild,
    ExtensionOffer,
    KotlinServer,
    LanguageServer,
    LspServers,
    Activity,
    Mcp,
    Suggest,
    Slack,
    Diagnostics,
    Search,
    MergeConflict,
    FileName,
    VimMode,
    Toolchain,
    Encoding,
    LineEnding,
    EditPrediction,
    ImageInfo,
    Position,
    Language,
    RightDock,
}

/// A run of slots the bar separates from its neighbours with a divider.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum StatusGroup {
    Docks,
    Attention,
    Task,
    System,
    Place,
}

impl StatusGroup {
    /// Whether the group sits after the flexible gap.
    pub fn is_after_gap(self) -> bool {
        matches!(self, StatusGroup::System | StatusGroup::Place)
    }

    pub fn name(self) -> &'static str {
        match self {
            StatusGroup::Docks => "docks",
            StatusGroup::Attention => "attention",
            StatusGroup::Task => "task",
            StatusGroup::System => "system",
            StatusGroup::Place => "place",
        }
    }
}

/// How a slot box gives up width when the bar runs out of room.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SlotShrink {
    /// The box keeps its content width.
    None,
    /// The box shrinks with this factor, down to `min_width`.
    Shrink { factor: f32, min_width: Pixels },
}

/// The shrink factor of the extension build line, which goes first.
pub const EXTENSION_BUILD_SHRINK: f32 = 1e6;
/// The shrink factor of the server and activity text, which goes after the extension line.
pub const SERVER_SHRINK: f32 = 1e3;
/// The shrink factor of the pending-key hint.
pub const KEY_HINT_SHRINK: f32 = 1.;
/// The shrink factor of the task, which is the last to shrink.
pub const TASK_SHRINK: f32 = 1e-3;
/// The task never gets narrower than this.
pub const TASK_MIN_WIDTH: Pixels = px(230.);
/// The height of a divider between two groups.
pub const STATUS_DIVIDER_HEIGHT: Pixels = px(14.);

impl StatusSlot {
    pub const ALL: [StatusSlot; 31] = [
        StatusSlot::LeftDock,
        StatusSlot::BottomDock,
        StatusSlot::NeedsYou,
        StatusSlot::Inbox,
        StatusSlot::Task,
        StatusSlot::SourceNote,
        StatusSlot::Workflow,
        StatusSlot::PromptsMode,
        StatusSlot::KeyHint,
        StatusSlot::ExtensionBuild,
        StatusSlot::ExtensionOffer,
        StatusSlot::KotlinServer,
        StatusSlot::LanguageServer,
        StatusSlot::LspServers,
        StatusSlot::Activity,
        StatusSlot::Mcp,
        StatusSlot::Suggest,
        StatusSlot::Slack,
        StatusSlot::Diagnostics,
        StatusSlot::Search,
        StatusSlot::MergeConflict,
        StatusSlot::FileName,
        StatusSlot::VimMode,
        StatusSlot::Toolchain,
        StatusSlot::Encoding,
        StatusSlot::LineEnding,
        StatusSlot::EditPrediction,
        StatusSlot::ImageInfo,
        StatusSlot::Position,
        StatusSlot::Language,
        StatusSlot::RightDock,
    ];

    pub fn group(self) -> StatusGroup {
        use StatusSlot::*;
        match self {
            LeftDock | BottomDock => StatusGroup::Docks,
            NeedsYou | Inbox => StatusGroup::Attention,
            Task | SourceNote | Workflow | PromptsMode => StatusGroup::Task,
            KeyHint | ExtensionBuild | ExtensionOffer | KotlinServer | LanguageServer
            | LspServers | Activity | Mcp | Suggest | Slack | Diagnostics | Search
            | MergeConflict | FileName | VimMode | Toolchain | Encoding | LineEnding
            | EditPrediction | ImageInfo => StatusGroup::System,
            Position | Language | RightDock => StatusGroup::Place,
        }
    }

    /// The slot's name in kebab case, used in the slot box's debug selector
    /// `status-slot-<name>`.
    pub fn name(self) -> &'static str {
        use StatusSlot::*;
        match self {
            LeftDock => "left-dock",
            BottomDock => "bottom-dock",
            NeedsYou => "needs-you",
            Inbox => "inbox",
            Task => "task",
            SourceNote => "source-note",
            Workflow => "workflow",
            PromptsMode => "prompts-mode",
            KeyHint => "key-hint",
            ExtensionBuild => "extension-build",
            ExtensionOffer => "extension-offer",
            KotlinServer => "kotlin-server",
            LanguageServer => "language-server",
            LspServers => "lsp-servers",
            Activity => "activity",
            Mcp => "mcp",
            Suggest => "suggest",
            Slack => "slack",
            Diagnostics => "diagnostics",
            Search => "search",
            MergeConflict => "merge-conflict",
            FileName => "file-name",
            VimMode => "vim-mode",
            Toolchain => "toolchain",
            Encoding => "encoding",
            LineEnding => "line-ending",
            EditPrediction => "edit-prediction",
            ImageInfo => "image-info",
            Position => "position",
            Language => "language",
            RightDock => "right-dock",
        }
    }

    /// How the slot's box shrinks when the bar is too narrow. The factors are orders of
    /// magnitude apart because the layout shrinks every box at once, in proportion to factor
    /// times width: the extension line is gone before the server text visibly shrinks, then the
    /// hint goes, then the task down to its minimum width.
    pub fn shrink(self) -> SlotShrink {
        use StatusSlot::*;
        match self {
            ExtensionBuild => SlotShrink::Shrink {
                factor: EXTENSION_BUILD_SHRINK,
                min_width: px(0.),
            },
            KotlinServer | LanguageServer | Activity => SlotShrink::Shrink {
                factor: SERVER_SHRINK,
                min_width: px(0.),
            },
            KeyHint => SlotShrink::Shrink {
                factor: KEY_HINT_SHRINK,
                min_width: px(0.),
            },
            Task => SlotShrink::Shrink {
                factor: TASK_SHRINK,
                min_width: TASK_MIN_WIDTH,
            },
            _ => SlotShrink::None,
        }
    }
}

/// Describes how a status-bar item can be hidden by the user.
///
/// Every [`StatusItemView`] must either provide this (so that the user gets a
/// "Hide Button" entry in the right-click menu) or explicitly return `None`
/// to opt out. Returning `None` should be reserved for items that are
/// already conditional on some other setting exposed elsewhere (e.g., the
/// activity indicator, which disappears on its own once there's no work to
/// display).
#[derive(Clone)]
pub struct HideStatusItem {
    hide: Arc<dyn Fn(&mut SettingsContent) + Send + Sync>,
}

impl HideStatusItem {
    pub fn new(hide: impl Fn(&mut SettingsContent) + Send + Sync + 'static) -> Self {
        Self {
            hide: Arc::new(hide),
        }
    }

    /// Persists the hide by updating the user settings file.
    pub fn apply(&self, cx: &App) {
        let hide = self.hide.clone();
        let fs = <dyn fs::Fs>::global(cx);
        update_settings_file(fs, cx, move |settings, _cx| (hide)(settings));
    }
}

pub trait StatusItemView: Render {
    /// Event callback that is triggered when the active pane item changes.
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn crate::ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    );

    /// Returns metadata describing how this item can be hidden from the
    /// status bar by writing to the user settings file.
    ///
    /// Implementors that return `None` must be inherently conditional on
    /// another user-exposed setting; otherwise, they should return `Some` so
    /// that the status bar can show a "Hide Button" entry in its
    /// right-click menu.
    fn hide_setting(&self, cx: &App) -> Option<HideStatusItem>;

    /// Whether the item draws anything right now. A placed item that is not shown leaves no box,
    /// gap or divider behind in the status bar.
    fn is_shown(&self, _cx: &App) -> bool {
        true
    }
}

trait StatusItemViewHandle: Send {
    fn to_any(&self) -> AnyView;
    fn set_active_pane_item(
        &self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut App,
    );
    fn item_type(&self) -> TypeId;
    fn hide_setting(&self, cx: &App) -> Option<HideStatusItem>;
    fn is_shown(&self, cx: &App) -> bool;
}

#[derive(Default)]
struct SidebarStatus {
    open: bool,
    side: SidebarSide,
    has_notifications: bool,
    show_toggle: bool,
}

impl SidebarStatus {
    fn query(multi_workspace: &Option<WeakEntity<MultiWorkspace>>, cx: &App) -> Self {
        multi_workspace
            .as_ref()
            .and_then(|mw| mw.upgrade())
            .map(|mw| {
                let mw = mw.read(cx);
                let enabled = mw.multi_workspace_enabled(cx);
                Self {
                    open: mw.sidebar_open() && enabled,
                    side: mw.sidebar_side(cx),
                    has_notifications: mw.sidebar_has_notifications(cx),
                    show_toggle: enabled,
                }
            })
            .unwrap_or_default()
    }
}

pub struct StatusBar {
    /// Items registered with [`StatusBar::add_item`], kept sorted by slot (stable, so a second
    /// item in a slot draws after the first).
    placed: Vec<(StatusSlot, Box<dyn StatusItemViewHandle>)>,
    /// Items registered with the old left and right calls, drawn where they always were:
    /// left ones after the `Task` group and before the gap, right ones after `RightDock`.
    left_items: Vec<Box<dyn StatusItemViewHandle>>,
    right_items: Vec<Box<dyn StatusItemViewHandle>>,
    active_pane: Entity<Pane>,
    multi_workspace: Option<WeakEntity<MultiWorkspace>>,
    _observe_active_pane: Subscription,
}

impl Render for StatusBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sidebar = SidebarStatus::query(&self.multi_workspace, cx);
        let shown: Vec<(StatusSlot, usize)> = self
            .placed
            .iter()
            .enumerate()
            .filter(|(_, (_, item))| item.is_shown(cx))
            .map(|(index, (slot, _))| (*slot, index))
            .collect();

        h_flex()
            .w_full()
            .justify_between()
            .gap(DynamicSpacing::Base08.rems(cx))
            .p(DynamicSpacing::Base04.rems(cx))
            .bg(cx.theme().colors().status_bar_background)
            .map(|el| match window.window_decorations() {
                Decorations::Server => el,
                Decorations::Client { tiling, .. } => el
                    .when(
                        !(tiling.bottom || tiling.right)
                            && !(sidebar.open && sidebar.side == SidebarSide::Right),
                        |el| el.rounded_br(CLIENT_SIDE_DECORATION_ROUNDING),
                    )
                    .when(
                        !(tiling.bottom || tiling.left)
                            && !(sidebar.open && sidebar.side == SidebarSide::Left),
                        |el| el.rounded_bl(CLIENT_SIDE_DECORATION_ROUNDING),
                    )
                    // This border is to avoid a transparent gap in the rounded corners
                    .mb(px(-1.))
                    .mt({
                        #[cfg(target_os = "linux")]
                        let needs_gap_fix = {
                            // Running on Wayland and using some scaling levels other than 100% causes a
                            // 1px gap above the status bar; adding a margin avoids this.
                            gpui::guess_compositor() == "Wayland" && window.scale_factor() != 1.0
                        };
                        #[cfg(not(target_os = "linux"))]
                        let needs_gap_fix = false;
                        if needs_gap_fix { px(-1.) } else { px(0.) }
                    })
                    .border_b(px(1.0))
                    .border_color(cx.theme().colors().status_bar_background),
            })
            .child(self.render_inner_row(&sidebar, &shown, cx))
            .child(self.render_place(&sidebar, &shown, cx))
    }
}

impl StatusBar {
    /// Everything before the `Place` group: the groups left of the gap, the unplaced left
    /// items, the flexible gap and the system items. When the bar overflows, this row shrinks
    /// its slot boxes and then clips, so the `Place` group is never clipped.
    fn render_inner_row(
        &self,
        sidebar: &SidebarStatus,
        shown: &[(StatusSlot, usize)],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .flex_1()
            .gap_1()
            .min_w_0()
            .overflow_x_hidden()
            .when(
                sidebar.show_toggle && !sidebar.open && sidebar.side == SidebarSide::Left,
                |this| this.child(self.render_sidebar_toggle(sidebar, cx)),
            )
            .children(self.render_groups(shown, |group| !group.is_after_gap(), cx))
            .children(self.left_items.iter().enumerate().map(|(index, item)| {
                render_hideable_item("status-bar-left", index, item.as_ref(), cx)
            }))
            .child(
                div()
                    .flex_1()
                    .min_w(px(8.))
                    .debug_selector(|| "status-bar-gap".to_string()),
            )
            .children(self.render_groups(shown, |group| group == StatusGroup::System, cx))
    }

    /// The `Place` group, the unplaced right items (last registered first, as always) and the
    /// sidebar toggle when the sidebar is on the right. It never shrinks.
    fn render_place(
        &self,
        sidebar: &SidebarStatus,
        shown: &[(StatusSlot, usize)],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let system_shown = shown
            .iter()
            .any(|(slot, _)| slot.group() == StatusGroup::System);
        let place_shown = shown
            .iter()
            .any(|(slot, _)| slot.group() == StatusGroup::Place);
        h_flex()
            .flex_shrink_0()
            .gap_1()
            .overflow_x_hidden()
            .debug_selector(|| "status-bar-place".to_string())
            .when(system_shown && place_shown, |this| {
                this.child(render_group_divider(
                    StatusGroup::System,
                    StatusGroup::Place,
                ))
            })
            .children(self.render_groups(shown, |group| group == StatusGroup::Place, cx))
            .children(
                self.right_items
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(index, item)| {
                        render_hideable_item("status-bar-right", index, item.as_ref(), cx)
                    }),
            )
            .when(
                sidebar.show_toggle && !sidebar.open && sidebar.side == SidebarSide::Right,
                |this| this.child(self.render_sidebar_toggle(sidebar, cx)),
            )
    }

    /// The slot boxes of the shown items whose group passes `include`, in slot order, with a
    /// divider between two consecutive groups.
    fn render_groups(
        &self,
        shown: &[(StatusSlot, usize)],
        include: impl Fn(StatusGroup) -> bool,
        cx: &App,
    ) -> Vec<AnyElement> {
        let mut elements = Vec::new();
        let mut previous_group = None;
        for &(slot, index) in shown {
            let group = slot.group();
            if !include(group) {
                continue;
            }
            if let Some(previous) = previous_group
                && previous != group
            {
                elements.push(render_group_divider(previous, group).into_any_element());
            }
            previous_group = Some(group);
            elements.push(self.render_slot_box(slot, index, cx));
        }
        elements
    }

    fn render_slot_box(&self, slot: StatusSlot, index: usize, cx: &App) -> AnyElement {
        let (_, item) = &self.placed[index];
        let item = render_hideable_item("status-bar-slot", index, item.as_ref(), cx);
        let slot_box = h_flex().debug_selector(|| format!("status-slot-{}", slot.name()));
        match slot.shrink() {
            SlotShrink::None => slot_box.flex_shrink_0(),
            SlotShrink::Shrink { factor, min_width } => slot_box
                .flex_shrink(factor)
                .min_w(min_width)
                .overflow_x_hidden(),
        }
        .child(item)
        .into_any_element()
    }

    fn render_sidebar_toggle(
        &self,
        sidebar: &SidebarStatus,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let on_right = sidebar.side == SidebarSide::Right;
        let has_notifications = sidebar.has_notifications;

        let toggle = sidebar_side_context_menu("sidebar-status-toggle-menu", cx)
            .anchor(if on_right {
                Anchor::BottomRight
            } else {
                Anchor::BottomLeft
            })
            .attach(if on_right {
                Anchor::TopRight
            } else {
                Anchor::TopLeft
            })
            .trigger(move |_is_active, _window, _cx| {
                IconButton::new(
                    "toggle-workspace-sidebar",
                    if on_right {
                        IconName::ThreadsSidebarRightClosed
                    } else {
                        IconName::ThreadsSidebarLeftClosed
                    },
                )
                .icon_size(IconSize::Small)
                .when(has_notifications, |this| this.icon_color(Color::Accent))
                .tooltip(move |_, cx| {
                    Tooltip::for_action("Open Threads Sidebar", &ToggleWorkspaceSidebar, cx)
                })
                .on_click(move |_, window, cx| {
                    if let Some(multi_workspace) = window.root::<MultiWorkspace>().flatten() {
                        multi_workspace.update(cx, |multi_workspace, cx| {
                            multi_workspace.toggle_sidebar(window, cx);
                        });
                    }
                })
            });

        h_flex()
            .flex_shrink_0()
            .gap_0p5()
            .when(on_right, |this| {
                this.child(Divider::vertical().color(ui::DividerColor::Border))
            })
            .child(toggle)
            .when(!on_right, |this| {
                this.child(Divider::vertical().color(ui::DividerColor::Border))
            })
    }
}

/// The thin line between two groups, with the debug selector `status-divider-<left>-<right>`.
fn render_group_divider(left: StatusGroup, right: StatusGroup) -> impl IntoElement {
    div()
        .flex_none()
        .h(STATUS_DIVIDER_HEIGHT)
        .debug_selector(|| format!("status-divider-{}-{}", left.name(), right.name()))
        .child(Divider::vertical().color(ui::DividerColor::Border))
}

fn render_hideable_item(
    side: &'static str,
    index: usize,
    item: &dyn StatusItemViewHandle,
    cx: &App,
) -> impl IntoElement {
    let view = item.to_any();
    let Some(hide) = item.hide_setting(cx) else {
        return view.into_any_element();
    };

    let menu_id: SharedString = format!("{side}-item-menu-{index}").into();
    right_click_menu(menu_id)
        .trigger(move |_is_active, _window, _cx| view)
        .menu(move |window, cx| {
            let hide = hide.clone();
            ContextMenu::build(window, cx, move |menu, _window, _cx| {
                add_hide_button_entry(menu, hide)
            })
        })
        .into_any_element()
}

/// Appends a "Hide Button" entry aligned with surrounding toggleable entries.
pub fn add_hide_button_entry(menu: ContextMenu, hide: HideStatusItem) -> ContextMenu {
    menu.toggleable_entry(
        "Hide Button",
        false,
        IconPosition::Start,
        None,
        move |_window, cx| hide.apply(cx),
    )
}

impl StatusBar {
    pub fn new(
        active_pane: &Entity<Pane>,
        multi_workspace: Option<WeakEntity<MultiWorkspace>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut this = Self {
            placed: Default::default(),
            left_items: Default::default(),
            right_items: Default::default(),
            active_pane: active_pane.clone(),
            multi_workspace,
            _observe_active_pane: cx.observe_in(active_pane, window, |this, _, window, cx| {
                this.update_active_pane_item(window, cx)
            }),
        };
        this.update_active_pane_item(window, cx);
        this
    }

    pub fn set_multi_workspace(
        &mut self,
        multi_workspace: WeakEntity<MultiWorkspace>,
        cx: &mut Context<Self>,
    ) {
        self.multi_workspace = Some(multi_workspace);
        cx.notify();
    }

    pub fn add_left_item<T>(&mut self, item: Entity<T>, window: &mut Window, cx: &mut Context<Self>)
    where
        T: 'static + StatusItemView,
    {
        let active_pane_item = self.active_pane.read(cx).active_item();
        item.set_active_pane_item(active_pane_item.as_deref(), window, cx);

        self.left_items.push(Box::new(item));
        cx.notify();
    }

    /// Puts `item` in `slot`. The bar draws placed items in slot order, whatever order they
    /// were added in. A slot holds one item; a second one is a bug and draws after the first.
    pub fn add_item<T>(
        &mut self,
        slot: StatusSlot,
        item: Entity<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        T: 'static + StatusItemView,
    {
        debug_assert!(
            !self.placed.iter().any(|(placed, _)| *placed == slot),
            "status slot {slot:?} already holds an item"
        );
        let active_pane_item = self.active_pane.read(cx).active_item();
        item.set_active_pane_item(active_pane_item.as_deref(), window, cx);

        self.placed.push((slot, Box::new(item)));
        self.placed.sort_by_key(|(slot, _)| *slot);
        cx.notify();
    }

    /// The slot of the first placed item of type `T`.
    pub fn slot_of_item<T: StatusItemView>(&self) -> Option<StatusSlot> {
        self.placed
            .iter()
            .find(|(_, item)| item.item_type() == TypeId::of::<T>())
            .map(|(slot, _)| *slot)
    }

    /// The slots that hold an item, in drawing order.
    pub fn placed_slots(&self) -> Vec<StatusSlot> {
        self.placed.iter().map(|(slot, _)| *slot).collect()
    }

    /// How many items were registered with the old left and right calls.
    pub fn unplaced_item_count(&self) -> usize {
        self.left_items.len() + self.right_items.len()
    }

    pub fn item_of_type<T: StatusItemView>(&self) -> Option<Entity<T>> {
        self.left_items
            .iter()
            .chain(self.right_items.iter())
            .chain(self.placed.iter().map(|(_, item)| item))
            .find_map(|item| item.to_any().downcast().ok())
    }

    pub fn position_of_item<T>(&self) -> Option<usize>
    where
        T: StatusItemView,
    {
        for (index, item) in self.left_items.iter().enumerate() {
            if item.item_type() == TypeId::of::<T>() {
                return Some(index);
            }
        }
        for (index, item) in self.right_items.iter().enumerate() {
            if item.item_type() == TypeId::of::<T>() {
                return Some(index + self.left_items.len());
            }
        }
        None
    }

    pub fn insert_item_after<T>(
        &mut self,
        position: usize,
        item: Entity<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        T: 'static + StatusItemView,
    {
        let active_pane_item = self.active_pane.read(cx).active_item();
        item.set_active_pane_item(active_pane_item.as_deref(), window, cx);

        if position < self.left_items.len() {
            self.left_items.insert(position + 1, Box::new(item))
        } else {
            self.right_items
                .insert(position + 1 - self.left_items.len(), Box::new(item))
        }
        cx.notify()
    }

    pub fn remove_item_at(&mut self, position: usize, cx: &mut Context<Self>) {
        if position < self.left_items.len() {
            self.left_items.remove(position);
        } else {
            self.right_items.remove(position - self.left_items.len());
        }
        cx.notify();
    }

    pub fn add_right_item<T>(
        &mut self,
        item: Entity<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        T: 'static + StatusItemView,
    {
        let active_pane_item = self.active_pane.read(cx).active_item();
        item.set_active_pane_item(active_pane_item.as_deref(), window, cx);

        self.right_items.push(Box::new(item));
        cx.notify();
    }

    pub fn set_active_pane(
        &mut self,
        active_pane: &Entity<Pane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_pane = active_pane.clone();
        self._observe_active_pane = cx.observe_in(active_pane, window, |this, _, window, cx| {
            this.update_active_pane_item(window, cx)
        });
        self.update_active_pane_item(window, cx);
    }

    fn update_active_pane_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active_pane_item = self.active_pane.read(cx).active_item();
        for item in self
            .left_items
            .iter()
            .chain(&self.right_items)
            .chain(self.placed.iter().map(|(_, item)| item))
        {
            item.set_active_pane_item(active_pane_item.as_deref(), window, cx);
        }
    }
}

impl<T: StatusItemView> StatusItemViewHandle for Entity<T> {
    fn to_any(&self) -> AnyView {
        self.clone().into()
    }

    fn set_active_pane_item(
        &self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.update(cx, |this, cx| {
            this.set_active_pane_item(active_pane_item, window, cx)
        });
    }

    fn item_type(&self) -> TypeId {
        TypeId::of::<T>()
    }

    fn hide_setting(&self, cx: &App) -> Option<HideStatusItem> {
        self.read(cx).hide_setting(cx)
    }

    fn is_shown(&self, cx: &App) -> bool {
        self.read(cx).is_shown(cx)
    }
}

impl From<&dyn StatusItemViewHandle> for AnyView {
    fn from(val: &dyn StatusItemViewHandle) -> Self {
        val.to_any()
    }
}
