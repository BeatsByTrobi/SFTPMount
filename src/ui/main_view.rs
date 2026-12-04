use super::text_input::TextInput;
use super::{FocusNext, FocusPrev, theme};
use crate::config::{AuthKind, Config, ServerProfile};
use crate::mount::{MountEvent, MountManager, MountStatus};
use crate::secrets;
use gpui::{
    AnyElement, ClickEvent, Context, Div, Entity, Focusable, FontWeight, Rgba, SharedString,
    Stateful, Task, Window, div, prelude::*, px,
};
use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedReceiver;

struct Form {
    id: Option<u64>,
    name: Entity<TextInput>,
    host: Entity<TextInput>,
    port: Entity<TextInput>,
    username: Entity<TextInput>,
    secret: Entity<TextInput>,
    key_path: Entity<TextInput>,
    remote_path: Entity<TextInput>,
    drive: Entity<TextInput>,
    auth: AuthKind,
    read_only: bool,
    network_drive: bool,
    auto_mount: bool,
    fingerprint: Option<String>,
}

#[derive(Clone)]
struct Notice {
    text: SharedString,
    error: bool,
}

pub struct MainView {
    config: Config,
    manager: Arc<MountManager>,
    statuses: HashMap<u64, MountStatus>,
    form: Form,
    notice: Option<Notice>,
    _events: Task<()>,
}

impl MainView {
    pub fn new(
        config: Config,
        manager: Arc<MountManager>,
        mut events: UnboundedReceiver<MountEvent>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = |cx: &mut Context<Self>, placeholder: &str| {
            let p = placeholder.to_string();
            cx.new(|cx| TextInput::new(cx, p))
        };
        let form = Form {
            id: None,
            name: input(cx, "My server"),
            host: input(cx, "sftp.example.com"),
            port: input(cx, "22"),
            username: input(cx, "username"),
            secret: cx.new(|cx| TextInput::new(cx, "Password").masked()),
            key_path: input(cx, r"C:\Users\you\.ssh\id_ed25519"),
            remote_path: input(cx, "Home directory"),
            drive: input(cx, "Auto"),
            auth: AuthKind::Password,
            read_only: false,
            network_drive: true,
            auto_mount: false,
            fingerprint: None,
        };

        // Mount events arrive over a channel: no polling, the task sleeps until
        // something actually happens.
        let events_task = cx.spawn(async move |this, cx| {
            while let Some(ev) = events.recv().await {
                if this.update(cx, |view, cx| view.on_event(ev, cx)).is_err() {
                    break;
                }
            }
        });

        let mut view = MainView {
            config,
            manager,
            statuses: HashMap::new(),
            form,
            notice: None,
            _events: events_task,
        };

        if let Some(first) = view.config.servers.first().cloned() {
            view.load_form(&first, cx);
        } else {
            view.clear_form(cx);
        }
        window.focus(&view.form.name.read(cx).focus_handle(cx));

        if view.manager.unavailable.is_none() {
            let auto: Vec<ServerProfile> = view
                .config
                .servers
                .iter()
                .filter(|s| s.auto_mount)
                .cloned()
                .collect();
            for p in auto {
                let secret = secrets::get_secret(p.id);
                view.manager.mount(p, secret);
            }
        }
        view
    }

    fn on_event(&mut self, ev: MountEvent, cx: &mut Context<Self>) {
        match ev {
            MountEvent::Status { id, status } => {
                // Events can still arrive for a server that was just deleted.
                let Some(name) = self.profile(id).map(|p| p.display_name()) else {
                    self.statuses.remove(&id);
                    return;
                };
                match &status {
                    MountStatus::Mounted { drive } => {
                        self.set_notice(format!("{name} is mounted on {drive}:"), false)
                    }
                    MountStatus::Error(e) => self.set_notice(format!("{name}: {e}"), true),
                    MountStatus::Idle => self.set_notice(format!("{name} was unmounted"), false),
                    _ => {}
                }
                self.statuses.insert(id, status);
            }
            MountEvent::TrustHostKey { id, fingerprint } => {
                if let Some(p) = self.config.servers.iter_mut().find(|p| p.id == id) {
                    log::info!("trusting host key {fingerprint} for {}", p.host);
                    p.host_fingerprint = Some(fingerprint.clone());
                    self.persist();
                }
                if self.form.id == Some(id) {
                    self.form.fingerprint = Some(fingerprint);
                }
            }
        }
        cx.notify();
    }

    fn profile(&self, id: u64) -> Option<&ServerProfile> {
        self.config.servers.iter().find(|p| p.id == id)
    }

    fn status(&self, id: u64) -> MountStatus {
        self.statuses.get(&id).cloned().unwrap_or(MountStatus::Idle)
    }

    fn set_notice(&mut self, text: impl Into<SharedString>, error: bool) {
        self.notice = Some(Notice {
            text: text.into(),
            error,
        });
    }

    fn persist(&mut self) {
        if let Err(e) = self.config.save() {
            self.set_notice(format!("Could not save settings: {e}"), true);
        }
    }

    // ---------------------------------------------------------------- form

    fn load_form(&mut self, p: &ServerProfile, cx: &mut Context<Self>) {
        let f = &mut self.form;
        f.id = Some(p.id);
        let set = |e: &Entity<TextInput>, v: String, cx: &mut Context<Self>| {
            e.update(cx, |i, cx| i.set_text(v, cx))
        };
        set(&f.name, p.name.clone(), cx);
        set(&f.host, p.host.clone(), cx);
        set(&f.port, p.port.to_string(), cx);
        set(&f.username, p.username.clone(), cx);
        set(&f.secret, String::new(), cx);
        set(&f.key_path, p.key_path.clone(), cx);
        set(&f.remote_path, p.remote_path.clone(), cx);
        set(
            &f.drive,
            p.drive_letter.map(|c| c.to_string()).unwrap_or_default(),
            cx,
        );
        f.auth = p.auth;
        f.read_only = p.read_only;
        f.network_drive = p.network_drive;
        f.auto_mount = p.auto_mount;
        f.fingerprint = p.host_fingerprint.clone();
        self.update_secret_placeholder(cx);
    }

    fn clear_form(&mut self, cx: &mut Context<Self>) {
        let p = ServerProfile::default();
        self.load_form(&p, cx);
        self.form.id = None;
        self.form.port.update(cx, |i, cx| i.set_text("22", cx));
        self.update_secret_placeholder(cx);
    }

    fn update_secret_placeholder(&mut self, cx: &mut Context<Self>) {
        let saved = self.form.id.and_then(secrets::get_secret).is_some();
        let text = match (self.form.auth, saved) {
            (AuthKind::Password, true) => "•••••••• (saved, type to change)",
            (AuthKind::Password, false) => "Password",
            (AuthKind::KeyFile, true) => "•••••••• (passphrase saved)",
            (AuthKind::KeyFile, false) => "Key passphrase (if any)",
        };
        self.form
            .secret
            .update(cx, |i, cx| i.set_placeholder(text, cx));
    }

    /// Validate the form and write it into the config. Returns the profile id.
    fn save_form(&mut self, cx: &mut Context<Self>) -> Option<u64> {
        let read = |e: &Entity<TextInput>, cx: &Context<Self>| e.read(cx).text().trim().to_string();
        let host = read(&self.form.host, cx);
        let username = read(&self.form.username, cx);
        if host.is_empty() || username.is_empty() {
            self.set_notice("Host and username are required.", true);
            return None;
        }
        let port_text = read(&self.form.port, cx);
        let port = if port_text.is_empty() {
            22
        } else {
            match port_text.parse::<u16>() {
                Ok(p) if p > 0 => p,
                _ => {
                    self.set_notice("Port must be a number between 1 and 65535.", true);
                    return None;
                }
            }
        };
        let drive_text = read(&self.form.drive, cx)
            .trim_end_matches([':', '\\'])
            .to_uppercase();
        let drive_letter = match drive_text.as_str() {
            "" | "AUTO" => None,
            s if s.len() == 1 && ('D'..='Z').contains(&s.chars().next().unwrap()) => {
                s.chars().next()
            }
            _ => {
                self.set_notice(
                    "Drive letter must be a single letter from D to Z (or empty for auto).",
                    true,
                );
                return None;
            }
        };
        let key_path = read(&self.form.key_path, cx);
        if self.form.auth == AuthKind::KeyFile && key_path.is_empty() {
            self.set_notice("Choose a private key file.", true);
            return None;
        }

        let id = self.form.id.unwrap_or_else(|| self.config.next_id());
        let old = self.profile(id).cloned();
        let mut p = old.clone().unwrap_or_default();
        p.id = id;
        p.name = read(&self.form.name, cx);
        // A different server must not inherit the old host key.
        if p.host != host || p.port != port {
            p.host_fingerprint = None;
        }
        p.host = host;
        p.port = port;
        p.username = username;
        p.auth = self.form.auth;
        p.key_path = key_path;
        p.remote_path = read(&self.form.remote_path, cx);
        p.drive_letter = drive_letter;
        p.read_only = self.form.read_only;
        p.network_drive = self.form.network_drive;
        p.auto_mount = self.form.auto_mount;

        let secret = self.form.secret.read(cx).text();
        if !secret.is_empty() {
            if let Err(e) = secrets::set_secret(id, &secret) {
                self.set_notice(format!("Could not store the password: {e}"), true);
                return None;
            }
            self.form.secret.update(cx, |i, cx| i.set_text("", cx));
        }

        match self.config.servers.iter_mut().find(|s| s.id == id) {
            Some(slot) => *slot = p.clone(),
            None => self.config.servers.push(p.clone()),
        }
        self.form.id = Some(id);
        self.form.fingerprint = p.host_fingerprint.clone();
        let drive = drive_letter.map(String::from).unwrap_or_default();
        self.form.drive.update(cx, |i, cx| i.set_text(drive, cx));
        self.persist();
        self.update_secret_placeholder(cx);
        Some(id)
    }

    // ---------------------------------------------------------------- actions

    fn on_select(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(p) = self.profile(id).cloned() {
            self.load_form(&p, cx);
            self.notice = None;
            cx.notify();
        }
    }

    fn on_add(&mut self, _: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.clear_form(cx);
        self.notice = None;
        window.focus(&self.form.name.read(cx).focus_handle(cx));
        cx.notify();
    }

    fn on_save(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.save_form(cx).is_some() {
            self.set_notice("Saved.", false);
        }
        cx.notify();
    }

    fn on_mount_toggle(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let current = self.form.id.map(|id| self.status(id));
        match current {
            Some(MountStatus::Mounted { .. }) => {
                if let Some(id) = self.form.id {
                    self.manager.unmount(id);
                }
            }
            Some(MountStatus::Connecting | MountStatus::Unmounting) => {}
            _ => {
                if let Some(msg) = &self.manager.unavailable {
                    self.set_notice(msg.clone(), true);
                } else if let Some(id) = self.save_form(cx)
                    && let Some(p) = self.profile(id).cloned()
                {
                    let secret = secrets::get_secret(id);
                    if p.auth == AuthKind::Password && secret.is_none() {
                        self.set_notice("Enter the password first.", true);
                    } else {
                        self.manager.mount(p, secret);
                    }
                }
            }
        }
        cx.notify();
    }

    fn on_open(&mut self, _: &ClickEvent, _: &mut Window, _: &mut Context<Self>) {
        if let Some(MountStatus::Mounted { drive }) = self.form.id.map(|id| self.status(id)) {
            #[cfg(windows)]
            let _ = std::process::Command::new("explorer.exe")
                .arg(format!("{drive}:\\"))
                .spawn();
            #[cfg(not(windows))]
            let _ = drive;
        }
    }

    fn on_delete(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.form.id else {
            self.clear_form(cx);
            cx.notify();
            return;
        };
        if self.manager.is_active(id) {
            self.manager.unmount(id);
        }
        secrets::delete_secret(id);
        self.config.servers.retain(|p| p.id != id);
        self.statuses.remove(&id);
        self.persist();
        match self.config.servers.first().cloned() {
            Some(p) => self.load_form(&p, cx),
            None => self.clear_form(cx),
        }
        self.set_notice("Server removed.", false);
        cx.notify();
    }

    fn on_forget_key(&mut self, _: &ClickEvent, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.form.id
            && let Some(p) = self.config.servers.iter_mut().find(|p| p.id == id)
        {
            p.host_fingerprint = None;
            self.form.fingerprint = None;
            self.persist();
            self.set_notice(
                "Stored host key cleared. The next connection will trust the key the server presents.",
                false,
            );
            cx.notify();
        }
    }

    // ---------------------------------------------------------------- render

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let rows: Vec<AnyElement> = self
            .config
            .servers
            .iter()
            .map(|p| {
                let id = p.id;
                let status = self.status(id);
                let selected = self.form.id == Some(id);
                let subtitle = match &status {
                    MountStatus::Mounted { drive } => format!("Mounted on {drive}:"),
                    MountStatus::Connecting => "Connecting…".to_string(),
                    MountStatus::Unmounting => "Unmounting…".to_string(),
                    MountStatus::Error(_) => "Error".to_string(),
                    MountStatus::Idle => format!("{}@{}", p.username, p.host),
                };
                div()
                    .id(("server", id))
                    .flex()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(theme::selected()))
                    .when(!selected, |d| d.hover(|s| s.bg(theme::hover())))
                    .on_click(cx.listener(move |this, _, _, cx| this.on_select(id, cx)))
                    .child(div().size(px(8.)).rounded_full().bg(status_color(&status)))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .overflow_hidden()
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(theme::text())
                                    .truncate()
                                    .child(p.display_name()),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(theme::text_muted())
                                    .truncate()
                                    .child(subtitle),
                            ),
                    )
                    .into_any_element()
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .w(px(250.))
            .h_full()
            .bg(theme::sidebar())
            .border_r_1()
            .border_color(theme::border())
            .child(
                div()
                    .px_4()
                    .pt_4()
                    .pb_2()
                    .child(
                        div()
                            .text_lg()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child("DiskMount SFTP"),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(theme::text_muted())
                            .child("SFTP servers as Windows drives"),
                    ),
            )
            .child(
                div()
                    .id("server-list")
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_2()
                    .flex_1()
                    .overflow_y_scroll()
                    .children(rows)
                    .when(self.config.servers.is_empty(), |d| {
                        d.child(
                            div()
                                .px_2()
                                .py_4()
                                .text_sm()
                                .text_color(theme::text_muted())
                                .child("No servers yet."),
                        )
                    }),
            )
            .child(
                div().p_3().child(
                    button("add", "+  Add server", ButtonKind::Secondary)
                        .w_full()
                        .on_click(cx.listener(Self::on_add)),
                ),
            )
    }

    fn render_form(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let f = &self.form;
        let status = f.id.map(|id| self.status(id)).unwrap_or(MountStatus::Idle);
        let title =
            f.id.and_then(|id| self.profile(id))
                .map(|p| p.display_name())
                .unwrap_or_else(|| "New server".to_string());

        let auth_toggle = div()
            .flex()
            .gap_1()
            .p(px(3.))
            .rounded_md()
            .bg(theme::input_bg())
            .border_1()
            .border_color(theme::border())
            .child(
                segment("auth-pw", "Password", f.auth == AuthKind::Password).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.form.auth = AuthKind::Password;
                        this.update_secret_placeholder(cx);
                        cx.notify();
                    },
                )),
            )
            .child(
                segment("auth-key", "Private key", f.auth == AuthKind::KeyFile).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.form.auth = AuthKind::KeyFile;
                        this.update_secret_placeholder(cx);
                        cx.notify();
                    }),
                ),
            );

        let mounted = matches!(status, MountStatus::Mounted { .. });
        let busy = matches!(status, MountStatus::Connecting | MountStatus::Unmounting);
        let (mount_label, mount_kind) = match status {
            MountStatus::Mounted { .. } => ("Unmount", ButtonKind::Danger),
            MountStatus::Connecting => ("Connecting…", ButtonKind::Disabled),
            MountStatus::Unmounting => ("Unmounting…", ButtonKind::Disabled),
            _ => ("Mount", ButtonKind::Primary),
        };

        div()
            .id("form-scroll")
            .flex()
            .flex_col()
            .flex_1()
            .h_full()
            .overflow_y_scroll()
            .p_6()
            .gap_4()
            .when_some(self.manager.unavailable.clone(), |d, msg| {
                d.child(banner(msg, theme::warning()))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_xl()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(title),
                    )
                    .child(status_badge(&status)),
            )
            .child(
                card()
                    .child(section_title("Connection"))
                    .child(
                        row()
                            .child(field("Name", f.name.clone()).flex_1())
                            .child(field("Drive letter", f.drive.clone()).w(px(110.))),
                    )
                    .child(
                        row()
                            .child(field("Host", f.host.clone()).flex_1())
                            .child(field("Port", f.port.clone()).w(px(110.))),
                    )
                    .child(row().child(field("Username", f.username.clone()).flex_1()))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(label("Authentication"))
                            .child(div().flex().child(auth_toggle)),
                    )
                    .when(f.auth == AuthKind::KeyFile, |d| {
                        d.child(row().child(field("Private key file", f.key_path.clone()).flex_1()))
                    })
                    .child(row().child(
                        field(
                            if f.auth == AuthKind::Password {
                                "Password"
                            } else {
                                "Key passphrase"
                            },
                            f.secret.clone(),
                        )
                        .flex_1(),
                    ))
                    .child(row().child(field("Remote folder", f.remote_path.clone()).flex_1())),
            )
            .child(
                card()
                    .child(section_title("Options"))
                    .child(
                        toggle("opt-ro", "Read-only", "Block all changes to the server", f.read_only)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.form.read_only = !this.form.read_only;
                                cx.notify();
                            })),
                    )
                    .child(
                        toggle(
                            "opt-net",
                            "Show as network drive",
                            "Recommended: Windows treats it as remote storage instead of a local disk",
                            f.network_drive,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.form.network_drive = !this.form.network_drive;
                            cx.notify();
                        })),
                    )
                    .child(
                        toggle(
                            "opt-auto",
                            "Mount at startup",
                            "Connect automatically when the app starts",
                            f.auto_mount,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.form.auto_mount = !this.form.auto_mount;
                            cx.notify();
                        })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        button("mount", mount_label, mount_kind)
                            .when(!busy, |b| b.on_click(cx.listener(Self::on_mount_toggle))),
                    )
                    .when(mounted, |d| {
                        d.child(
                            button("open", "Open in Explorer", ButtonKind::Secondary)
                                .on_click(cx.listener(Self::on_open)),
                        )
                    })
                    .child(
                        button("save", "Save", ButtonKind::Secondary)
                            .on_click(cx.listener(Self::on_save)),
                    )
                    .child(div().flex_1())
                    .child(
                        button(
                            "delete",
                            if f.id.is_some() { "Delete" } else { "Discard" },
                            ButtonKind::Ghost,
                        )
                        .on_click(cx.listener(Self::on_delete)),
                    ),
            )
            .when_some(self.notice.clone(), |d, n| {
                d.child(banner(
                    n.text,
                    if n.error {
                        theme::danger()
                    } else {
                        theme::success()
                    },
                ))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(theme::text_muted())
                    .child(match &f.fingerprint {
                        Some(fp) => format!("Trusted host key: {fp}"),
                        None => "Host key will be trusted on first connection.".to_string(),
                    })
                    .when(f.fingerprint.is_some(), |d| {
                        d.child(
                            div()
                                .id("forget-key")
                                .text_color(theme::accent())
                                .cursor_pointer()
                                .hover(|s| s.text_color(theme::accent_hover()))
                                .child("Forget")
                                .on_click(cx.listener(Self::on_forget_key)),
                        )
                    }),
            )
    }
}

impl Render for MainView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .key_context("MainView")
            .on_action(|_: &FocusNext, window, _| window.focus_next())
            .on_action(|_: &FocusPrev, window, _| window.focus_prev())
            .flex()
            .size_full()
            .bg(theme::bg())
            .text_color(theme::text())
            .font_family(".SystemUIFont")
            .child(self.render_sidebar(cx))
            .child(self.render_form(cx))
    }
}

// -------------------------------------------------------------------- widgets

fn status_color(s: &MountStatus) -> Rgba {
    match s {
        MountStatus::Mounted { .. } => theme::success(),
        MountStatus::Connecting | MountStatus::Unmounting => theme::warning(),
        MountStatus::Error(_) => theme::danger(),
        MountStatus::Idle => theme::idle(),
    }
}

fn status_badge(s: &MountStatus) -> impl IntoElement {
    let text = match s {
        MountStatus::Mounted { drive } => format!("Mounted · {drive}:"),
        MountStatus::Connecting => "Connecting".into(),
        MountStatus::Unmounting => "Unmounting".into(),
        MountStatus::Error(_) => "Error".into(),
        MountStatus::Idle => "Not mounted".into(),
    };
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_1()
        .rounded_full()
        .bg(theme::panel())
        .border_1()
        .border_color(theme::border())
        .text_xs()
        .text_color(theme::text_muted())
        .child(div().size(px(8.)).rounded_full().bg(status_color(s)))
        .child(text)
}

fn card() -> Div {
    div()
        .flex()
        .flex_col()
        .gap_3()
        .p_4()
        .rounded_lg()
        .bg(theme::panel())
        .border_1()
        .border_color(theme::border())
}

fn section_title(text: &'static str) -> impl IntoElement {
    div()
        .text_xs()
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(text.to_uppercase())
}

fn row() -> Div {
    div().flex().gap_3().w_full()
}

fn label(text: &'static str) -> impl IntoElement {
    div().text_xs().text_color(theme::text_muted()).child(text)
}

fn field(name: &'static str, input: Entity<TextInput>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(label(name))
        .child(input)
}

fn banner(text: impl Into<SharedString>, color: Rgba) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap_2()
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(color)
        .bg(gpui::Rgba { a: 0.12, ..color })
        .text_sm()
        .text_color(theme::text())
        .child(div().size(px(8.)).flex_none().rounded_full().bg(color))
        .child(div().flex_1().child(text.into()))
}

#[derive(Clone, Copy, PartialEq)]
enum ButtonKind {
    Primary,
    Secondary,
    Danger,
    Ghost,
    Disabled,
}

fn button(id: &'static str, text: impl Into<SharedString>, kind: ButtonKind) -> Stateful<Div> {
    let (bg, hover, fg, border) = match kind {
        ButtonKind::Primary => (
            theme::accent(),
            theme::accent_hover(),
            gpui::rgb(0xffffff),
            theme::accent(),
        ),
        ButtonKind::Secondary => (
            theme::panel(),
            theme::hover(),
            theme::text(),
            theme::border(),
        ),
        ButtonKind::Danger => (
            theme::danger(),
            gpui::rgb(0xf06a62),
            gpui::rgb(0xffffff),
            theme::danger(),
        ),
        ButtonKind::Ghost => (theme::bg(), theme::hover(), theme::danger(), theme::bg()),
        ButtonKind::Disabled => (
            theme::panel(),
            theme::panel(),
            theme::text_muted(),
            theme::border(),
        ),
    };
    div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(px(34.))
        .px_4()
        .rounded_md()
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_sm()
        .font_weight(FontWeight::MEDIUM)
        .text_color(fg)
        .when(kind != ButtonKind::Disabled, |d| {
            d.cursor_pointer().hover(move |s| s.bg(hover))
        })
        .child(text.into())
}

fn segment(id: &'static str, text: &'static str, active: bool) -> Stateful<Div> {
    div()
        .id(id)
        .px_3()
        .py_1()
        .rounded_md()
        .text_sm()
        .cursor_pointer()
        .when(active, |d| {
            d.bg(theme::accent()).text_color(gpui::rgb(0xffffff))
        })
        .when(!active, |d| {
            d.text_color(theme::text_muted())
                .hover(|s| s.bg(theme::hover()))
        })
        .child(text)
}

fn toggle(id: &'static str, title: &'static str, hint: &'static str, on: bool) -> Stateful<Div> {
    let track = div()
        .flex()
        .flex_none()
        .items_center()
        .w(px(34.))
        .h(px(20.))
        .p(px(2.))
        .rounded_full()
        .bg(if on { theme::accent() } else { theme::border() })
        .when(on, |d| d.justify_end())
        .child(div().size(px(16.)).rounded_full().bg(gpui::rgb(0xffffff)));
    div()
        .id(id)
        .flex()
        .items_center()
        .gap_3()
        .cursor_pointer()
        .child(track)
        .child(
            div()
                .flex()
                .flex_col()
                .child(div().text_sm().text_color(theme::text()).child(title))
                .child(div().text_xs().text_color(theme::text_muted()).child(hint)),
        )
}
