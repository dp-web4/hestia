//! The window: wiring between `ui/app.slint`, the sign-in code and the daemon.
//!
//! Threads: the window runs on the main thread. Everything that talks to the daemon or
//! unlocks the vault runs on a small tokio runtime, and hands its result back to the window
//! with `upgrade_in_event_loop`. Nothing here knows any particular screen: it fetches the
//! daemon's descriptions, hands them to `describe`, and shows the lines that come back.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::Method;
use serde_json::Value;
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

use crate::describe::{self, ActionSpec, FieldInput, FieldKind, Manifest, Op, View};
use crate::{daemon, handshake, session, AppState};

slint::include_modules!();

/// How often the list of screens (and what is waiting on the operator) is re-read.
const MANIFEST_REFRESH: Duration = Duration::from_secs(10);

/// The desktop id: the menu entry is `hestia-app-slint.desktop` (app-slint/linux/). On Wayland
/// the dock finds the entry, and so the icon, through this id; on X11 it is the WM_CLASS that
/// the entry's StartupWMClass names.
const DESKTOP_ID: &str = "hestia-app-slint";

/// The window icon, 128 x 128 RGBA, white outline on black (tools/app_icons.py writes it).
/// Raw pixels rather than a PNG, because no image decoder is compiled into the app.
const WINDOW_ICON_SIDE: u32 = 128;
const WINDOW_ICON_RGBA: &[u8] = include_bytes!("../icons/window-icon-128.rgba");
const _: () = assert!(WINDOW_ICON_RGBA.len() == (WINDOW_ICON_SIDE * WINDOW_ICON_SIDE * 4) as usize);

fn window_icon() -> slint::Image {
    let pixels = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
        WINDOW_ICON_RGBA,
        WINDOW_ICON_SIDE,
        WINDOW_ICON_SIDE,
    );
    slint::Image::from_rgba8(pixels)
}

/// An action whose dialog is open.
struct Dialog {
    /// Which dialog this is. A request's result touches the dialog only if this still matches
    /// the dialog it was sent from: by then the operator may have cancelled it and opened
    /// another, or the action may never have had a dialog.
    id: u64,
    action: ActionSpec,
    inputs: Vec<FieldInput>,
    /// What the fields held when the dialog opened (after any prefill): questions such as
    /// "change X from A to B?" are worded from it.
    was: Vec<FieldInput>,
    /// Set once the inputs passed their checks: the questions still to put, and the body.
    talk: Option<describe::Conversation>,
    sending: bool,
    /// A question (or the inputs, after a refusal) is on its way to the screen and not yet
    /// drawn. Presses are ignored until it is, so each press answers only what the operator
    /// was shown: a quick double press cannot step past a question nobody saw.
    drawing: bool,
}

/// What became of the dialog an action was sent from, once the daemon answered.
enum After {
    /// The action had no dialog, or its dialog is gone (cancelled, or replaced by another).
    /// Only the status line reports the outcome; whatever dialog is open is left alone.
    Elsewhere,
    /// Done: the dialog closes.
    Closed,
    /// Refused: the inputs as they were typed come back, with the reason.
    Reopened(Vec<(describe::FieldSpec, FieldInput)>, String, String),
}

#[derive(Default)]
struct Inner {
    signed_in: bool,
    manifest: Manifest,
    /// The screen being shown.
    current: String,
    /// Filters chosen per screen, kept while the app runs.
    params: HashMap<String, HashMap<String, String>>,
    /// Filters the daemon marks as shared: sent with every screen (the member filter).
    shared_params: HashMap<String, String>,
    /// What the buttons of the shown screen do, by the number the window sends back.
    ops: Vec<Op>,
    /// The last description drawn, as text, so an unchanged screen is not redrawn.
    drawn: String,
    /// Bumped on every fetch; an answer to an older fetch is dropped.
    seq: u64,
    fetching: bool,
    refresh_every: Duration,
    next_screen_refresh: Option<Instant>,
    next_manifest_refresh: Option<Instant>,
    dialog: Option<Dialog>,
    /// Actions without a dialog that have been sent and not yet answered. Pressing the same
    /// button again meanwhile sends nothing.
    in_flight: Vec<ActionSpec>,
}

/// What a press of the dialog's button leads to.
enum Next {
    Refused(String),
    /// Put this question in dialog `id`.
    Ask(u64, String),
    /// Send the request of dialog `id`.
    Send(u64, ActionSpec, Value),
}

/// The dialog bookkeeping, apart from the window so it can be tested without a display.
impl Inner {
    /// The dialog's button was pressed. `None`: the press counts for nothing (no dialog, a
    /// request in flight, or the question it would answer is not on screen yet). The first
    /// press checks what was typed; then each question the description asks is put in turn;
    /// then the request is sent.
    fn press(&mut self) -> Option<Next> {
        let d = self.dialog.as_mut()?;
        if d.sending || d.drawing {
            return None;
        }
        if d.talk.is_none() {
            match describe::Conversation::start(&d.action, &d.inputs, &d.was) {
                Ok(talk) => d.talk = Some(talk),
                Err(e) => return Some(Next::Refused(e)),
            }
        }
        let talk = d.talk.as_mut()?;
        Some(match talk.next_question() {
            Some(question) => {
                d.drawing = true;
                Next::Ask(d.id, question)
            }
            None => {
                let body = talk.body().clone();
                d.sending = true;
                Next::Send(d.id, d.action.clone(), body)
            }
        })
    }

    /// What dialog `id` was waiting to show is on screen: presses count again.
    fn mark_drawn(&mut self, id: u64) {
        if let Some(d) = self.dialog.as_mut().filter(|d| d.id == id) {
            d.drawing = false;
        }
    }

    /// An action without a dialog is about to be sent. False if the same action is already
    /// in flight: then nothing is sent.
    fn start_dialogless(&mut self, action: &ActionSpec) -> bool {
        if self.in_flight.contains(action) {
            return false;
        }
        self.in_flight.push(action.clone());
        true
    }

    /// The daemon answered the request of dialog `id`. If that dialog is still open and its
    /// description has a follow-up question for this answer, the question (to be drawn).
    fn follow_up(&mut self, id: u64, status: u16, answer: &Value) -> Option<String> {
        let d = self.dialog.as_mut().filter(|d| d.id == id)?;
        let question = d.talk.as_mut()?.after_answer(status, answer)?;
        d.sending = false;
        d.drawing = true;
        Some(question)
    }

    /// The request of `action`, sent from dialog `dialog` (or from no dialog), is finished.
    /// Only that dialog is touched: closed if the outcome settled it, otherwise given back
    /// its inputs. Any other dialog open by now is left as it is.
    fn settle(&mut self, action: &ActionSpec, dialog: Option<u64>, settled: bool) -> After {
        if dialog.is_none() {
            self.in_flight.retain(|a| a != action);
        }
        let mine = self.dialog.as_ref().is_some_and(|d| dialog == Some(d.id));
        if !mine {
            return After::Elsewhere;
        }
        if settled {
            self.dialog = None;
            return After::Closed;
        }
        let Some(d) = self.dialog.as_mut() else { return After::Elsewhere };
        d.sending = false;
        d.drawing = true;
        d.talk = None;
        let fields: Vec<(describe::FieldSpec, FieldInput)> =
            d.action.fields.iter().cloned().zip(d.inputs.iter().cloned()).collect();
        After::Reopened(fields, d.action.confirm.clone(), d.action.label.clone())
    }
}

struct Core {
    state: Arc<AppState>,
    /// The runtime itself is owned by `run`, which shuts it down after the window closes.
    rt: tokio::runtime::Handle,
    ui: slint::Weak<AppWindow>,
    options: Options,
    /// The plain-http address to another machine the operator accepted in this run, if any.
    /// Never saved: every run asks again.
    http_accepted: Mutex<Option<String>>,
    /// The last dialog id handed out. Kept outside `Inner`, which is reset at sign-in and
    /// sign-out, so an id is never reused while the app runs.
    dialog_ids: AtomicU64,
    inner: Mutex<Inner>,
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

fn shared(text: &str) -> SharedString {
    SharedString::from(text)
}

fn line_item(l: &describe::Line) -> LineItem {
    LineItem {
        kind: shared(l.kind),
        text: shared(&l.text),
        sub: shared(&l.sub),
        tone: shared(&l.tone),
        cells: model(l.cells.iter().map(|c| shared(c)).collect()),
        weights: model(l.weights.clone()),
        buttons: model(
            l.buttons
                .iter()
                .map(|b| BtnItem { label: shared(&b.label), style: shared(&b.style), op: b.op as i32 })
                .collect(),
        ),
        stats: model(
            l.stats
                .iter()
                .map(|s| StatItem { label: shared(&s.label), value: shared(&s.value), tone: shared(&s.tone) })
                .collect(),
        ),
    }
}

/// The navigation list: screens in the daemon's order, with a header line where the group
/// changes.
fn nav_items(manifest: &Manifest, current: &str) -> Vec<NavItem> {
    let mut out = Vec::new();
    let mut group = String::new();
    for s in &manifest.screens {
        if s.group != group {
            group = s.group.clone();
            if !group.is_empty() {
                out.push(NavItem {
                    screen: SharedString::default(),
                    title: shared(&group.to_uppercase()),
                    header: true,
                    selected: false,
                    indent: false,
                });
            }
        }
        out.push(NavItem {
            screen: shared(&s.id),
            title: shared(&s.title),
            header: false,
            selected: s.id == current,
            indent: !s.group.is_empty(),
        });
    }
    out
}

fn field_item(f: &describe::FieldSpec, input: &FieldInput) -> FieldItem {
    let kind = match f.kind {
        FieldKind::Bool => "bool",
        FieldKind::Select => "select",
        FieldKind::Secret => "secret",
        FieldKind::Map => "map",
        // Numbers and lists are typed as text and checked when the action is sent. An
        // unknown type is drawn as text too, and refused at send with a plain message.
        _ => "text",
    };
    let mut help = f.help.clone();
    if let FieldKind::Unknown(t) = &f.kind {
        help = format!("This app cannot draw an input of type \"{t}\"; the action will be refused.");
    }
    FieldItem {
        label: shared(&f.label),
        help: shared(&help),
        kind: shared(kind),
        text: match input {
            FieldInput::Text(t) => shared(t),
            _ => SharedString::default(),
        },
        checked: matches!(input, FieldInput::Bool(true)),
        options: model(f.options.iter().map(|(_, label)| shared(label)).collect()),
        index: match input {
            FieldInput::Choice(i) => *i as i32,
            _ => 0,
        },
        required: f.required,
    }
}

fn handshake_tone(h: &handshake::Handshake) -> &'static str {
    match h.state {
        handshake::CompatState::Compatible => "ok",
        handshake::CompatState::Skew => "warn",
        _ => "bad",
    }
}

impl Core {
    /// Run `f` on the window's thread with the window, if it still exists.
    fn on_ui(&self, f: impl FnOnce(AppWindow) + Send + 'static) {
        let _ = self.ui.upgrade_in_event_loop(f);
    }

    fn log(&self, text: &str) {
        if self.options.log {
            eprintln!("hestia-app-slint: {text}");
        }
    }

    fn status(&self, tone: &'static str, text: String) {
        self.log(&format!("status ({tone}): {text}"));
        self.on_ui(move |ui| {
            ui.set_status_tone(shared(tone));
            ui.set_status_text(shared(&text));
        });
    }

    // ---- connect and sign in -----------------------------------------------------------

    /// May anything be sent to `url`? See `session::may_contact`.
    fn may_contact(&self, url: &str) -> Result<(), String> {
        session::may_contact(url, self.http_accepted.lock().unwrap().as_deref())
    }

    /// The acceptance box was ticked or cleared, for the address now in the address box.
    fn accept_http(self: &Arc<Self>, raw_url: String, accepted: bool) {
        let url = session::normalize_url(&raw_url).ok();
        *self.http_accepted.lock().unwrap() = if accepted { url.clone() } else { None };
        if let (true, Some(url)) = (accepted, url) {
            self.connect(url);
        }
    }

    fn connect(self: &Arc<Self>, raw: String) {
        let url = match session::normalize_url(&raw) {
            Ok(url) => url,
            Err(e) => {
                self.on_ui(move |ui| {
                    ui.set_connection_tone(shared("bad"));
                    ui.set_connection_text(shared(&e));
                });
                return;
            }
        };
        let shown = url.clone();
        let risky = session::plain_http_to_another_machine(&url);
        // Plain http to another machine: nothing is sent, not even the version check, until
        // the operator accepts it for this address in this run.
        if let Err(why) = self.may_contact(&url) {
            self.on_ui(move |ui| {
                ui.set_daemon_url(shared(&shown));
                ui.set_http_risk(true);
                ui.set_http_accepted(false);
                ui.set_connection_tone(shared("warn"));
                ui.set_connection_text(shared(&why));
            });
            return;
        }
        self.on_ui(move |ui| {
            ui.set_daemon_url(shared(&shown));
            ui.set_http_risk(risky);
            ui.set_connection_tone(shared(""));
            ui.set_connection_text(shared("checking…"));
        });
        let core = Arc::clone(self);
        self.rt.spawn(async move {
            let h = session::connect(&core.state, &url).await;
            session::save_daemon_url(&url);
            let mut tone = handshake_tone(&h);
            let mut text = format!("{url}: {}", h.message);
            if risky {
                text.push_str("\nAccepted for this run: plain http to another machine, unencrypted.");
                if tone == "ok" {
                    tone = "warn";
                }
            }
            core.on_ui(move |ui| {
                ui.set_connection_tone(shared(tone));
                ui.set_connection_text(shared(&text));
            });
        });
    }

    /// Sign in to the address in the address box (which may have been edited since the last
    /// check) with the typed passphrase.
    fn sign_in(self: &Arc<Self>, raw_url: String, passphrase: String) {
        let url = match session::normalize_url(&raw_url) {
            Ok(url) => url,
            Err(e) => {
                self.on_ui(move |ui| ui.set_login_error(shared(&e)));
                return;
            }
        };
        if let Err(why) = self.may_contact(&url) {
            self.on_ui(move |ui| {
                ui.set_http_risk(true);
                ui.set_http_accepted(false);
                ui.set_login_error(shared(&why));
            });
            return;
        }
        self.on_ui(|ui| {
            ui.set_busy(true);
            ui.set_login_error(SharedString::default());
        });
        let core = Arc::clone(self);
        self.rt.spawn(async move {
            // A changed address is a new selection: its version is checked before sign-in.
            if core.state.daemon_url() != url {
                core.state.set_daemon_url(&url);
            }
            session::save_daemon_url(&url);
            match session::sign_in(&core.state, passphrase).await {
                Ok(who) => {
                    core.log(&format!("signed in as {who}"));
                    {
                        let mut inner = core.inner.lock().unwrap();
                        *inner = Inner {
                            signed_in: true,
                            current: core.options.screen.clone().unwrap_or_default(),
                            ..Inner::default()
                        };
                    }
                    core.on_ui(move |ui| {
                        ui.set_busy(false);
                        ui.set_identity(shared(&who));
                        ui.set_status_text(SharedString::default());
                        ui.set_screen_title(SharedString::default());
                        ui.set_lines(model(Vec::new()));
                        ui.set_nav(model(Vec::new()));
                        ui.set_attention(model(Vec::new()));
                        ui.set_signed_in(true);
                    });
                    core.load_manifest().await;
                }
                Err(e) => {
                    core.log(&format!("sign-in failed: {e}"));
                    core.on_ui(move |ui| {
                        ui.set_busy(false);
                        ui.set_login_error(shared(&e));
                    })
                }
            }
        });
    }

    /// Forget the session and the unlocked vault, and go back to the sign-in view.
    fn sign_out(&self, why: Option<String>) {
        session::sign_out(&self.state);
        *self.inner.lock().unwrap() = Inner::default();
        let vault = vault_text();
        self.on_ui(move |ui| {
            ui.set_signed_in(false);
            ui.set_dialog_open(false);
            ui.set_identity(SharedString::default());
            ui.set_lines(model(Vec::new()));
            ui.set_nav(model(Vec::new()));
            ui.set_attention(model(Vec::new()));
            ui.set_vault_text(shared(&vault));
            ui.set_login_error(shared(&why.unwrap_or_default()));
        });
    }

    // ---- the daemon's descriptions -----------------------------------------------------

    /// Read the list of screens, then the current screen.
    async fn load_manifest(self: &Arc<Self>) {
        let answer = daemon::request_status(&self.state, Method::GET, "/api/screens", None).await;
        let manifest = match answer {
            Ok((status, v)) if status.is_success() => describe::parse_manifest(&v),
            Ok((status, _)) if status == reqwest::StatusCode::NOT_FOUND => {
                self.status(
                    "bad",
                    "This daemon does not describe its screens: it is older than this app. \
                     Update the daemon, or use its web dashboard."
                        .to_string(),
                );
                return;
            }
            Ok((status, v)) => {
                let said = v.get("error").and_then(Value::as_str).unwrap_or_default().to_string();
                self.status("bad", format!("The daemon refused the list of screens ({status}). {said}"));
                return;
            }
            Err(e) => {
                self.failed(e);
                return;
            }
        };
        let (nav, attention, need_screen) = {
            let mut inner = self.inner.lock().unwrap();
            if !inner.signed_in {
                return;
            }
            inner.next_manifest_refresh = Some(Instant::now() + MANIFEST_REFRESH);
            let known = manifest.screens.iter().any(|s| s.id == inner.current);
            let need_screen = !known || inner.drawn.is_empty();
            if !known {
                let first = manifest.screens.first().map(|s| s.id.clone()).unwrap_or_default();
                // The only screen change no one asked for: say so in the log, with the reason.
                self.log(&format!(
                    "screen {first}: {:?} is not in the daemon's list of screens",
                    inner.current
                ));
                inner.current = first;
            }
            inner.manifest = manifest;
            (
                nav_items(&inner.manifest, &inner.current),
                inner.manifest.attention.clone(),
                need_screen,
            )
        };
        self.on_ui(move |ui| {
            ui.set_nav(model(nav));
            ui.set_attention(model(
                attention
                    .iter()
                    .map(|a| AttnItem {
                        text: shared(&a.text),
                        tone: shared(if a.severity == "error" { "bad" } else { "warn" }),
                    })
                    .collect(),
            ));
        });
        if need_screen {
            self.load_screen(true).await;
        }
    }

    /// Read and draw the current screen. `reset` scrolls back to the top (a different
    /// screen or filter); a timed refresh keeps the place.
    async fn load_screen(self: &Arc<Self>, reset: bool) {
        let (seq, id, path) = {
            let mut inner = self.inner.lock().unwrap();
            if !inner.signed_in || inner.current.is_empty() {
                return;
            }
            inner.seq += 1;
            inner.fetching = true;
            // Shared filters go with every screen; a screen's own filters win on a clash.
            let mut params = inner.shared_params.clone();
            params.extend(inner.params.get(&inner.current).cloned().unwrap_or_default());
            (inner.seq, inner.current.clone(), describe::screen_path(&inner.current, &params))
        };
        self.on_ui(|ui| ui.set_loading(true));
        let answer = daemon::request_status(&self.state, Method::GET, &path, None).await;

        let mut inner = self.inner.lock().unwrap();
        if inner.seq != seq || inner.current != id || !inner.signed_in {
            // The operator moved on while this was in flight; a newer read is on its way.
            return;
        }
        inner.fetching = false;
        match answer {
            Ok((status, v)) if status.is_success() => {
                let view: View = describe::build_view(&v);
                inner.refresh_every = Duration::from_secs(view.refresh_secs);
                inner.next_screen_refresh = Some(Instant::now() + inner.refresh_every);
                let text = v.to_string();
                let unchanged = !reset && text == inner.drawn;
                inner.drawn = text;
                inner.ops = view.ops;
                drop(inner);
                let title = view.title;
                let lines = view.lines;
                self.log(&format!("drew screen {id}: {} lines", lines.len()));
                self.on_ui(move |ui| {
                    ui.set_loading(false);
                    ui.set_updated_text(shared("up to date"));
                    ui.set_screen_title(shared(&title));
                    if unchanged {
                        return;
                    }
                    let items: Vec<LineItem> = lines.iter().map(line_item).collect();
                    // Refill the existing list in place on a refresh, so the operator's
                    // place in a long screen is kept; start a new list on a new screen.
                    let existing = ui.get_lines();
                    match existing.as_any().downcast_ref::<VecModel<LineItem>>() {
                        Some(list) if !reset => list.set_vec(items),
                        _ => ui.set_lines(model(items)),
                    }
                });
            }
            Ok((status, v)) => {
                inner.next_screen_refresh = Some(Instant::now() + Duration::from_secs(15));
                drop(inner);
                let said = v.get("error").and_then(Value::as_str).unwrap_or_default().to_string();
                self.on_ui(|ui| ui.set_loading(false));
                self.status("bad", format!("The daemon refused this screen ({status}). {said}"));
            }
            Err(e) => {
                inner.next_screen_refresh = Some(Instant::now() + Duration::from_secs(15));
                drop(inner);
                self.on_ui(|ui| ui.set_loading(false));
                self.failed(e);
            }
        }
    }

    /// A request could not be made at all. If the session is gone, say so on the sign-in
    /// view; otherwise show the reason and keep what is on screen.
    fn failed(&self, why: String) {
        if self.state.operator_vault().is_none() {
            self.sign_out(Some(why));
        } else {
            self.status("bad", why);
        }
    }

    /// Show screen `id`. `why` is logged: every change of screen says what caused it.
    fn select_screen(self: &Arc<Self>, id: String, params: Option<HashMap<String, String>>, why: &str) {
        self.log(&format!("screen {id}: {why}"));
        let nav = {
            let mut inner = self.inner.lock().unwrap();
            if !inner.manifest.screens.iter().any(|s| s.id == id) {
                return;
            }
            if let Some(p) = params {
                inner.params.insert(id.clone(), p);
            }
            inner.current = id;
            inner.ops.clear();
            inner.drawn.clear();
            nav_items(&inner.manifest, &inner.current)
        };
        self.on_ui(move |ui| {
            ui.set_nav(model(nav));
            ui.set_lines(model(Vec::new()));
            ui.set_screen_title(SharedString::default());
        });
        let core = Arc::clone(self);
        self.rt.spawn(async move { core.load_screen(true).await });
    }

    fn refresh(self: &Arc<Self>) {
        let core = Arc::clone(self);
        self.rt.spawn(async move {
            core.load_manifest().await;
            core.load_screen(false).await;
        });
    }

    /// Called every second on the window's thread: re-read what is due. Nothing is re-read
    /// while a dialog is open, so the screen does not change under the operator's hands.
    fn tick(self: &Arc<Self>) {
        let now = Instant::now();
        let (manifest_due, screen_due) = {
            let mut inner = self.inner.lock().unwrap();
            if !inner.signed_in || inner.dialog.is_some() || inner.fetching {
                return;
            }
            let manifest_due = inner.next_manifest_refresh.is_some_and(|t| now >= t);
            let screen_due = inner.next_screen_refresh.is_some_and(|t| now >= t);
            // Push the deadlines out now, so a slow daemon is not asked twice.
            if manifest_due {
                inner.next_manifest_refresh = Some(now + MANIFEST_REFRESH);
            }
            if screen_due {
                inner.next_screen_refresh = Some(now + inner.refresh_every.max(Duration::from_secs(2)));
            }
            (manifest_due, screen_due)
        };
        if !manifest_due && !screen_due {
            return;
        }
        let core = Arc::clone(self);
        self.rt.spawn(async move {
            if manifest_due {
                core.load_manifest().await;
            }
            if screen_due {
                core.load_screen(false).await;
            }
        });
    }

    // ---- actions -----------------------------------------------------------------------

    /// A button was pressed.
    fn run_op(self: &Arc<Self>, index: i32) {
        let op = {
            let inner = self.inner.lock().unwrap();
            usize::try_from(index).ok().and_then(|i| inner.ops.get(i).cloned())
        };
        match op {
            None => {}
            Some(Op::Param { name, value, shared: across_screens }) => {
                {
                    let mut inner = self.inner.lock().unwrap();
                    if across_screens {
                        // The daemon's member filter: one choice for every screen.
                        inner.shared_params.insert(name, value);
                    } else {
                        let current = inner.current.clone();
                        inner.params.entry(current).or_default().insert(name, value);
                    }
                    inner.drawn.clear();
                }
                let core = Arc::clone(self);
                self.rt.spawn(async move { core.load_screen(true).await });
            }
            Some(Op::Action(action)) => {
                if let Err(e) = describe::check_request(&action) {
                    self.status("bad", e);
                    return;
                }
                if !action.needs_dialog() {
                    // Already sent and not yet answered: a second press sends nothing.
                    if !self.inner.lock().unwrap().start_dialogless(&action) {
                        return;
                    }
                    self.send(action, Value::Null, None);
                    return;
                }
                let inputs: Vec<FieldInput> = action.fields.iter().map(describe::initial_input).collect();
                let fields: Vec<(describe::FieldSpec, FieldInput)> =
                    action.fields.iter().cloned().zip(inputs.iter().cloned()).collect();
                let title = action.label.clone();
                let confirm = action.confirm.clone();
                let style = if action.style == "danger" { "danger" } else { "primary" };
                self.log(&format!("dialog: {title}"));
                let prefill = action.prefill.clone();
                let reading = prefill.is_some();
                // An editor that starts from current values opens "reading" and cannot be
                // sent until they have arrived: saving defaults over real values would
                // replace them.
                let id = self.dialog_ids.fetch_add(1, Ordering::Relaxed) + 1;
                self.inner.lock().unwrap().dialog = Some(Dialog {
                    id,
                    action: action.clone(),
                    was: inputs.clone(),
                    inputs,
                    talk: None,
                    sending: reading,
                    drawing: false,
                });
                self.on_ui(move |ui| {
                    ui.set_dialog_title(shared(&title));
                    ui.set_dialog_confirm(shared(&confirm));
                    ui.set_dialog_fields(model(if reading {
                        Vec::new()
                    } else {
                        fields.iter().map(|(f, i)| field_item(f, i)).collect()
                    }));
                    ui.set_dialog_error(SharedString::default());
                    ui.set_dialog_ok(shared(&title));
                    ui.set_dialog_style(shared(style));
                    ui.set_dialog_wait(shared(if reading { "Reading…" } else { "Sending…" }));
                    ui.set_dialog_busy(reading);
                    ui.set_dialog_open(true);
                });
                if let Some(prefill) = prefill {
                    let core = Arc::clone(self);
                    self.rt.spawn(async move { core.fill_dialog(id, action, prefill.path).await });
                }
            }
        }
    }

    /// Read an editor's starting values from the route the action names, and show them.
    /// If they cannot be read the editor closes: it must not offer to save blanks.
    async fn fill_dialog(self: &Arc<Self>, id: u64, action: ActionSpec, path: String) {
        let answer = daemon::request_status(&self.state, Method::GET, &path, None).await;
        let read = match answer {
            Ok((status, v)) if status.is_success() => Ok(v),
            Ok((status, v)) => Err(format!(
                "{}: the current values could not be read ({status}). {}",
                action.label,
                v.get("error").and_then(Value::as_str).unwrap_or_default()
            )),
            Err(e) => Err(format!("{}: the current values could not be read. {e}", action.label)),
        };
        let mut inner = self.inner.lock().unwrap();
        // Still the same dialog? The operator may have cancelled while the read was in flight,
        // and even opened the same editor again: that one reads its own values.
        let Some(d) = inner.dialog.as_mut().filter(|d| d.id == id) else { return };
        match read {
            Ok(v) => {
                d.inputs = describe::prefilled_inputs(&action, &v);
                d.was = d.inputs.clone();
                d.sending = false;
                // Not sendable until the values read are the values shown.
                d.drawing = true;
                let fields: Vec<(describe::FieldSpec, FieldInput)> =
                    action.fields.iter().cloned().zip(d.inputs.iter().cloned()).collect();
                drop(inner);
                let core = Arc::clone(self);
                self.on_ui(move |ui| {
                    ui.set_dialog_fields(model(fields.iter().map(|(f, i)| field_item(f, i)).collect()));
                    ui.set_dialog_wait(shared("Sending…"));
                    ui.set_dialog_busy(false);
                    core.drawn(id);
                });
            }
            Err(why) => {
                inner.dialog = None;
                drop(inner);
                self.on_ui(|ui| ui.set_dialog_open(false));
                self.status("bad", why);
            }
        }
    }

    fn dialog_input(&self, index: i32, input: FieldInput) {
        let mut inner = self.inner.lock().unwrap();
        if let Some(d) = inner.dialog.as_mut() {
            if let Some(slot) = usize::try_from(index).ok().and_then(|i| d.inputs.get_mut(i)) {
                *slot = input;
            }
        }
    }

    fn dialog_cancel(&self) {
        self.inner.lock().unwrap().dialog = None;
        self.on_ui(|ui| ui.set_dialog_open(false));
    }

    /// Put a question in dialog `id`: its text and a button to go on. The inputs are put
    /// away while it is asked; Cancel drops the whole action, as "no" does on the dashboard.
    /// The caller set the dialog's `drawing`; it is cleared here once the question is on
    /// screen, and only then does a press answer it.
    fn show_question(self: &Arc<Self>, id: u64, text: String) {
        self.log(&format!("question: {text}"));
        let core = Arc::clone(self);
        self.on_ui(move |ui| {
            ui.set_dialog_fields(model(Vec::new()));
            ui.set_dialog_confirm(shared(&text));
            ui.set_dialog_error(SharedString::default());
            ui.set_dialog_ok(shared("Yes, continue"));
            ui.set_dialog_busy(false);
            core.drawn(id);
        });
    }

    /// What dialog `id` was waiting to show is on screen: presses count again.
    fn drawn(&self, id: u64) {
        self.inner.lock().unwrap().mark_drawn(id);
    }

    /// The dialog's button: see `Inner::press`.
    fn dialog_ok(self: &Arc<Self>) {
        let Some(next) = self.inner.lock().unwrap().press() else { return };
        match next {
            Next::Refused(e) => self.on_ui(move |ui| ui.set_dialog_error(shared(&e))),
            Next::Ask(id, question) => self.show_question(id, question),
            Next::Send(id, action, body) => {
                self.on_ui(|ui| {
                    ui.set_dialog_error(SharedString::default());
                    ui.set_dialog_busy(true);
                });
                self.send(action, body, Some(id));
            }
        }
    }

    /// An `each` action: the same request once per item, every item attempted, nothing
    /// overridden. What the daemon refused is reported in its own words.
    async fn send_each(&self, action: &ActionSpec, items: &[String], body: Option<Value>) -> describe::Outcome {
        let method = Method::from_bytes(action.method.as_bytes()).unwrap_or(Method::POST);
        let mut refused = Vec::new();
        for item in items {
            let path = match describe::each_path(&action.path, item) {
                Ok(path) => path,
                Err(e) => {
                    refused.push(format!("{item}: {e}"));
                    continue;
                }
            };
            match daemon::request_status(&self.state, method.clone(), &path, body.clone()).await {
                Ok((status, _)) if status.is_success() => {}
                Ok((status, v)) => refused.push(format!(
                    "{item}: {}",
                    v.get("error").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| status.to_string())
                )),
                Err(e) => refused.push(format!("{item}: {e}")),
            }
        }
        describe::each_outcome(action, items.len(), &refused)
    }

    /// Send one action to the route the daemon named, and report what the daemon said.
    /// `dialog` is the id of the dialog it was sent from (`None` for an action without one):
    /// the answer touches that dialog only, never another one opened in the meantime.
    fn send(self: &Arc<Self>, action: ActionSpec, body: Value, dialog: Option<u64>) {
        let core = Arc::clone(self);
        self.rt.spawn(async move {
            let method = Method::from_bytes(action.method.as_bytes()).unwrap_or(Method::POST);
            let body = if body.is_null() { None } else { Some(body) };
            let outcome = if let Some(items) = &action.each {
                core.send_each(&action, items, body).await
            } else {
                let answer = daemon::request_status(&core.state, method, &action.path, body).await;
                // A refusal the description has a question for: ask it; "yes" sends again.
                if let (Ok((status, v)), Some(id)) = (&answer, dialog) {
                    let question = core.inner.lock().unwrap().follow_up(id, status.as_u16(), v);
                    if let Some(question) = question {
                        core.show_question(id, question);
                        return;
                    }
                }
                match answer {
                    Ok((status, v)) => describe::outcome(&action, status.as_u16(), &v),
                    Err(e) => describe::Outcome {
                        tone: "bad",
                        text: format!("{}: not sent. {e}", action.label),
                        settled: false,
                    },
                }
            };
            // Refused: back to the inputs as they were typed, with the reason shown there.
            let after = core.inner.lock().unwrap().settle(&action, dialog, outcome.settled);
            let (tone, text) = (outcome.tone, outcome.text);
            let ui_core = Arc::clone(&core);
            core.on_ui(move |ui| match after {
                After::Elsewhere => {
                    // Whatever dialog is open now belongs to something else: leave it be.
                    ui.set_status_tone(shared(tone));
                    ui.set_status_text(shared(&text));
                }
                After::Closed => {
                    ui.set_dialog_busy(false);
                    ui.set_dialog_open(false);
                    ui.set_status_tone(shared(tone));
                    ui.set_status_text(shared(&text));
                }
                After::Reopened(fields, confirm, label) => {
                    // Refused: keep the dialog and what was typed, and say why right there.
                    ui.set_dialog_busy(false);
                    ui.set_dialog_fields(model(fields.iter().map(|(f, i)| field_item(f, i)).collect()));
                    ui.set_dialog_confirm(shared(&confirm));
                    ui.set_dialog_ok(shared(&label));
                    ui.set_dialog_error(shared(&text));
                    if let Some(id) = dialog {
                        ui_core.drawn(id);
                    }
                }
            });
            // Re-read rather than patch: the daemon is the only source of what is true now.
            core.load_manifest().await;
            core.load_screen(false).await;
            // Some screens are built from the daemon's cached snapshot, which catches up a
            // moment after a change: look again soon instead of waiting a whole interval.
            let soon = Instant::now() + Duration::from_secs(2);
            let mut inner = core.inner.lock().unwrap();
            inner.next_screen_refresh = Some(soon);
            inner.next_manifest_refresh = Some(soon);
        });
    }

    fn attention(self: &Arc<Self>, index: i32) {
        let target = {
            let inner = self.inner.lock().unwrap();
            usize::try_from(index)
                .ok()
                .and_then(|i| inner.manifest.attention.get(i).cloned())
        };
        if let Some(a) = target {
            self.select_screen(a.screen, Some(a.params), "a Review button on a waiting-decision banner was pressed");
        }
    }
}

fn vault_text() -> String {
    let v = session::vault_status();
    if v.exists {
        format!("Vault: {}", v.path)
    } else if v.import_available {
        format!(
            "No vault yet at {}. The daemon's operator credential on this machine will be \
             imported into a new vault, protected by the passphrase you enter now.",
            v.path
        )
    } else {
        format!(
            "No vault at {}. Create one with the Hestia desktop app, or set HESTIA_APP_VAULT \
             to an existing vault file.",
            v.path
        )
    }
}

/// What the command line and environment asked for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Options {
    /// `--daemon <url>` or `HESTIA_APP_DAEMON`: the daemon address, instead of the remembered one.
    pub daemon: Option<String>,
    /// `--screen <id>`: the screen to open after sign-in, instead of the first.
    pub screen: Option<String>,
    /// `HESTIA_APP_LOG=1`: one line on stderr per sign-in and per screen drawn. Never a secret.
    pub log: bool,
}

pub const USAGE: &str = "\
hestia-app-slint: the Hestia app without a web engine

Usage: hestia-app-slint [--daemon <url>] [--screen <id>]

  --daemon <url>   daemon address (default: the last one used, else http://127.0.0.1:7711)
  --screen <id>    screen to open after sign-in (for example govern.ledger)
  --version        print the version
  --help           print this text

Environment:
  HESTIA_APP_DAEMON   same as --daemon
  HESTIA_APP_VAULT    identity vault file (default: the Hestia desktop app's vault)
  HESTIA_APP_LOG=1    log sign-in and screen reads to stderr
";

/// Read the command line. `Err` carries text to print: the usage, the version, or what was
/// wrong.
pub fn parse_args(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--daemon" => options.daemon = Some(args.next().ok_or("--daemon needs an address")?),
            "--screen" => options.screen = Some(args.next().ok_or("--screen needs a screen id")?),
            "--version" | "-V" => return Err(format!("hestia-app-slint {}", handshake::APP_VERSION)),
            "--help" | "-h" => return Err(USAGE.to_string()),
            other => return Err(format!("unknown argument: {other}\n\n{USAGE}")),
        }
    }
    Ok(options)
}

/// Open the window and run until it is closed.
pub fn run(mut options: Options) -> Result<(), String> {
    if options.daemon.is_none() {
        options.daemon = std::env::var("HESTIA_APP_DAEMON").ok().filter(|u| !u.is_empty());
    }
    options.log = std::env::var("HESTIA_APP_LOG").is_ok_and(|v| !v.is_empty() && v != "0");

    // The software renderer is the only one compiled in; select it by name so a stray
    // SLINT_BACKEND in the environment cannot ask for one that is not there.
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()
        .map_err(|e| format!("cannot start the window system: {e}"))?;
    // Before the window is shown. Only Wayland and X11 use it; a failure costs the dock icon
    // on Wayland, not the app, so it is not fatal.
    if let Err(e) = slint::set_xdg_app_id(DESKTOP_ID) {
        eprintln!("hestia-app-slint: cannot set the desktop id: {e}");
    }

    let ui = AppWindow::new().map_err(|e| format!("cannot create the window: {e}"))?;
    ui.set_window_icon(window_icon());
    // One worker is plenty: the app makes a handful of small requests.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .max_blocking_threads(2)
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the network runtime: {e}"))?;

    let state = Arc::new(AppState::new());
    let url = options
        .daemon
        .clone()
        .or_else(session::load_daemon_url)
        .unwrap_or_else(|| crate::state::DEFAULT_DAEMON_URL.to_string());

    ui.set_app_version(shared(handshake::APP_VERSION));
    ui.set_daemon_url(shared(&url));
    ui.set_vault_text(shared(&vault_text()));

    let core = Arc::new(Core {
        state,
        rt: rt.handle().clone(),
        ui: ui.as_weak(),
        options,
        http_accepted: Mutex::new(None),
        dialog_ids: AtomicU64::new(0),
        inner: Mutex::new(Inner::default()),
    });

    let logic = ui.global::<Logic>();
    {
        let core = Arc::clone(&core);
        logic.on_connect(move |url| core.connect(url.to_string()));
    }
    {
        let core = Arc::clone(&core);
        let weak = ui.as_weak();
        logic.on_sign_in(move |passphrase| {
            let url = weak.upgrade().map(|ui| ui.get_daemon_url().to_string()).unwrap_or_default();
            core.sign_in(url, passphrase.to_string());
        });
    }
    {
        let core = Arc::clone(&core);
        let weak = ui.as_weak();
        logic.on_accept_http(move |accepted| {
            let url = weak.upgrade().map(|ui| ui.get_daemon_url().to_string()).unwrap_or_default();
            core.accept_http(url, accepted);
        });
    }
    {
        let core = Arc::clone(&core);
        logic.on_sign_out(move || core.sign_out(None));
    }
    {
        let core = Arc::clone(&core);
        logic.on_select_screen(move |id| {
            core.select_screen(id.to_string(), None, "chosen in the navigation list (a click)")
        });
    }
    {
        let core = Arc::clone(&core);
        logic.on_run_op(move |index| core.run_op(index));
    }
    {
        let core = Arc::clone(&core);
        logic.on_refresh(move || core.refresh());
    }
    {
        let core = Arc::clone(&core);
        logic.on_attention(move |index| core.attention(index));
    }
    {
        let weak = ui.as_weak();
        logic.on_dismiss_status(move || {
            if let Some(ui) = weak.upgrade() {
                ui.set_status_text(SharedString::default());
            }
        });
    }
    {
        let core = Arc::clone(&core);
        logic.on_dialog_text(move |index, text| core.dialog_input(index, FieldInput::Text(text.to_string())));
    }
    {
        let core = Arc::clone(&core);
        logic.on_dialog_bool(move |index, on| core.dialog_input(index, FieldInput::Bool(on)));
    }
    {
        let core = Arc::clone(&core);
        logic.on_dialog_select(move |index, choice| {
            core.dialog_input(index, FieldInput::Choice(usize::try_from(choice).unwrap_or(0)))
        });
    }
    {
        let core = Arc::clone(&core);
        logic.on_dialog_ok(move || core.dialog_ok());
    }
    {
        let core = Arc::clone(&core);
        logic.on_dialog_cancel(move || core.dialog_cancel());
    }

    // Check the remembered daemon straight away, so the sign-in view opens with an answer.
    core.connect(url);

    let timer = slint::Timer::default();
    {
        let core = Arc::clone(&core);
        timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || core.tick());
    }

    let result = ui.run();
    // Requests still in flight are abandoned: the window is gone and nobody would read them.
    rt.shutdown_background();
    result.map_err(|e| format!("the window stopped with an error: {e}"))
}

#[cfg(test)]
mod tests {
    //! Only what can run without a display: the window itself is exercised by the workflow's
    //! live job, which signs in to a real daemon under a virtual display.
    use super::*;

    fn args(list: &[&str]) -> Result<Options, String> {
        parse_args(list.iter().map(|s| s.to_string()))
    }

    fn open(inner: &mut Inner, id: u64, action: &ActionSpec) {
        let inputs: Vec<FieldInput> = action.fields.iter().map(describe::initial_input).collect();
        inner.dialog = Some(Dialog {
            id,
            action: action.clone(),
            was: inputs.clone(),
            inputs,
            talk: None,
            sending: false,
            drawing: false,
        });
    }

    fn asked(next: Option<Next>) -> Option<String> {
        match next {
            Some(Next::Ask(_, q)) => Some(q),
            _ => None,
        }
    }

    /// Two quick presses: the second comes before the first question is drawn, so it
    /// answers nothing. Each question needs a press made after it was on screen.
    #[test]
    fn each_press_answers_only_the_question_that_was_shown() {
        let loosen = describe::parse_action(&serde_json::json!({
            "label": "Loosen", "method": "POST", "path": "/api/policy/preset",
            "ask": [{"text": "This loosens every member. Continue?"}, {"text": "Really?"}],
        }));
        let mut inner = Inner::default();
        open(&mut inner, 7, &loosen);
        assert_eq!(asked(inner.press()).as_deref(), Some("This loosens every member. Continue?"));
        assert!(inner.press().is_none(), "a press before the question was drawn stepped past it");
        inner.mark_drawn(7);
        assert_eq!(asked(inner.press()).as_deref(), Some("Really?"));
        assert!(inner.press().is_none());
        inner.mark_drawn(8);
        assert!(inner.press().is_none(), "another dialog's draw does not release this one");
        inner.mark_drawn(7);
        assert!(matches!(inner.press(), Some(Next::Send(7, _, _))));
        assert!(inner.press().is_none(), "sent twice");
    }

    /// An action without a dialog is answered while a different dialog is open: the answer
    /// reports in the status line and leaves that dialog, and what was typed in it, alone.
    #[test]
    fn a_late_answer_touches_only_the_dialog_it_was_sent_from() {
        let approve = describe::parse_action(&serde_json::json!({
            "label": "Approve", "method": "POST", "path": "/api/scope/approve",
        }));
        let add = describe::parse_action(&serde_json::json!({
            "label": "Add", "method": "POST", "path": "/api/vault", "body": {"name": {"$field": "name"}},
            "fields": [{"name": "name", "type": "text", "required": true}],
            "follow_up": [{"status": 409, "has": "exists", "resend": {"replace": true}, "text": "Replace it?"}],
        }));
        let mut inner = Inner::default();
        assert!(inner.start_dialogless(&approve));
        open(&mut inner, 3, &add);
        inner.dialog.as_mut().unwrap().inputs = vec![FieldInput::Text("typed".into())];

        assert!(inner.follow_up(2, 409, &serde_json::json!({"exists": true})).is_none());
        assert!(matches!(inner.settle(&approve, None, true), After::Elsewhere));
        assert!(matches!(inner.settle(&add, Some(2), false), After::Elsewhere));
        let d = inner.dialog.as_ref().expect("the open dialog was closed by another action's answer");
        assert_eq!(d.id, 3);
        assert_eq!(d.inputs, vec![FieldInput::Text("typed".into())]);

        // Its own answer does reach it.
        assert!(matches!(inner.press(), Some(Next::Send(3, _, _))));
        assert_eq!(
            inner.follow_up(3, 409, &serde_json::json!({"exists": true})).as_deref(),
            Some("Replace it?")
        );
        inner.mark_drawn(3);
        assert!(matches!(inner.press(), Some(Next::Send(3, _, _))), "yes sends again");
        assert!(matches!(inner.settle(&add, Some(3), true), After::Closed));
        assert!(inner.dialog.is_none());
    }

    #[test]
    fn an_action_without_a_dialog_is_not_sent_again_while_in_flight() {
        let approve = describe::parse_action(&serde_json::json!({
            "label": "Approve", "method": "POST", "path": "/api/scope/approve",
        }));
        let mut inner = Inner::default();
        assert!(inner.start_dialogless(&approve));
        assert!(!inner.start_dialogless(&approve), "a double press sent it twice");
        assert!(matches!(inner.settle(&approve, None, false), After::Elsewhere));
        assert!(inner.start_dialogless(&approve), "answered: it can be sent again");
    }

    #[test]
    fn the_command_line_names_a_daemon_and_a_screen() {
        assert_eq!(args(&[]).unwrap(), Options::default());
        let o = args(&["--daemon", "http://box:7711", "--screen", "govern.ledger"]).unwrap();
        assert_eq!(o.daemon.as_deref(), Some("http://box:7711"));
        assert_eq!(o.screen.as_deref(), Some("govern.ledger"));
        assert!(args(&["--daemon"]).unwrap_err().contains("needs an address"));
        assert!(args(&["--frobnicate"]).unwrap_err().contains("unknown argument"));
        assert!(args(&["--version"]).unwrap_err().starts_with("hestia-app-slint "));
    }

    #[test]
    fn navigation_groups_screens_under_a_header_and_marks_the_current_one() {
        let manifest = describe::parse_manifest(&serde_json::json!({
            "vocabulary": 1,
            "screens": [
                {"id": "agents", "title": "Agents", "group": "", "order": 10},
                {"id": "govern.ledger", "title": "Ledger", "group": "Govern", "order": 40},
                {"id": "govern.vault", "title": "Vault", "group": "Govern", "order": 90},
            ],
        }));
        let nav = nav_items(&manifest, "govern.vault");
        let shape: Vec<(String, bool, bool)> =
            nav.iter().map(|n| (n.title.to_string(), n.header, n.selected)).collect();
        assert_eq!(
            shape,
            [
                ("Agents".to_string(), false, false),
                ("GOVERN".to_string(), true, false),
                ("Ledger".to_string(), false, false),
                ("Vault".to_string(), false, true),
            ]
        );
    }
}
