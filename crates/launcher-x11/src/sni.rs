// SPDX-License-Identifier: AGPL-3.0-only

//! Freedesktop StatusNotifierItem (`org.kde.StatusNotifierItem`) and DBusMenu
//! (`com.canonical.dbusmenu`) tray backend over [`crate::dbus`].

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;
use core::ffi::c_int;
use core::sync::atomic::{AtomicU32, Ordering};

use rgy_launcher::text::Text;

use crate::dbus::{self, Encoder, Message};
use crate::mark;
use crate::types::Event;

/// The object path of the StatusNotifierItem.
pub const ITEM_PATH: &str = "/StatusNotifierItem";
/// The object path of the DBusMenu.
pub const MENU_PATH: &str = "/MenuBar";
/// The StatusNotifierItem interface name.
pub const SNI_INTERFACE: &str = "org.kde.StatusNotifierItem";
/// The DBusMenu interface name.
pub const MENU_INTERFACE: &str = "com.canonical.dbusmenu";
/// The watcher service the icon registers with.
pub const WATCHER_NAME: &str = "org.kde.StatusNotifierWatcher";
/// The watcher's object path.
pub const WATCHER_PATH: &str = "/StatusNotifierWatcher";
/// The watcher's D-Bus interface.
pub const WATCHER_INTERFACE: &str = "org.kde.StatusNotifierWatcher";

/// The root of the DBusMenu tree.
pub const ITEM_ROOT: i32 = 0;
/// The disabled title row (`rgy`).
pub const ITEM_TITLE: i32 = 1;
/// Open the launcher.
pub const ITEM_SEARCH: i32 = 2;
/// Open the settings panel.
pub const ITEM_SETTINGS: i32 = 3;
/// Open `settings.json` in the system editor.
pub const ITEM_EDIT_JSON: i32 = 4;
/// End the launcher.
pub const ITEM_QUIT: i32 = 5;

const ERROR_UNKNOWN_METHOD: &str = "org.freedesktop.DBus.Error.UnknownMethod";
const ERROR_UNKNOWN_OBJECT: &str = "org.freedesktop.DBus.Error.UnknownObject";
const ERROR_UNKNOWN_INTERFACE: &str = "org.freedesktop.DBus.Error.UnknownInterface";
const ERROR_UNKNOWN_PROPERTY: &str = "org.freedesktop.DBus.Error.UnknownProperty";
const ERROR_INVALID_ARGS: &str = "org.freedesktop.DBus.Error.InvalidArgs";
const ERROR_PROPERTY_READ_ONLY: &str = "org.freedesktop.DBus.Error.PropertyReadOnly";

const MACHINE_ID: &str = "00000000000000000000000000000000";
/// `DBUS_NAME_FLAG_DO_NOT_QUEUE`: claim the SNI bus name immediately or fail cleanly.
const DBUS_NAME_FLAG_DO_NOT_QUEUE: u32 = 0x04;
/// `DBUS_REQUEST_NAME_REPLY_PRIMARY_OWNER` / `ALREADY_OWNER`.
const DBUS_NAME_PRIMARY_OWNER: u32 = 1;
const DBUS_NAME_ALREADY_OWNER: u32 = 4;
const WATCHER_MATCH_RULE: &str = "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0='org.kde.StatusNotifierWatcher'";

static NEXT_SNI_INSTANCE: AtomicU32 = AtomicU32::new(1);

fn is_watcher_absent_error(reason: &str) -> bool {
    reason.contains("org.freedesktop.DBus.Error.ServiceUnknown")
        || reason.contains("org.freedesktop.DBus.Error.NameHasNoOwner")
}

/// Map a DBusMenu item ID to its launcher event (`None` for the disabled title).
pub fn menu_event_for(id: i32) -> Option<Event> {
    match id {
        ITEM_SEARCH => Some(Event::Show),
        ITEM_SETTINGS => Some(Event::Settings),
        ITEM_EDIT_JSON => Some(Event::OpenSettingsJson),
        ITEM_QUIT => Some(Event::Quit),
        _ => None,
    }
}

/// ARGB32 network-byte-order pixmap for `IconPixmap`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixmap {
    width: i32,
    height: i32,
    argb: Vec<u8>,
}

/// Convert the BGRA magnifier icon into a freedesktop ARGB32 `IconPixmap`.
pub fn pixmap(size: i32) -> Pixmap {
    let pixels = mark::magnifier(size);
    let mut argb = Vec::with_capacity(pixels.colour.len());
    for pixel in pixels.colour.as_chunks::<4>().0 {
        argb.extend_from_slice(&[pixel[3], pixel[2], pixel[1], pixel[0]]);
    }
    Pixmap {
        width: pixels.size,
        height: pixels.size,
        argb,
    }
}

/// The five tray words, copied out of the product's [`Text`] table.
#[derive(Debug, Clone, PartialEq, Eq)]
struct MenuLabels {
    title: String,
    search: String,
    settings: String,
    edit_json: String,
    quit: String,
}

impl MenuLabels {
    fn from_text(text: &Text) -> MenuLabels {
        MenuLabels {
            title: text.tray_title.to_string(),
            search: text.tray_search.to_string(),
            settings: text.tray_settings.to_string(),
            edit_json: text.tray_edit_json.to_string(),
            quit: text.tray_quit.to_string(),
        }
    }
}

/// A property value ready to be written as a D-Bus variant.
#[derive(Debug, Clone, PartialEq, Eq)]
enum PropValue {
    Str(String),
    Bool(bool),
    I32(i32),
    U32(u32),
    ObjectPath(String),
    Pixmaps(Vec<Pixmap>),
    ToolTip {
        icon_name: String,
        pixmaps: Vec<Pixmap>,
        title: String,
        description: String,
    },
}

impl PropValue {
    fn signature(&self) -> &'static str {
        match self {
            PropValue::Str(_) => "s",
            PropValue::Bool(_) => "b",
            PropValue::I32(_) => "i",
            PropValue::U32(_) => "u",
            PropValue::ObjectPath(_) => "o",
            PropValue::Pixmaps(_) => "a(iiay)",
            PropValue::ToolTip { .. } => "(sa(iiay)ss)",
        }
    }

    fn encode(&self, encoder: &mut Encoder) {
        match self {
            PropValue::Str(text) => encoder.string(text),
            PropValue::Bool(value) => encoder.bool(*value),
            PropValue::I32(value) => encoder.i32(*value),
            PropValue::U32(value) => encoder.u32(*value),
            PropValue::ObjectPath(path) => encoder.object_path(path),
            PropValue::Pixmaps(pixmaps) => encode_pixmaps(encoder, pixmaps),
            PropValue::ToolTip {
                icon_name,
                pixmaps,
                title,
                description,
            } => encoder.structure(|encoder| {
                encoder.string(icon_name);
                encode_pixmaps(encoder, pixmaps);
                encoder.string(title);
                encoder.string(description);
            }),
        }
    }
}

fn encode_pixmaps(encoder: &mut Encoder, pixmaps: &[Pixmap]) {
    encoder.array(8, |encoder| {
        for pixmap in pixmaps {
            encoder.structure(|encoder| {
                encoder.i32(pixmap.width);
                encoder.i32(pixmap.height);
                encoder.array(1, |encoder| {
                    for byte in &pixmap.argb {
                        encoder.u8(*byte);
                    }
                });
            });
        }
    });
}

fn sni_properties(
    title: &str,
    tip: &str,
    pixmaps: &[Pixmap],
    tooltip_pixmaps: &[Pixmap],
) -> Vec<(&'static str, PropValue)> {
    vec![
        ("Category", PropValue::Str("ApplicationStatus".to_string())),
        ("Id", PropValue::Str("rgxy".to_string())),
        ("Title", PropValue::Str(title.to_string())),
        ("Status", PropValue::Str("Active".to_string())),
        ("WindowId", PropValue::I32(0)),
        ("IconThemePath", PropValue::Str(String::new())),
        ("Menu", PropValue::ObjectPath(MENU_PATH.to_string())),
        ("ItemIsMenu", PropValue::Bool(false)),
        ("IconName", PropValue::Str(String::new())),
        ("IconPixmap", PropValue::Pixmaps(pixmaps.to_vec())),
        ("AttentionIconName", PropValue::Str(String::new())),
        ("AttentionIconPixmap", PropValue::Pixmaps(Vec::new())),
        ("AttentionMovieName", PropValue::Str(String::new())),
        ("OverlayIconName", PropValue::Str(String::new())),
        ("OverlayIconPixmap", PropValue::Pixmaps(Vec::new())),
        (
            "ToolTip",
            PropValue::ToolTip {
                icon_name: String::new(),
                pixmaps: tooltip_pixmaps.to_vec(),
                title: title.to_string(),
                description: tip.to_string(),
            },
        ),
    ]
}

fn menu_properties() -> Vec<(&'static str, PropValue)> {
    vec![
        ("Version", PropValue::U32(3)),
        ("TextDirection", PropValue::Str("ltr".to_string())),
        ("Status", PropValue::Str("normal".to_string())),
    ]
}

fn wanted(filter: Option<&[String]>, name: &str) -> bool {
    match filter {
        None => true,
        Some(names) => names.iter().any(|wanted| wanted == name),
    }
}

fn encode_props_dict(
    encoder: &mut Encoder,
    props: &[(&'static str, PropValue)],
    filter: Option<&[String]>,
) {
    encoder.array(8, |encoder| {
        for (name, value) in props {
            if !wanted(filter, name) {
                continue;
            }
            encoder.structure(|encoder| {
                encoder.string(name);
                encoder.variant(value.signature(), |encoder| value.encode(encoder));
            });
        }
    });
}

/// One DBusMenu row.
#[derive(Debug, Clone, PartialEq)]
struct MenuEntry {
    id: i32,
    props: Vec<(&'static str, PropValue)>,
    children: Vec<i32>,
}

fn menu_entry(id: i32, label: &str, enabled: bool, children: Vec<i32>) -> MenuEntry {
    let mut props = vec![
        ("label", PropValue::Str(label.to_string())),
        ("enabled", PropValue::Bool(enabled)),
        ("visible", PropValue::Bool(true)),
    ];
    if !children.is_empty() {
        props.push(("children-display", PropValue::Str("submenu".to_string())));
    }
    MenuEntry {
        id,
        props,
        children,
    }
}

fn menu_entries(labels: &MenuLabels) -> Vec<MenuEntry> {
    vec![
        menu_entry(
            ITEM_ROOT,
            "",
            true,
            vec![
                ITEM_TITLE,
                ITEM_SEARCH,
                ITEM_SETTINGS,
                ITEM_EDIT_JSON,
                ITEM_QUIT,
            ],
        ),
        menu_entry(ITEM_TITLE, &labels.title, false, Vec::new()),
        menu_entry(ITEM_SEARCH, &labels.search, true, Vec::new()),
        menu_entry(ITEM_SETTINGS, &labels.settings, true, Vec::new()),
        menu_entry(ITEM_EDIT_JSON, &labels.edit_json, true, Vec::new()),
        menu_entry(ITEM_QUIT, &labels.quit, true, Vec::new()),
    ]
}

/// Encode one `(ia{sv}av)` layout item, recursing while `depth` allows.
fn encode_layout_entry(
    encoder: &mut Encoder,
    entries: &[MenuEntry],
    id: i32,
    depth: i32,
    filter: Option<&[String]>,
) {
    let Some(entry) = entries.iter().find(|entry| entry.id == id) else {
        return;
    };
    let child_depth = if depth < 0 { depth } else { depth - 1 };
    let recurse = depth != 0;
    encoder.structure(|encoder| {
        encoder.i32(entry.id);
        encode_props_dict(encoder, &entry.props, filter);
        encoder.array(1, |encoder| {
            if recurse {
                for child in &entry.children {
                    encoder.variant("(ia{sv}av)", |encoder| {
                        encode_layout_entry(encoder, entries, *child, child_depth, filter)
                    });
                }
            }
        });
    });
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ObjectKind {
    Item,
    Menu,
}

/// The live StatusNotifierItem tray connection.
pub struct SniTray {
    conn: dbus::Connection,
    service_name: String,
    labels: MenuLabels,
    title: String,
    tip: String,
    pixmaps: Vec<Pixmap>,
    tooltip_pixmaps: Vec<Pixmap>,
    revision: u32,
    activation_token: String,
    pending_events: Vec<Event>,
    registered: bool,
}

impl SniTray {
    /// Connect to the session bus and register with `StatusNotifierWatcher`.
    ///
    /// When `allow_deferred_watcher` is `true` and the session bus is live but
    /// `org.kde.StatusNotifierWatcher` has not yet claimed its name (common at
    /// KDE Plasma login when XDG autostart runs concurrently with `kded6`), keep
    /// the connection alive and auto-register upon `NameOwnerChanged`.
    pub fn connect(text: &Text, allow_deferred_watcher: bool) -> Result<SniTray, String> {
        let mut conn = dbus::Connection::connect_session().map_err(|e| e.to_string())?;
        let unique = conn.hello().map_err(|e| e.to_string())?;
        let pid = unsafe { crate::x::getpid() }.max(1);
        let seq = NEXT_SNI_INSTANCE.fetch_add(1, Ordering::Relaxed);
        let well_known = format!("org.kde.StatusNotifierItem-{pid}-{seq}");
        let service_name = match conn.request_name(&well_known, DBUS_NAME_FLAG_DO_NOT_QUEUE) {
            Ok(DBUS_NAME_PRIMARY_OWNER | DBUS_NAME_ALREADY_OWNER) => well_known,
            _ => unique.as_str().to_string(),
        };
        let _ = conn.add_match(WATCHER_MATCH_RULE);

        let mut tray = SniTray {
            conn,
            service_name,
            labels: MenuLabels::from_text(text),
            title: text.tray_title.to_string(),
            tip: text.tray_tip.to_string(),
            pixmaps: vec![pixmap(16), pixmap(22), pixmap(24), pixmap(32), pixmap(48)],
            tooltip_pixmaps: vec![pixmap(22), pixmap(32)],
            revision: 1,
            activation_token: String::new(),
            pending_events: Vec::new(),
            registered: false,
        };
        match tray.register_blocking() {
            Ok(()) => {
                tray.registered = true;
            }
            Err(reason) if allow_deferred_watcher && is_watcher_absent_error(reason.as_str()) => {
                tray.registered = false;
            }
            Err(reason) => {
                return Err(format!(
                    "the StatusNotifierWatcher refused the icon: {reason}"
                ));
            }
        }
        let mut events = Vec::new();
        tray.drain_messages(&mut events);
        tray.pending_events.extend(events);
        Ok(tray)
    }

    fn register_blocking(&mut self) -> Result<(), dbus::Error> {
        let service = self.service_name.clone();
        let labels = self.labels.clone();
        let title = self.title.clone();
        let tip = self.tip.clone();
        let pixmaps = self.pixmaps.clone();
        let tooltip_pixmaps = self.tooltip_pixmaps.clone();
        let revision = self.revision;
        let mut activation_token = String::new();
        let mut events = Vec::new();
        let result = self.conn.register_status_notifier_item_with(
            WATCHER_NAME,
            WATCHER_PATH,
            WATCHER_INTERFACE,
            &service,
            |conn, raw| {
                if let Ok(Some((msg, _))) = dbus::parse_message(raw) {
                    let mut temp = SniTray {
                        conn: dbus::Connection::over_borrowed_placeholder(),
                        service_name: String::new(),
                        labels: labels.clone(),
                        title: title.clone(),
                        tip: tip.clone(),
                        pixmaps: pixmaps.clone(),
                        tooltip_pixmaps: tooltip_pixmaps.clone(),
                        revision,
                        activation_token: String::new(),
                        pending_events: Vec::new(),
                        registered: true,
                    };
                    core::mem::swap(&mut temp.conn, conn);
                    temp.handle_message(&msg, &mut events);
                    if !temp.activation_token.is_empty() {
                        activation_token = temp.activation_token.clone();
                    }
                    core::mem::swap(&mut temp.conn, conn);
                }
            },
        );
        if !activation_token.is_empty() {
            self.activation_token = activation_token;
        }
        self.pending_events.extend(events);
        result
    }

    /// Whether this connection has already registered with a running `StatusNotifierWatcher`.
    pub fn is_registered(&self) -> bool {
        self.registered
    }

    /// The socket descriptor to poll for incoming calls, or `-1` when the
    /// connection is closed.
    pub fn fd(&self) -> c_int {
        self.conn.fd()
    }

    /// Read and answer every complete message available from the bus.
    pub fn read_events(&mut self) -> Vec<Event> {
        let mut events = core::mem::take(&mut self.pending_events);
        self.drain_messages(&mut events);
        loop {
            if self.conn.is_dead() {
                return events;
            }
            match self.conn.read_chunk() {
                Ok(true) => self.drain_messages(&mut events),
                Ok(false) => break,
                Err(_) => {
                    self.conn.mark_dead();
                    break;
                }
            }
        }
        events
    }

    fn drain_messages(&mut self, events: &mut Vec<Event>) {
        let mut buf = [0u8; 16384];
        while let Ok(Some(len)) = self.conn.take_message_into(&mut buf) {
            if let Ok(Some((message, _))) = dbus::parse_message(&buf[..len]) {
                self.handle_message(&message, events);
            }
        }
    }

    /// Change the tooltip the host shows over the icon.
    pub fn set_tip(&mut self, tip: &str) {
        if self.tip == tip {
            return;
        }
        self.tip = tip.to_string();
        if self
            .conn
            .send_signal(ITEM_PATH, SNI_INTERFACE, "NewToolTip", "", |_| {})
            .is_err()
        {
            self.conn.mark_dead();
        }
    }

    /// Change the language's menu words and tooltip.
    pub fn set_text(&mut self, text: &Text) {
        let labels = MenuLabels::from_text(text);
        let title = text.tray_title.to_string();
        let title_changed = title != self.title;
        let labels_changed = labels != self.labels;
        self.title = title;
        self.labels = labels;
        if title_changed
            && self
                .conn
                .send_signal(ITEM_PATH, SNI_INTERFACE, "NewTitle", "", |_| {})
                .is_err()
        {
            self.conn.mark_dead();
        }
        self.set_tip(text.tray_tip);
        if labels_changed {
            self.revision = self.revision.wrapping_add(1);
            if self.revision == 0 {
                self.revision = 1;
            }
            let revision = self.revision;
            if self
                .conn
                .send_signal(
                    MENU_PATH,
                    MENU_INTERFACE,
                    "LayoutUpdated",
                    "ui",
                    |encoder| {
                        encoder.u32(revision);
                        encoder.i32(ITEM_ROOT);
                    },
                )
                .is_err()
            {
                self.conn.mark_dead();
            }
        }
    }

    fn reply(&mut self, call: &Message, signature: &str, body: impl FnOnce(&mut Encoder)) {
        if !call.expects_reply() {
            return;
        }
        if self.conn.send_reply(call, signature, body).is_err() {
            self.conn.mark_dead();
        }
    }

    fn reply_error(&mut self, call: &Message, name: &str, text: &str) {
        if !call.expects_reply() {
            return;
        }
        if self.conn.send_error(call, name, text).is_err() {
            self.conn.mark_dead();
        }
    }

    fn handle_message(&mut self, message: &Message, events: &mut Vec<Event>) {
        if message.kind == dbus::SIGNAL {
            if message.interface == Some("org.freedesktop.DBus")
                && message.member == Some("NameOwnerChanged")
            {
                let mut r = message.reader();
                if let (Ok(name), Ok(_old_owner), Ok(new_owner)) =
                    (r.string(), r.string(), r.string())
                    && name == WATCHER_NAME
                {
                    if new_owner.is_empty() {
                        self.registered = false;
                    } else if !self.service_name.is_empty() {
                        if self
                            .conn
                            .send_register_status_notifier_item(
                                WATCHER_NAME,
                                WATCHER_PATH,
                                WATCHER_INTERFACE,
                                &self.service_name,
                            )
                            .is_ok()
                        {
                            self.registered = true;
                        } else {
                            self.conn.mark_dead();
                        }
                    }
                }
            }
            return;
        }
        if message.kind != dbus::METHOD_CALL {
            return;
        }
        let path = message.path.unwrap_or("");
        let interface = message.interface.unwrap_or("");
        let member = message.member.unwrap_or("");
        match path {
            ITEM_PATH => self.handle_item_call(message, interface, member, events),
            MENU_PATH => self.handle_menu_call(message, interface, member, events),
            _ => self.reply_error(
                message,
                ERROR_UNKNOWN_OBJECT,
                &format!("no object at {path}"),
            ),
        }
    }

    fn handle_common(
        &mut self,
        message: &Message,
        interface: &str,
        member: &str,
        path: &str,
    ) -> bool {
        match interface {
            "org.freedesktop.DBus.Peer" => {
                match member {
                    "Ping" => self.reply(message, "", |_| {}),
                    "GetMachineId" => self.reply(message, "s", |encoder| {
                        encoder.string(MACHINE_ID);
                    }),
                    _ => self.reply_error(
                        message,
                        ERROR_UNKNOWN_METHOD,
                        &format!("unknown method {member}"),
                    ),
                }
                true
            }
            "org.freedesktop.DBus.Introspectable" => {
                if member == "Introspect" {
                    let xml = introspect_xml(path);
                    self.reply(message, "s", |encoder| encoder.string(xml));
                } else {
                    self.reply_error(
                        message,
                        ERROR_UNKNOWN_METHOD,
                        &format!("unknown method {member}"),
                    );
                }
                true
            }
            _ => false,
        }
    }

    fn handle_properties(&mut self, message: &Message, member: &str, kind: ObjectKind) {
        let mut r = message.reader();
        let (interface_name, props) = match kind {
            ObjectKind::Item => (
                SNI_INTERFACE,
                sni_properties(&self.title, &self.tip, &self.pixmaps, &self.tooltip_pixmaps),
            ),
            ObjectKind::Menu => (MENU_INTERFACE, menu_properties()),
        };
        match member {
            "Get" => {
                let (Ok(interface), Ok(name)) = (r.string(), r.string()) else {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "Properties.Get takes two strings",
                    );
                    return;
                };
                if !interface.is_empty() && interface != interface_name {
                    self.reply_error(
                        message,
                        ERROR_UNKNOWN_INTERFACE,
                        &format!("no interface {interface}"),
                    );
                    return;
                }
                let Some(prop) = props
                    .iter()
                    .find(|(candidate, _)| *candidate == name)
                    .map(|(_, value)| value)
                else {
                    self.reply_error(
                        message,
                        ERROR_UNKNOWN_PROPERTY,
                        &format!("no property {name}"),
                    );
                    return;
                };
                self.reply(message, "v", |encoder| {
                    encoder.variant(prop.signature(), |encoder| prop.encode(encoder));
                });
            }
            "GetAll" => {
                let Ok(interface) = r.string() else {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "Properties.GetAll takes one string",
                    );
                    return;
                };
                if !interface.is_empty() && interface != interface_name {
                    self.reply_error(
                        message,
                        ERROR_UNKNOWN_INTERFACE,
                        &format!("no interface {interface}"),
                    );
                    return;
                }
                self.reply(message, "a{sv}", |encoder| {
                    encode_props_dict(encoder, &props, None);
                });
            }
            "Set" => {
                let (Ok(interface), Ok(name)) = (r.string(), r.string()) else {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "Properties.Set takes two strings and a variant",
                    );
                    return;
                };
                if r.skip_variant().is_err() {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "Properties.Set value must be a variant",
                    );
                    return;
                }
                if !interface.is_empty() && interface != interface_name {
                    self.reply_error(
                        message,
                        ERROR_UNKNOWN_INTERFACE,
                        &format!("no interface {interface}"),
                    );
                    return;
                }
                if props.iter().any(|(candidate, _)| *candidate == name) {
                    self.reply_error(
                        message,
                        ERROR_PROPERTY_READ_ONLY,
                        &format!("property {name} is read-only"),
                    );
                } else {
                    self.reply_error(
                        message,
                        ERROR_UNKNOWN_PROPERTY,
                        &format!("no property {name}"),
                    );
                }
            }
            _ => self.reply_error(
                message,
                ERROR_UNKNOWN_METHOD,
                &format!("unknown Properties method {member}"),
            ),
        }
    }

    fn handle_item_call(
        &mut self,
        message: &Message,
        interface: &str,
        member: &str,
        events: &mut Vec<Event>,
    ) {
        if self.handle_common(message, interface, member, ITEM_PATH) {
            return;
        }
        if interface == "org.freedesktop.DBus.Properties" {
            self.handle_properties(message, member, ObjectKind::Item);
            return;
        }
        if !interface.is_empty() && interface != SNI_INTERFACE {
            self.reply_error(
                message,
                ERROR_UNKNOWN_INTERFACE,
                &format!("no interface {interface}"),
            );
            return;
        }
        let mut r = message.reader();
        match member {
            "Activate" | "SecondaryActivate" | "ContextMenu" => {
                if r.i32().is_err() || r.i32().is_err() {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "expected two int32 coordinates",
                    );
                    return;
                }
                if member != "ContextMenu" {
                    events.push(Event::Show);
                }
                self.reply(message, "", |_| {});
            }
            "ProvideXdgActivationToken" => {
                let Ok(token) = r.string() else {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "expected an activation token string",
                    );
                    return;
                };
                self.activation_token = token.to_string();
                crate::runtime::set_wayland_incoming_activation_token(token);
                self.reply(message, "", |_| {});
            }
            "Scroll" => {
                if r.i32().is_err() || r.string().is_err() {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "expected a delta and an orientation",
                    );
                    return;
                }
                self.reply(message, "", |_| {});
            }
            _ => self.reply_error(
                message,
                ERROR_UNKNOWN_METHOD,
                &format!("unknown StatusNotifierItem method {member}"),
            ),
        }
    }

    fn handle_menu_call(
        &mut self,
        message: &Message,
        interface: &str,
        member: &str,
        events: &mut Vec<Event>,
    ) {
        if self.handle_common(message, interface, member, MENU_PATH) {
            return;
        }
        if interface == "org.freedesktop.DBus.Properties" {
            self.handle_properties(message, member, ObjectKind::Menu);
            return;
        }
        if !interface.is_empty() && interface != MENU_INTERFACE {
            self.reply_error(
                message,
                ERROR_UNKNOWN_INTERFACE,
                &format!("no interface {interface}"),
            );
            return;
        }
        let mut r = message.reader();
        match member {
            "GetLayout" => {
                let mut name_slots = [""; 32];
                let (Ok(parent), Ok(depth), Ok(n_names)) =
                    (r.i32(), r.i32(), r.strings(&mut name_slots))
                else {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "GetLayout takes two int32s and a string array",
                    );
                    return;
                };
                let names: Vec<String> = name_slots[..n_names]
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect();
                let entries = menu_entries(&self.labels);
                if !entries.iter().any(|entry| entry.id == parent) {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        &format!("no menu item {parent}"),
                    );
                    return;
                }
                let revision = self.revision;
                let filter = if names.is_empty() {
                    None
                } else {
                    Some(names.as_slice())
                };
                self.reply(message, "u(ia{sv}av)", |encoder| {
                    encoder.u32(revision);
                    encode_layout_entry(encoder, &entries, parent, depth, filter);
                });
            }
            "GetGroupProperties" => {
                let mut id_slots = [0i32; 32];
                let mut name_slots = [""; 32];
                let (Ok(n_ids), Ok(n_names)) = (r.ints(&mut id_slots), r.strings(&mut name_slots))
                else {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "GetGroupProperties takes an int32 array and a string array",
                    );
                    return;
                };
                let entries = menu_entries(&self.labels);
                let selected: Vec<i32> = if n_ids == 0 {
                    entries.iter().map(|entry| entry.id).collect()
                } else {
                    id_slots[..n_ids].to_vec()
                };
                let names: Vec<String> = name_slots[..n_names]
                    .iter()
                    .map(|s| (*s).to_string())
                    .collect();
                let filter = if names.is_empty() {
                    None
                } else {
                    Some(names.as_slice())
                };
                self.reply(message, "a(ia{sv})", |encoder| {
                    encoder.array(8, |encoder| {
                        for id in &selected {
                            if let Some(entry) = entries.iter().find(|entry| entry.id == *id) {
                                encoder.structure(|encoder| {
                                    encoder.i32(entry.id);
                                    encode_props_dict(encoder, &entry.props, filter);
                                });
                            }
                        }
                    });
                });
            }
            "GetProperty" => {
                let (Ok(id), Ok(name)) = (r.i32(), r.string()) else {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "GetProperty takes an int32 and a string",
                    );
                    return;
                };
                let entries = menu_entries(&self.labels);
                let Some(prop) = entries
                    .iter()
                    .find(|entry| entry.id == id)
                    .and_then(|entry| {
                        entry
                            .props
                            .iter()
                            .find(|(candidate, _)| *candidate == name)
                            .map(|(_, value)| value)
                    })
                else {
                    self.reply_error(
                        message,
                        ERROR_UNKNOWN_PROPERTY,
                        &format!("no property {name} on item {id}"),
                    );
                    return;
                };
                self.reply(message, "v", |encoder| {
                    encoder.variant(prop.signature(), |encoder| prop.encode(encoder));
                });
            }
            "Event" => {
                let (Ok(id), Ok(event_id), Ok(()), Ok(timestamp)) =
                    (r.i32(), r.string(), r.skip_variant(), r.u32())
                else {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "Event takes an id, an event id, a variant and a timestamp",
                    );
                    return;
                };
                let _ = timestamp;
                if event_id == "clicked"
                    && let Some(event) = menu_event_for(id)
                {
                    events.push(event);
                }
                self.reply(message, "", |_| {});
            }
            "AboutToShow" => {
                if r.i32().is_err() {
                    self.reply_error(message, ERROR_INVALID_ARGS, "AboutToShow takes one int32");
                    return;
                }
                self.reply(message, "b", |encoder| encoder.bool(false));
            }
            "AboutToShowGroup" => {
                let mut id_slots = [0i32; 32];
                if r.ints(&mut id_slots).is_err() {
                    self.reply_error(
                        message,
                        ERROR_INVALID_ARGS,
                        "AboutToShowGroup takes an int32 array",
                    );
                    return;
                }
                self.reply(message, "ai", |encoder| {
                    encoder.array(4, |_| {});
                });
            }
            _ => self.reply_error(
                message,
                ERROR_UNKNOWN_METHOD,
                &format!("unknown DBusMenu method {member}"),
            ),
        }
    }
}

fn introspect_xml(path: &str) -> &'static str {
    if path == MENU_PATH {
        MENU_XML
    } else {
        ITEM_XML
    }
}

const ITEM_XML: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.freedesktop.DBus.Introspectable">
    <method name="Introspect"><arg type="s" direction="out"/></method>
  </interface>
  <interface name="org.freedesktop.DBus.Peer">
    <method name="Ping"/>
    <method name="GetMachineId"><arg type="s" direction="out"/></method>
  </interface>
  <interface name="org.freedesktop.DBus.Properties">
    <method name="Get"><arg name="interface_name" type="s" direction="in"/><arg name="property_name" type="s" direction="in"/><arg type="v" direction="out"/></method>
    <method name="GetAll"><arg name="interface_name" type="s" direction="in"/><arg type="a{sv}" direction="out"/></method>
    <method name="Set"><arg name="interface_name" type="s" direction="in"/><arg name="property_name" type="s" direction="in"/><arg name="value" type="v" direction="in"/></method>
    <signal name="PropertiesChanged"><arg name="interface_name" type="s"/><arg name="changed_properties" type="a{sv}"/><arg name="invalidated_properties" type="as"/></signal>
  </interface>
  <interface name="org.kde.StatusNotifierItem">
    <method name="Activate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
    <method name="SecondaryActivate"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
    <method name="ContextMenu"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
    <method name="ProvideXdgActivationToken"><arg type="s" direction="in"/></method>
    <method name="Scroll"><arg type="i" direction="in"/><arg type="s" direction="in"/></method>
    <property name="Category" type="s" access="read"/>
    <property name="Id" type="s" access="read"/>
    <property name="Title" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
    <property name="WindowId" type="i" access="read"/>
    <property name="IconThemePath" type="s" access="read"/>
    <property name="Menu" type="o" access="read"/>
    <property name="ItemIsMenu" type="b" access="read"/>
    <property name="IconName" type="s" access="read"/>
    <property name="IconPixmap" type="a(iiay)" access="read"/>
    <property name="AttentionIconName" type="s" access="read"/>
    <property name="AttentionIconPixmap" type="a(iiay)" access="read"/>
    <property name="AttentionMovieName" type="s" access="read"/>
    <property name="OverlayIconName" type="s" access="read"/>
    <property name="OverlayIconPixmap" type="a(iiay)" access="read"/>
    <property name="ToolTip" type="(sa(iiay)ss)" access="read"/>
    <signal name="NewTitle"/>
    <signal name="NewIcon"/>
    <signal name="NewAttentionIcon"/>
    <signal name="NewOverlayIcon"/>
    <signal name="NewMenu"/>
    <signal name="NewToolTip"/>
    <signal name="NewStatus"><arg type="s"/></signal>
  </interface>
</node>
"#;

const MENU_XML: &str = r#"<!DOCTYPE node PUBLIC "-//freedesktop//DTD D-BUS Object Introspection 1.0//EN" "http://www.freedesktop.org/standards/dbus/1.0/introspect.dtd">
<node>
  <interface name="org.freedesktop.DBus.Introspectable">
    <method name="Introspect"><arg type="s" direction="out"/></method>
  </interface>
  <interface name="org.freedesktop.DBus.Peer">
    <method name="Ping"/>
    <method name="GetMachineId"><arg type="s" direction="out"/></method>
  </interface>
  <interface name="org.freedesktop.DBus.Properties">
    <method name="Get"><arg name="interface_name" type="s" direction="in"/><arg name="property_name" type="s" direction="in"/><arg type="v" direction="out"/></method>
    <method name="GetAll"><arg name="interface_name" type="s" direction="in"/><arg type="a{sv}" direction="out"/></method>
    <method name="Set"><arg name="interface_name" type="s" direction="in"/><arg name="property_name" type="s" direction="in"/><arg name="value" type="v" direction="in"/></method>
    <signal name="PropertiesChanged"><arg name="interface_name" type="s"/><arg name="changed_properties" type="a{sv}"/><arg name="invalidated_properties" type="as"/></signal>
  </interface>
  <interface name="com.canonical.dbusmenu">
    <method name="GetLayout"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="as" direction="in"/><arg type="u" direction="out"/><arg type="(ia{sv}av)" direction="out"/></method>
    <method name="GetGroupProperties"><arg type="ai" direction="in"/><arg type="as" direction="in"/><arg type="a(ia{sv})" direction="out"/></method>
    <method name="GetProperty"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="out"/></method>
    <method name="Event"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="v" direction="in"/><arg type="u" direction="in"/></method>
    <method name="AboutToShow"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="AboutToShowGroup"><arg type="ai" direction="in"/><arg type="ai" direction="out"/></method>
    <signal name="ItemsPropertiesUpdated"><arg type="a(ia{sv})"/><arg type="a(ias)"/></signal>
    <signal name="LayoutUpdated"><arg type="u"/><arg type="i"/></signal>
    <signal name="ItemActivationRequested"><arg type="i"/><arg type="u"/></signal>
    <property name="Version" type="u" access="read"/>
    <property name="TextDirection" type="s" access="read"/>
    <property name="Status" type="s" access="read"/>
  </interface>
</node>
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::boxed::Box;
    use core::ffi::c_int;

    use rgy_launcher::text::Lang;

    use crate::x;

    fn english_labels() -> MenuLabels {
        MenuLabels::from_text(&Text::ENGLISH)
    }

    #[test]
    fn the_four_commands_map_and_the_title_does_not() {
        assert_eq!(menu_event_for(ITEM_TITLE), None);
        assert_eq!(menu_event_for(ITEM_ROOT), None);
        assert_eq!(menu_event_for(ITEM_SEARCH), Some(Event::Show));
        assert_eq!(menu_event_for(ITEM_SETTINGS), Some(Event::Settings));
        assert_eq!(
            menu_event_for(ITEM_EDIT_JSON),
            Some(Event::OpenSettingsJson)
        );
        assert_eq!(menu_event_for(ITEM_QUIT), Some(Event::Quit));
        assert_ne!(menu_event_for(ITEM_SEARCH), Some(Event::Toggle));
    }

    #[test]
    fn the_menu_is_the_same_five_rows_as_the_xembed_menu() {
        let labels = english_labels();
        let entries = menu_entries(&labels);
        assert_eq!(entries.len(), 6);
        let title = entries.iter().find(|e| e.id == ITEM_TITLE).unwrap();
        assert_eq!(title.children, Vec::<i32>::new());
        assert!(title.props.contains(&(
            "label",
            PropValue::Str(Text::ENGLISH.tray_title.to_string())
        )));
        assert!(title.props.contains(&("enabled", PropValue::Bool(false))));
        for (id, word) in [
            (ITEM_SEARCH, Text::ENGLISH.tray_search),
            (ITEM_SETTINGS, Text::ENGLISH.tray_settings),
            (ITEM_EDIT_JSON, Text::ENGLISH.tray_edit_json),
            (ITEM_QUIT, Text::ENGLISH.tray_quit),
        ] {
            let entry = entries.iter().find(|e| e.id == id).unwrap();
            assert!(
                entry
                    .props
                    .contains(&("label", PropValue::Str(word.to_string())))
            );
            assert!(entry.props.contains(&("enabled", PropValue::Bool(true))));
        }
        let root = entries.iter().find(|e| e.id == ITEM_ROOT).unwrap();
        assert_eq!(
            root.children,
            vec![
                ITEM_TITLE,
                ITEM_SEARCH,
                ITEM_SETTINGS,
                ITEM_EDIT_JSON,
                ITEM_QUIT
            ]
        );
    }

    #[test]
    fn the_pixmap_is_argb32_network_order_from_the_bgra_mark() {
        let pixels = mark::magnifier(16);
        let image = pixmap(16);
        assert_eq!(image.width, 16);
        assert_eq!(image.height, 16);
        assert_eq!(image.argb.len(), 16 * 16 * 4);
        let mut found = false;
        for (index, mark_pixel) in pixels.colour.as_chunks::<4>().0.iter().enumerate() {
            if mark_pixel[3] == 0 {
                continue;
            }
            let at = index * 4;
            assert_eq!(image.argb[at], mark_pixel[3], "alpha first");
            assert_eq!(image.argb[at + 1], mark_pixel[2], "red second");
            assert_eq!(image.argb[at + 2], mark_pixel[1], "green third");
            assert_eq!(image.argb[at + 3], mark_pixel[0], "blue last");
            found = true;
        }
        assert!(found, "the mark has opaque pixels");
    }

    #[test]
    fn the_layout_reply_encodes_the_five_items_with_their_labels() {
        let labels = english_labels();
        let entries = menu_entries(&labels);
        let mut buf = [0u8; 4096];
        let mut encoder = Encoder::new(&mut buf);
        encoder.u32(7);
        encode_layout_entry(&mut encoder, &entries, ITEM_ROOT, -1, None);
        let len = encoder.finish().unwrap();
        let mut r = dbus::Reader::new(&buf[..len]);
        assert_eq!(r.u32().unwrap(), 7);
        r.align(8).unwrap();
        assert_eq!(r.i32().unwrap(), ITEM_ROOT);
        let _props = r.array_body(8).unwrap();
        let children = r.array_body(1).unwrap();
        let mut cr = dbus::Reader::new(children);
        let mut count = 0usize;
        let mut saw_title_label = false;
        let mut saw_title_disabled = false;
        while cr.remaining() > 0 {
            let sig = cr.signature().unwrap();
            assert_eq!(sig, "(ia{sv}av)");
            cr.align(8).unwrap();
            let id = cr.i32().unwrap();
            let pbody = cr.array_body(8).unwrap();
            if id == ITEM_TITLE {
                let mut pr = dbus::Reader::new(pbody);
                while pr.remaining() > 0 {
                    pr.align(8).unwrap();
                    let k = pr.string().unwrap();
                    let vs = pr.signature().unwrap();
                    match (k, vs) {
                        ("label", "s") => {
                            saw_title_label = pr.string().unwrap() == "rgy";
                        }
                        ("enabled", "b") => {
                            saw_title_disabled = !pr.bool().unwrap();
                        }
                        _ => pr.skip_value(vs).unwrap(),
                    }
                }
            }
            let _sub = cr.array_body(1).unwrap();
            count += 1;
        }
        assert_eq!(count, 5);
        assert!(saw_title_label && saw_title_disabled);
    }

    #[test]
    fn depth_zero_omits_the_children_and_a_filter_keeps_only_named_properties() {
        let labels = english_labels();
        let entries = menu_entries(&labels);
        let mut buf = [0u8; 4096];
        let mut encoder = Encoder::new(&mut buf);
        encode_layout_entry(&mut encoder, &entries, ITEM_ROOT, 0, None);
        let len = encoder.finish().unwrap();
        let mut r = dbus::Reader::new(&buf[..len]);
        assert_eq!(r.i32().unwrap(), ITEM_ROOT);
        let _props = r.array_body(8).unwrap();
        let children = r.array_body(1).unwrap();
        assert!(children.is_empty(), "depth 0 has no children");

        let filter = vec!["label".to_string()];
        let mut buf = [0u8; 4096];
        let mut encoder = Encoder::new(&mut buf);
        encode_layout_entry(
            &mut encoder,
            &entries,
            ITEM_SEARCH,
            -1,
            Some(filter.as_slice()),
        );
        let len = encoder.finish().unwrap();
        assert!(len > 0);
        let mut r = dbus::Reader::new(&buf[..len]);
        assert_eq!(r.i32().unwrap(), ITEM_SEARCH);
        let pbody = r.array_body(8).unwrap();
        let mut pr = dbus::Reader::new(pbody);
        let mut count = 0usize;
        while pr.remaining() > 0 {
            pr.align(8).unwrap();
            let k = pr.string().unwrap();
            assert_eq!(k, "label");
            let vs = pr.signature().unwrap();
            pr.skip_value(vs).unwrap();
            count += 1;
        }
        assert_eq!(count, 1, "only the requested property is encoded");
    }

    #[test]
    fn tooltip_and_properties_encode_as_variants() {
        let pixmaps = vec![Pixmap {
            width: 1,
            height: 1,
            argb: vec![0xff, 0x5a, 0x96, 0xff],
        }];
        let props = sni_properties("rgy", "search", &pixmaps, &pixmaps);
        let tooltip = props
            .iter()
            .find(|(name, _)| *name == "ToolTip")
            .map(|(_, value)| value)
            .unwrap();
        let mut buf = [0u8; 4096];
        let mut encoder = Encoder::new(&mut buf);
        encoder.variant(tooltip.signature(), |encoder| tooltip.encode(encoder));
        let len = encoder.finish().unwrap();
        let mut r = dbus::Reader::new(&buf[..len]);
        assert_eq!(r.signature().unwrap(), "(sa(iiay)ss)");
        r.align(8).unwrap();
        assert_eq!(r.string().unwrap(), "");
        let pms = r.array_body(8).unwrap();
        assert!(!pms.is_empty());
        assert_eq!(r.string().unwrap(), "rgy");
        assert_eq!(r.string().unwrap(), "search");

        let mut buf = [0u8; 4096];
        let mut encoder = Encoder::new(&mut buf);
        encode_props_dict(&mut encoder, &props, None);
        let len = encoder.finish().unwrap();
        let mut r = dbus::Reader::new(&buf[..len]);
        let mut count = 0usize;
        let mut saw_id = false;
        let body = r.array_body(8).unwrap();
        let mut dr = dbus::Reader::new(body);
        while dr.remaining() > 0 {
            dr.align(8).unwrap();
            let k = dr.string().unwrap();
            let vs = dr.signature().unwrap();
            if k == "Id" {
                assert_eq!(vs, "s");
                saw_id = dr.string().unwrap() == "rgxy";
            } else {
                dr.skip_value(vs).unwrap();
            }
            count += 1;
        }
        assert_eq!(count, props.len());
        assert!(saw_id);
    }

    /// A tray of the test's own, with one end of a socket pair where the
    /// bus would be. The pair is made not to wait, as the bus's socket is
    /// once it is connected. It comes back with the tray: the tray's end
    /// is closed with the tray, and the other end is the host's.
    fn a_tray_and_its_host(text: &Text) -> (SniTray, c_int) {
        let mut pair: [c_int; 2] = [-1, -1];
        let made = unsafe {
            x::socketpair(
                x::AF_UNIX,
                x::SOCK_STREAM | x::SOCK_CLOEXEC | x::SOCK_NONBLOCK,
                0,
                pair.as_mut_ptr(),
            )
        };
        assert_eq!(made, 0, "the pair is made");
        let tray = SniTray {
            conn: dbus::Connection::over(pair[0]),
            service_name: "org.kde.StatusNotifierItem-1-1".to_string(),
            labels: MenuLabels::from_text(text),
            title: text.tray_title.to_string(),
            tip: text.tray_tip.to_string(),
            pixmaps: vec![pixmap(16), pixmap(22), pixmap(24), pixmap(32), pixmap(48)],
            tooltip_pixmaps: vec![pixmap(22), pixmap(32)],
            revision: 1,
            activation_token: String::new(),
            pending_events: Vec::new(),
            registered: true,
        };
        (tray, pair[1])
    }

    /// Fill `out` from `fd` — a socket that does not wait — by `deadline`.
    /// `None` when the other end closed, or the deadline passed first.
    fn read_whole_by(fd: c_int, out: &mut [u8], deadline: u64) -> Option<()> {
        let mut at = 0;
        while at < out.len() {
            // SAFETY: the rest of the slice is as long as it says.
            let n = unsafe { x::read(fd, out[at..].as_mut_ptr().cast(), out.len() - at) };
            if n > 0 {
                at += n as usize;
                continue;
            }
            let error = x::last_error();
            if n < 0 && error == x::EAGAIN && dbus::ready_by(fd, x::POLLIN, deadline) == Ok(true) {
                continue;
            }
            return None;
        }
        Some(())
    }

    /// One message as the host reads it: the sixteen bytes of the header,
    /// then exactly as many as it names, all of it inside a second.
    ///
    /// `None` when nothing came in time — a tray that wrote nothing is a
    /// tray that had nothing to send, and a read that waited for it would
    /// turn that into a hanging test.
    fn what_the_host_read(host: c_int) -> Option<Vec<u8>> {
        let deadline = x::monotonic_ms().saturating_add(1000);
        let mut head = [0u8; 16];
        read_whole_by(host, &mut head, deadline)?;
        let body = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let fields = u32::from_le_bytes([head[12], head[13], head[14], head[15]]) as usize;
        let mut bytes = head.to_vec();
        bytes.resize(16 + fields.div_ceil(8) * 8 + body, 0);
        read_whole_by(host, &mut bytes[16..], deadline)?;
        Some(bytes)
    }

    /// One call from the host, as the bus writes it.
    fn a_call(
        serial: u32,
        interface: &str,
        member: &str,
        body: impl FnOnce(&mut Encoder),
    ) -> Message<'static> {
        let mut bytes = [0u8; 256];
        let len = dbus::an_incoming_call(
            &mut bytes, serial, ":1.5", ITEM_PATH, interface, member, "s", body,
        )
        .unwrap();
        // The message borrows its bytes, so the bytes outlive the call.
        let bytes: &'static [u8] = Box::leak(Box::new(bytes[..len].to_vec()));
        let (message, used) = dbus::parse_message(bytes).unwrap().unwrap();
        assert_eq!(used, len);
        assert_eq!(message.sender, Some(":1.5"));
        message
    }

    /// What a `GetAll` reply carries: how many properties, and how many
    /// bytes the icons take inside `IconPixmap` and inside `ToolTip`.
    fn what_the_reply_carries(reply: &[u8]) -> (usize, [usize; 2]) {
        let (message, used) = dbus::parse_message(reply).unwrap().unwrap();
        assert_eq!(used, reply.len(), "one whole message");
        assert_eq!(message.kind, dbus::METHOD_RETURN);
        assert_eq!(message.reply_serial, Some(41));
        assert_eq!(message.destination, Some(":1.5"));
        assert_eq!(message.signature, Some("a{sv}"));
        let mut reader = message.reader();
        let body = reader.array_body(8).unwrap();
        let mut entries = dbus::Reader::new(body);
        let mut count = 0;
        let mut icons = [0usize; 2];
        while entries.remaining() > 0 {
            entries.align(8).unwrap();
            let name = entries.string().unwrap();
            let signature = entries.signature().unwrap();
            let before = entries.remaining();
            entries.skip_value(signature).unwrap();
            let index = match name {
                "IconPixmap" => Some(0),
                "ToolTip" => Some(1),
                _ => None,
            };
            if let Some(index) = index {
                assert_eq!(
                    signature,
                    if index == 0 {
                        "a(iiay)"
                    } else {
                        "(sa(iiay)ss)"
                    }
                );
                icons[index] = before - entries.remaining();
            }
            count += 1;
        }
        (count, icons)
    }

    /// The biggest reply the tray gives — every property, with the three
    /// icon sizes in it twice — reaches the host, in every language the
    /// product speaks.
    ///
    /// The tray answers `Properties.GetAll` from a fixed send buffer, and
    /// a reply that does not fit it is not sent at all: the encoder
    /// refuses, and the tray takes the refusal for a dead bus and stops
    /// reading its socket. The host asks for every property as soon as
    /// the icon is registered, so a tray whose answer did not fit stayed
    /// on the watcher's list and answered nothing from then on. MEASURED
    /// on the CachyOS box on 2026-12-25: the English reply is 17,408 bytes
    /// and `my`'s is 17,510, the buffer was 16,384, this test said `en:
    /// the tray closed its connection instead of answering`, and on a
    /// private `dbus-daemon` the host's four questions all timed out
    /// (`tools/tray_sni_probe.py`). The icons are 8,388 bytes inside
    /// `IconPixmap` and as much again inside `ToolTip`; the test reads
    /// them back from the socket, because a reply that carried no icons
    /// would fit any buffer and prove nothing.
    #[test]
    fn the_getall_reply_reaches_the_host_in_every_language() {
        let mut widest = (0usize, "");
        let mut icons = [0usize; 2];
        for lang in Lang::ALL {
            let (mut tray, host) = a_tray_and_its_host(lang.text());
            let call = a_call(41, "org.freedesktop.DBus.Properties", "GetAll", |encoder| {
                encoder.string(SNI_INTERFACE)
            });
            let mut events = Vec::new();
            tray.handle_message(&call, &mut events);
            let language = lang.code();
            let came = what_the_host_read(host);
            unsafe { x::close(host) };
            assert!(
                !tray.conn.is_dead(),
                "{}: the tray closed its connection instead of answering",
                language
            );
            let Some(reply) = came else {
                panic!("{language}: the host was sent nothing");
            };
            let (count, carried) = what_the_reply_carries(&reply);
            assert_eq!(count, 16, "{language}: every property");
            icons = carried;
            if reply.len() > widest.0 {
                widest = (reply.len(), language);
            }
        }
        assert_ne!(Lang::ALL.len(), 0);
        assert!(
            icons[0] > 18_000 && icons[1] > 5_000,
            "the icons travel in both properties: {icons:?}"
        );
        assert!(
            widest.0 <= dbus::send_room(),
            "the widest reply is {widest:?} and a reply has room to be {} bytes",
            dbus::send_room()
        );
    }

    #[test]
    fn watcher_name_owner_changed_reregisters_item_automatically() {
        let (mut tray, host) = a_tray_and_its_host(&Text::ENGLISH);
        tray.registered = false;

        let mut sig_buf = [0u8; 512];
        let mut enc = Encoder::new(&mut sig_buf);
        enc.u8(b'l');
        enc.u8(dbus::SIGNAL);
        enc.u8(dbus::FLAG_NO_REPLY_EXPECTED);
        enc.u8(1);
        enc.u32(0);
        enc.u32(19);
        let flen_at = enc.len();
        enc.u32(0);
        let fstart = enc.len();
        // PATH (1), INTERFACE (2), MEMBER (3), SIGNATURE (8)
        enc.align(8);
        enc.u8(1);
        enc.signature("o");
        enc.object_path("/org/freedesktop/DBus");
        enc.align(8);
        enc.u8(2);
        enc.signature("s");
        enc.string("org.freedesktop.DBus");
        enc.align(8);
        enc.u8(3);
        enc.signature("s");
        enc.string("NameOwnerChanged");
        enc.align(8);
        enc.u8(8);
        enc.signature("g");
        enc.signature("sss");
        let flen = (enc.len() - fstart) as u32;
        enc.align(8);
        let bstart = enc.len();
        enc.string(WATCHER_NAME);
        enc.string("");
        enc.string(":1.99");
        let blen = (enc.len() - bstart) as u32;
        let total = enc.finish().unwrap();
        sig_buf[4..8].copy_from_slice(&blen.to_le_bytes());
        sig_buf[flen_at..flen_at + 4].copy_from_slice(&flen.to_le_bytes());

        let (sig_msg, _) = dbus::parse_message(&sig_buf[..total]).unwrap().unwrap();
        let mut events = Vec::new();
        tray.handle_message(&sig_msg, &mut events);
        assert!(
            tray.is_registered(),
            "tray marks itself registered on watcher appearance"
        );

        let sent = what_the_host_read(host).expect("tray sent RegisterStatusNotifierItem");
        unsafe { x::close(host) };
        let (call, _) = dbus::parse_message(&sent).unwrap().unwrap();
        assert_eq!(call.kind, dbus::METHOD_CALL);
        assert_eq!(call.destination, Some(WATCHER_NAME));
        assert_eq!(call.member, Some("RegisterStatusNotifierItem"));
        assert_eq!(
            call.reader().string().unwrap(),
            "org.kde.StatusNotifierItem-1-1"
        );
    }

    #[test]
    fn reentrant_introspect_during_register_blocking_is_answered_without_deadlock() {
        let (mut tray, host) = a_tray_and_its_host(&Text::ENGLISH);
        let host_thread = std::thread::spawn(move || {
            let reg_bytes = what_the_host_read(host).expect("RegisterStatusNotifierItem call");
            let (reg_call, _) = dbus::parse_message(&reg_bytes).unwrap().unwrap();
            assert_eq!(reg_call.member, Some("RegisterStatusNotifierItem"));

            // Simulate a KDE/StatusNotifierWatcher synchronously introspecting /StatusNotifierItem
            // BEFORE returning from RegisterStatusNotifierItem.
            let mut probe = [0u8; 256];
            let plen = dbus::an_incoming_call(
                &mut probe,
                77,
                ":1.2",
                ITEM_PATH,
                "org.freedesktop.DBus.Introspectable",
                "Introspect",
                "",
                |_| {},
            )
            .unwrap();
            let written = unsafe { x::write(host, probe.as_ptr().cast(), plen) };
            assert_eq!(written as usize, plen);

            let introspect_reply = what_the_host_read(host).expect("re-entrant Introspect reply");
            let (imsg, _) = dbus::parse_message(&introspect_reply).unwrap().unwrap();
            assert_eq!(imsg.kind, dbus::METHOD_RETURN);
            assert_eq!(imsg.reply_serial, Some(77));
            assert!(
                imsg.reader()
                    .string()
                    .unwrap()
                    .contains("org.kde.StatusNotifierItem")
            );

            // Now send METHOD_RETURN for RegisterStatusNotifierItem.
            let mut ret = [0u8; 128];
            let mut enc = Encoder::new(&mut ret);
            enc.u8(b'l');
            enc.u8(dbus::METHOD_RETURN);
            enc.u8(0);
            enc.u8(1);
            enc.u32(0);
            enc.u32(88);
            let flen_at = enc.len();
            enc.u32(0);
            let fstart = enc.len();
            enc.align(8);
            enc.u8(5); // FIELD_REPLY_SERIAL
            enc.signature("u");
            enc.u32(reg_call.serial);
            let flen = (enc.len() - fstart) as u32;
            enc.align(8);
            let total = enc.finish().unwrap();
            ret[flen_at..flen_at + 4].copy_from_slice(&flen.to_le_bytes());
            let written = unsafe { x::write(host, ret.as_ptr().cast(), total) };
            assert_eq!(written as usize, total);
            unsafe { x::close(host) };
        });

        tray.register_blocking()
            .expect("register_blocking answers re-entrant calls without timing out");
        host_thread.join().unwrap();
    }

    #[test]
    fn menu_introspection_xml_has_valid_dbusmenu_signal_signatures() {
        assert!(!MENU_XML.contains("<signal name=\"LayoutUpdated\"><arg type=\"u\" direction="));
        assert!(MENU_XML.contains(
            "<signal name=\"ItemsPropertiesUpdated\"><arg type=\"a(ia{sv})\"/><arg type=\"a(ias)\"/></signal>"
        ));
    }
}
