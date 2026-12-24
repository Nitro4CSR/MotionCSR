//! Linux launcher window (2026-10-08): the same window as on Windows, built with GTK 3.
//!
//! GTK is loaded at run time (`dlopen("libgtk-3.so.0")`), so the program builds without GTK
//! development files and still runs where GTK (or a display) is missing: `available()` is then
//! false and the launcher keeps its console mode.  Colours follow the desktop through the XDG
//! desktop portal (`org.freedesktop.appearance`: `color-scheme` and `accent-color`, GNOME 47+,
//! KDE Plasma 6 and others), with the GTK theme as fallback: a dark theme name means dark mode and
//! the theme's selection colour stands in for the accent colour.

use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_ulong, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

type P = *mut c_void;

unsafe extern "C" {
    fn dlopen(file: *const c_char, flags: c_int) -> P;
    fn dlsym(handle: P, name: *const c_char) -> P;
}
const RTLD_NOW: c_int = 2;
const RTLD_GLOBAL: c_int = 0x100;

/// The launcher's view of the program (same as the Windows window's).
pub struct Hooks {
    /// (running, status line, url if running, jobs line)
    pub status: fn() -> (bool, String, Option<String>, String),
    /// (scope is network, port, threads text, Player ID)
    pub settings: fn() -> (bool, u16, String, String),
    /// new log lines after the given sequence number, and the newest number
    pub log_since: fn(u64) -> (Vec<String>, u64),
    pub toggle_server: fn(),
    pub open_browser: fn(),
    pub update_data: fn(),
    /// (network, port, threads text, Player ID text) -> applied
    pub apply: fn(bool, u16, String, String),
    /// running jobs that closing the window would stop
    pub busy_jobs: fn() -> usize,
    /// colours: 0 = as the system, 1 = light, 2 = dark
    pub theme: fn() -> u8,
    pub set_theme: fn(u8),
    /// the online result cache: on?, switch, the note beside the switch
    pub online: fn() -> bool,
    pub set_online: fn(bool),
    pub online_note: fn(bool) -> &'static str,
    /// release channel: 0 = Stable, 1 = Nightly; what the update check found (text, a download?)
    pub update_channel: fn() -> u8,
    pub set_update_channel: fn(u8),
    pub update_status: fn() -> (String, bool),
    pub download_update: fn(),
}

macro_rules! api {
    ($($name:ident : fn($($a:ty),*) $(-> $r:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Api {
            $($name: unsafe extern "C" fn($($a),*) $(-> $r)?,)*
            g_object_set: unsafe extern "C" fn(P, *const c_char, ...),
            g_object_get: unsafe extern "C" fn(P, *const c_char, ...),
            gtk_message_dialog_new: unsafe extern "C" fn(P, c_int, c_int, c_int, *const c_char, ...) -> P,
        }
        impl Api {
            /// Every symbol, or None when one is missing.
            unsafe fn load(h: P) -> Option<Api> {
                unsafe fn sym(h: P, name: &str) -> Option<P> {
                    let c = CString::new(name).ok()?;
                    // SAFETY: a valid handle and a NUL-terminated name.
                    let p = unsafe { dlsym(h, c.as_ptr()) };
                    (!p.is_null()).then_some(p)
                }
                // SAFETY: each symbol is the C function of that name, with the declared signature.
                unsafe {
                    Some(Api {
                        $($name: std::mem::transmute::<P, unsafe extern "C" fn($($a),*) $(-> $r)?>(
                            sym(h, stringify!($name))?
                        ),)*
                        g_object_set: std::mem::transmute::<P, unsafe extern "C" fn(P, *const c_char, ...)>(
                            sym(h, "g_object_set")?
                        ),
                        g_object_get: std::mem::transmute::<P, unsafe extern "C" fn(P, *const c_char, ...)>(
                            sym(h, "g_object_get")?
                        ),
                        gtk_message_dialog_new: std::mem::transmute::<
                            P,
                            unsafe extern "C" fn(P, c_int, c_int, c_int, *const c_char, ...) -> P,
                        >(sym(h, "gtk_message_dialog_new")?),
                    })
                }
            }
        }
    };
}

/// Storage for a `GtkTextIter` (80 bytes on 64-bit targets; generously sized and aligned).
#[repr(C, align(8))]
struct TextIter([u64; 16]);
impl TextIter {
    fn new() -> Self {
        TextIter([0; 16])
    }
}

api! {
    gtk_init_check: fn(*mut c_int, *mut P) -> c_int;
    g_set_prgname: fn(*const c_char);
    g_set_application_name: fn(*const c_char);
    gtk_window_new: fn(c_int) -> P;
    gtk_window_set_title: fn(P, *const c_char);
    gtk_window_set_default_size: fn(P, c_int, c_int);
    gtk_window_set_icon: fn(P, P);
    gtk_window_set_default_icon: fn(P);
    gtk_box_new: fn(c_int, c_int) -> P;
    gtk_box_pack_start: fn(P, P, c_int, c_int, c_uint);
    gtk_box_pack_end: fn(P, P, c_int, c_int, c_uint);
    gtk_container_add: fn(P, P);
    gtk_container_set_border_width: fn(P, c_uint);
    gtk_label_new: fn(*const c_char) -> P;
    gtk_label_set_text: fn(P, *const c_char);
    gtk_label_set_markup: fn(P, *const c_char);
    gtk_label_set_xalign: fn(P, f32);
    gtk_label_set_ellipsize: fn(P, c_int);
    gtk_button_new_with_label: fn(*const c_char) -> P;
    gtk_button_set_label: fn(P, *const c_char);
    gtk_combo_box_text_new: fn() -> P;
    gtk_combo_box_text_append_text: fn(P, *const c_char);
    gtk_combo_box_set_active: fn(P, c_int);
    gtk_combo_box_get_active: fn(P) -> c_int;
    gtk_switch_new: fn() -> P;
    gtk_switch_set_active: fn(P, c_int);
    gtk_switch_get_active: fn(P) -> c_int;
    gtk_widget_set_valign: fn(P, c_int);
    gtk_entry_new: fn() -> P;
    gtk_entry_set_text: fn(P, *const c_char);
    gtk_entry_get_text: fn(P) -> *const c_char;
    gtk_entry_set_width_chars: fn(P, c_int);
    gtk_entry_set_input_purpose: fn(P, c_int);
    gtk_scrolled_window_new: fn(P, P) -> P;
    gtk_text_view_new: fn() -> P;
    gtk_text_view_get_buffer: fn(P) -> P;
    gtk_text_view_set_editable: fn(P, c_int);
    gtk_text_view_set_cursor_visible: fn(P, c_int);
    gtk_text_view_set_monospace: fn(P, c_int);
    gtk_text_view_set_wrap_mode: fn(P, c_int);
    gtk_text_view_set_left_margin: fn(P, c_int);
    gtk_text_view_scroll_mark_onscreen: fn(P, P);
    gtk_text_buffer_get_end_iter: fn(P, *mut TextIter);
    gtk_text_buffer_get_start_iter: fn(P, *mut TextIter);
    gtk_text_buffer_get_iter_at_offset: fn(P, *mut TextIter, c_int);
    gtk_text_buffer_insert: fn(P, *mut TextIter, *const c_char, c_int);
    gtk_text_buffer_delete: fn(P, *mut TextIter, *mut TextIter);
    gtk_text_buffer_get_char_count: fn(P) -> c_int;
    gtk_text_buffer_create_mark: fn(P, *const c_char, *const TextIter, c_int) -> P;
    gtk_text_buffer_move_mark: fn(P, P, *const TextIter);
    gtk_widget_show_all: fn(P);
    gtk_widget_set_sensitive: fn(P, c_int);
    gtk_widget_get_style_context: fn(P) -> P;
    gtk_widget_set_tooltip_text: fn(P, *const c_char);
    gtk_widget_destroy: fn(P);
    gtk_style_context_add_class: fn(P, *const c_char);
    gtk_css_provider_new: fn() -> P;
    gtk_css_provider_load_from_data: fn(P, *const c_char, isize, *mut P) -> c_int;
    gtk_style_context_add_provider_for_screen: fn(P, P, c_uint);
    gdk_screen_get_default: fn() -> P;
    gtk_settings_get_default: fn() -> P;
    gtk_main: fn();
    gtk_main_quit: fn();
    gtk_main_level: fn() -> c_uint;
    gtk_dialog_run: fn(P) -> c_int;
    g_signal_connect_data: fn(P, *const c_char, P, P, P, c_int) -> c_ulong;
    g_timeout_add: fn(c_uint, extern "C" fn(P) -> c_int, P) -> c_uint;
    g_idle_add: fn(extern "C" fn(P) -> c_int, P) -> c_uint;
    g_markup_escape_text: fn(*const c_char, isize) -> *mut c_char;
    g_free: fn(P);
    g_error_free: fn(P);
    g_bus_get_sync: fn(c_int, P, *mut P) -> P;
    g_dbus_connection_call_sync: fn(P, *const c_char, *const c_char, *const c_char, *const c_char, P, P, c_int, c_int, P, *mut P) -> P;
    g_variant_new_string: fn(*const c_char) -> P;
    g_variant_new_tuple: fn(*const P, usize) -> P;
    g_variant_get_child_value: fn(P, usize) -> P;
    g_variant_is_of_type: fn(P, *const c_char) -> c_int;
    g_variant_get_variant: fn(P) -> P;
    g_variant_get_uint32: fn(P) -> u32;
    g_variant_get_double: fn(P) -> f64;
    g_variant_n_children: fn(P) -> usize;
    g_variant_unref: fn(P);
    gdk_pixbuf_loader_new: fn() -> P;
    gdk_pixbuf_loader_write: fn(P, *const u8, usize, *mut P) -> c_int;
    gdk_pixbuf_loader_close: fn(P, *mut P) -> c_int;
    gdk_pixbuf_loader_get_pixbuf: fn(P) -> P;
}

// SAFETY: plain function pointers, valid for the life of the process (the library is never closed).
unsafe impl Send for Api {}
unsafe impl Sync for Api {}

static API: OnceLock<Option<Api>> = OnceLock::new();
/// GTK is initialised (on the thread that called `available`, the program's main thread).
static INIT: AtomicBool = AtomicBool::new(false);
static MAIN_THREAD: OnceLock<std::thread::ThreadId> = OnceLock::new();

fn api() -> &'static Api {
    API.get().and_then(Option::as_ref).expect("GTK loaded")
}

fn cs(s: &str) -> CString {
    CString::new(s.replace('\0', " ")).unwrap_or_default()
}

/// Whether the window can be shown: a display, GTK 3 and its initialisation.  Call once, from
/// the main thread, before `run`.
pub fn available() -> bool {
    if INIT.load(Ordering::Relaxed) {
        return true;
    }
    let display = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|v| std::env::var_os(v).is_some_and(|x| !x.is_empty()));
    if !display {
        return false;
    }
    let api = API.get_or_init(|| {
        for lib in ["libgtk-3.so.0", "libgtk-3.so"] {
            let c = cs(lib);
            // SAFETY: dlopen with a NUL-terminated name.
            let h = unsafe { dlopen(c.as_ptr(), RTLD_NOW | RTLD_GLOBAL) };
            if !h.is_null() {
                // SAFETY: the handle of the GTK library.
                return unsafe { Api::load(h) };
            }
        }
        None
    });
    let Some(a) = api.as_ref() else { return false };
    // SAFETY: GTK calls on the main thread, before any other GTK call.
    let ok = unsafe {
        // the program name is the window's class / app id (taskbar grouping, .desktop file)
        (a.g_set_prgname)(c"motion-csr".as_ptr());
        (a.g_set_application_name)(c"Motion CSR".as_ptr());
        (a.gtk_init_check)(std::ptr::null_mut(), std::ptr::null_mut()) != 0
    };
    if ok {
        let _ = MAIN_THREAD.set(std::thread::current().id());
        INIT.store(true, Ordering::Relaxed);
    }
    ok
}

/// An error message: a dialog when the window runs (from any thread), else on stderr.
pub fn error_box(text: &str) {
    eprintln!("error: {text}");
    if !INIT.load(Ordering::Relaxed) {
        return;
    }
    let a = api();
    let on_main = MAIN_THREAD.get() == Some(&std::thread::current().id());
    // SAFETY: GTK calls only on the main thread; other threads hand the message to its loop.
    unsafe {
        if on_main && (a.gtk_main_level)() == 0 {
            show_error(cs(text));
        } else {
            let boxed = Box::into_raw(Box::new(cs(text))) as P;
            (a.g_idle_add)(error_idle, boxed);
        }
    }
}

extern "C" fn error_idle(data: P) -> c_int {
    // SAFETY: the box made by `error_box`, taken back once.
    let text = unsafe { Box::from_raw(data as *mut CString) };
    unsafe { show_error(*text) };
    0 // G_SOURCE_REMOVE
}

unsafe fn show_error(text: CString) {
    let a = api();
    let parent = UI.with(|u| {
        u.borrow()
            .as_ref()
            .map_or(std::ptr::null_mut(), |u| u.window)
    });
    unsafe {
        // GTK_DIALOG_MODAL = 1, GTK_MESSAGE_ERROR = 3, GTK_BUTTONS_OK = 1
        let d = (a.gtk_message_dialog_new)(parent, 1, 3, 1, c"%s".as_ptr(), text.as_ptr());
        (a.gtk_window_set_title)(d, c"Motion CSR".as_ptr());
        (a.gtk_dialog_run)(d);
        (a.gtk_widget_destroy)(d);
    }
}

struct Ui {
    hooks: Hooks,
    window: P,
    status: P,
    jobs: P,
    toggle: P,
    open: P,
    scope: P,
    port: P,
    threads: P,
    player: P,
    player_note: P,
    online: P,
    online_note: P,
    release: P,
    get_update: P,
    release_note: P,
    theme: P,
    log: P,
    buf: P,
    end_mark: P,
    css: P,
    log_seq: u64,
    last_status: String,
    last_jobs: String,
    last_running: Option<bool>,
    /// settings last put into the access / port / threads fields; the fields follow every later
    /// change (a move that failed and went back, the console, the web API)
    shown_settings: Option<(bool, u16, String, String)>,
    /// the online cache switch as last shown
    shown_online: Option<bool>,
    /// the update row as last shown (channel, text, a download?)
    shown_release: Option<(u8, String, bool)>,
    /// the GTK theme the desktop gave us, and whether it is a dark one by name
    base_theme: Option<String>,
    /// (dark, accent) last applied
    shown: Option<(bool, Option<[u8; 3]>)>,
    /// portal answers: `color-scheme` (1 = dark, 2 = light), `accent-color`
    portal: Option<(u32, Option<[u8; 3]>)>,
    portal_ok: bool,
    tick: u32,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
}

fn with_ui<R>(f: impl FnOnce(&mut Ui) -> R) -> Option<R> {
    UI.with(|u| u.try_borrow_mut().ok().and_then(|mut u| u.as_mut().map(f)))
}

unsafe fn connect(widget: P, signal: &CStr, cb: P) {
    let a = api();
    unsafe {
        (a.g_signal_connect_data)(
            widget,
            signal.as_ptr(),
            cb,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
        )
    };
}

unsafe fn add_class(widget: P, class: &CStr) {
    let a = api();
    unsafe {
        (a.gtk_style_context_add_class)((a.gtk_widget_get_style_context)(widget), class.as_ptr())
    };
}

unsafe fn label(text: &str) -> P {
    let a = api();
    let t = cs(text);
    unsafe {
        let l = (a.gtk_label_new)(t.as_ptr());
        (a.gtk_label_set_xalign)(l, 0.0);
        l
    }
}

/// The Player ID field and the note beside it (what it is for, or that it is still needed).
unsafe fn set_player(entry: P, note: P, id: &str) {
    let a = api();
    let t = cs(id);
    let n = cs(if id.is_empty() {
        "Needed for game data: your Player ID from CSR2's settings."
    } else {
        "For game data updates. It stays on this computer."
    });
    unsafe {
        (a.gtk_entry_set_text)(entry, t.as_ptr());
        (a.gtk_label_set_text)(note, n.as_ptr());
    }
}

unsafe fn button(text: &str, cb: extern "C" fn(P, P)) -> P {
    let a = api();
    let t = cs(text);
    unsafe {
        let b = (a.gtk_button_new_with_label)(t.as_ptr());
        add_class(b, c"mcsr");
        connect(b, c"clicked", cb as P);
        b
    }
}

/// Run the window until it is closed (after `available()` returned true).
pub fn run(title: &str, hooks: Hooks) {
    if !INIT.load(Ordering::Relaxed) {
        return;
    }
    let a = api();
    // SAFETY: GTK calls on the main thread after a successful gtk_init_check.
    unsafe {
        let win = (a.gtk_window_new)(0); // GTK_WINDOW_TOPLEVEL
        let t = cs(title);
        (a.gtk_window_set_title)(win, t.as_ptr());
        (a.gtk_window_set_default_size)(win, 820, 640);
        set_icon(win);
        let vbox = (a.gtk_box_new)(1, 8); // vertical
        (a.gtk_container_set_border_width)(vbox, 14);
        (a.gtk_container_add)(win, vbox);

        let status = label("Starting…");
        add_class(status, c"mcsr-status");
        (a.gtk_label_set_ellipsize)(status, 3); // PANGO_ELLIPSIZE_END
        let jobs = label("");
        (a.gtk_label_set_ellipsize)(jobs, 3);
        (a.gtk_box_pack_start)(vbox, status, 0, 0, 0);
        (a.gtk_box_pack_start)(vbox, jobs, 0, 0, 0);

        // buttons row, with the theme choice on the right
        let row1 = (a.gtk_box_new)(0, 8);
        let toggle = button("Start server", on_toggle);
        let open = button("Open in browser", on_open);
        let update = button("Update game data", on_update);
        for b in [toggle, open, update] {
            (a.gtk_box_pack_start)(row1, b, 0, 0, 0);
        }
        let theme = (a.gtk_combo_box_text_new)();
        for t in ["As system", "Light", "Dark"] {
            let c = cs(t);
            (a.gtk_combo_box_text_append_text)(theme, c.as_ptr());
        }
        (a.gtk_box_pack_end)(row1, theme, 0, 0, 0);
        (a.gtk_box_pack_end)(row1, label("Theme"), 0, 0, 0);
        (a.gtk_box_pack_start)(vbox, row1, 0, 0, 4);

        // access / port / threads row
        let row2 = (a.gtk_box_new)(0, 8);
        let scope = (a.gtk_combo_box_text_new)();
        for t in ["This computer only", "Devices on my network"] {
            let c = cs(t);
            (a.gtk_combo_box_text_append_text)(scope, c.as_ptr());
        }
        let port = (a.gtk_entry_new)();
        (a.gtk_entry_set_width_chars)(port, 6);
        (a.gtk_entry_set_input_purpose)(port, 2); // GTK_INPUT_PURPOSE_DIGITS
        let threads = (a.gtk_entry_new)();
        (a.gtk_entry_set_width_chars)(threads, 5);
        (a.gtk_entry_set_input_purpose)(threads, 2);
        (a.gtk_widget_set_tooltip_text)(threads, c"Empty: all threads".as_ptr());
        let apply = button("Apply", on_apply);
        (a.gtk_box_pack_start)(row2, label("Access"), 0, 0, 0);
        (a.gtk_box_pack_start)(row2, scope, 0, 0, 0);
        (a.gtk_box_pack_start)(row2, label("Port"), 0, 0, 8);
        (a.gtk_box_pack_start)(row2, port, 0, 0, 0);
        (a.gtk_box_pack_start)(row2, label("Threads"), 0, 0, 8);
        (a.gtk_box_pack_start)(row2, threads, 0, 0, 0);
        (a.gtk_box_pack_start)(row2, apply, 0, 0, 8);
        (a.gtk_box_pack_start)(vbox, row2, 0, 0, 0);

        // Player ID row (2026-12-18), applied with the row above
        let row3 = (a.gtk_box_new)(0, 8);
        let player = (a.gtk_entry_new)();
        (a.gtk_entry_set_width_chars)(player, 16);
        (a.gtk_entry_set_input_purpose)(player, 2);
        (a.gtk_widget_set_tooltip_text)(
            player,
            c"Your CSR2 Player ID (ZID), from the game's settings: the game-data update needs it"
                .as_ptr(),
        );
        let player_note = label("");
        add_class(player_note, c"dim-label");
        (a.gtk_box_pack_start)(row3, label("Player ID (ZID)"), 0, 0, 0);
        (a.gtk_box_pack_start)(row3, player, 0, 0, 0);
        (a.gtk_box_pack_start)(row3, player_note, 0, 0, 8);
        (a.gtk_box_pack_start)(vbox, row3, 0, 0, 0);

        // online cache row (2026-12-19): a switch, taking effect at once
        let row4 = (a.gtk_box_new)(0, 8);
        let online = (a.gtk_switch_new)();
        (a.gtk_widget_set_valign)(online, 3); // GTK_ALIGN_CENTER
        let online_note = label("");
        add_class(online_note, c"dim-label");
        (a.gtk_box_pack_start)(row4, label("Online cache"), 0, 0, 0);
        (a.gtk_box_pack_start)(row4, online, 0, 0, 0);
        (a.gtk_box_pack_start)(row4, online_note, 0, 0, 8);
        (a.gtk_box_pack_start)(vbox, row4, 0, 0, 0);

        // updates row: release channel, download, what the update check found
        let row5 = (a.gtk_box_new)(0, 8);
        let release = (a.gtk_combo_box_text_new)();
        for t in ["Stable", "Nightly"] {
            let c = cs(t);
            (a.gtk_combo_box_text_append_text)(release, c.as_ptr());
        }
        let get_update = button("Update", on_get_update);
        let release_note = label("");
        add_class(release_note, c"dim-label");
        (a.gtk_box_pack_start)(row5, label("Updates"), 0, 0, 0);
        (a.gtk_box_pack_start)(row5, release, 0, 0, 0);
        (a.gtk_box_pack_start)(row5, get_update, 0, 0, 0);
        (a.gtk_box_pack_start)(row5, release_note, 0, 0, 8);
        (a.gtk_box_pack_start)(vbox, row5, 0, 0, 0);

        // log
        let sw = (a.gtk_scrolled_window_new)(std::ptr::null_mut(), std::ptr::null_mut());
        let log = (a.gtk_text_view_new)();
        (a.gtk_text_view_set_editable)(log, 0);
        (a.gtk_text_view_set_cursor_visible)(log, 0);
        (a.gtk_text_view_set_monospace)(log, 1);
        (a.gtk_text_view_set_wrap_mode)(log, 3); // GTK_WRAP_WORD_CHAR
        (a.gtk_text_view_set_left_margin)(log, 6);
        add_class(log, c"mcsr-log");
        (a.gtk_container_add)(sw, log);
        add_class(sw, c"mcsr-logframe");
        (a.gtk_box_pack_start)(vbox, sw, 1, 1, 4);
        let buf = (a.gtk_text_view_get_buffer)(log);
        let mut end = TextIter::new();
        (a.gtk_text_buffer_get_end_iter)(buf, &mut end);
        let end_mark = (a.gtk_text_buffer_create_mark)(buf, c"mcsr-end".as_ptr(), &end, 0);

        // settings into the fields
        let (network, p, th, pid) = (hooks.settings)();
        (a.gtk_combo_box_set_active)(scope, network as c_int);
        let pc = cs(&p.to_string());
        (a.gtk_entry_set_text)(port, pc.as_ptr());
        let tc = cs(&th);
        (a.gtk_entry_set_text)(threads, tc.as_ptr());
        set_player(player, player_note, &pid);
        (a.gtk_combo_box_set_active)(theme, (hooks.theme)().min(2) as c_int);

        let css = (a.gtk_css_provider_new)();
        (a.gtk_style_context_add_provider_for_screen)((a.gdk_screen_get_default)(), css, 600);

        let base_theme = theme_name();
        UI.with(|u| {
            *u.borrow_mut() = Some(Ui {
                hooks,
                window: win,
                status,
                jobs,
                toggle,
                open,
                scope,
                port,
                threads,
                player,
                player_note,
                online,
                online_note,
                release,
                get_update,
                release_note,
                theme,
                log,
                buf,
                end_mark,
                css,
                log_seq: 0,
                last_status: String::new(),
                last_jobs: String::new(),
                last_running: None,
                shown_settings: None,
                shown_online: None,
                shown_release: None,
                base_theme,
                shown: None,
                portal: None,
                portal_ok: true,
                tick: 0,
            })
        });
        // (connected after the fields are set: no "changed" while building)
        connect(theme, c"changed", on_theme as P);
        connect(online, c"notify::active", on_online as P);
        connect(release, c"changed", on_channel as P);
        connect(win, c"delete-event", on_delete as P);
        connect(win, c"destroy", on_destroy as P);
        with_ui(|ui| {
            ui.portal = portal_appearance();
            ui.portal_ok = ui.portal.is_some();
            apply_theme(ui);
            refresh(ui);
        });
        (a.gtk_widget_show_all)(win);
        (a.g_timeout_add)(250, on_timer, std::ptr::null_mut());
        (a.gtk_main)();
    }
    UI.with(|u| *u.borrow_mut() = None);
}

/// The window icon from the program's icon (`app_icon.ico`, also the Windows icon).
unsafe fn set_icon(win: P) {
    static ICON: &[u8] = include_bytes!("../../../../../app_icon.ico");
    let a = api();
    unsafe {
        let loader = (a.gdk_pixbuf_loader_new)();
        let mut err: P = std::ptr::null_mut();
        let ok = (a.gdk_pixbuf_loader_write)(loader, ICON.as_ptr(), ICON.len(), &mut err) != 0;
        if !err.is_null() {
            (a.g_error_free)(err);
            err = std::ptr::null_mut();
        }
        let closed = (a.gdk_pixbuf_loader_close)(loader, &mut err) != 0;
        if !err.is_null() {
            (a.g_error_free)(err);
        }
        if ok && closed {
            let pb = (a.gdk_pixbuf_loader_get_pixbuf)(loader);
            if !pb.is_null() {
                (a.gtk_window_set_icon)(win, pb);
                (a.gtk_window_set_default_icon)(pb);
            }
        }
    }
}

/// The online cache switch and its note.
fn show_online(ui: &mut Ui, on: bool) {
    let a = api();
    let n = cs((ui.hooks.online_note)(on));
    // SAFETY: GTK calls on the main thread.
    unsafe {
        (a.gtk_switch_set_active)(ui.online, c_int::from(on));
        (a.gtk_label_set_text)(ui.online_note, n.as_ptr());
    }
    ui.shown_online = Some(on);
}

/// The update row: channel, what the check found, the download button.
fn show_release(ui: &mut Ui, now: (u8, String, bool)) {
    let a = api();
    let t = cs(&now.1);
    // SAFETY: GTK calls on the main thread.
    unsafe {
        (a.gtk_combo_box_set_active)(ui.release, c_int::from(now.0));
        (a.gtk_label_set_text)(ui.release_note, t.as_ptr());
        (a.gtk_widget_set_sensitive)(ui.get_update, c_int::from(now.2));
    }
    ui.shown_release = Some(now);
}

fn refresh(ui: &mut Ui) {
    let a = api();
    let (text, avail) = (ui.hooks.update_status)();
    let now = ((ui.hooks.update_channel)(), text, avail);
    if ui.shown_release.as_ref() != Some(&now) {
        show_release(ui, now);
    }
    let on = (ui.hooks.online)();
    if ui.shown_online != Some(on) {
        show_online(ui, on);
    }
    let st = (ui.hooks.settings)();
    if ui.shown_settings.as_ref() != Some(&st) {
        // SAFETY: GTK calls on the main thread (timer / signal callbacks).
        unsafe {
            (a.gtk_combo_box_set_active)(ui.scope, st.0 as c_int);
            let pc = cs(&st.1.to_string());
            (a.gtk_entry_set_text)(ui.port, pc.as_ptr());
            let tc = cs(&st.2);
            (a.gtk_entry_set_text)(ui.threads, tc.as_ptr());
            set_player(ui.player, ui.player_note, &st.3);
        }
        ui.shown_settings = Some(st);
    }
    let (running, status, url, jobs) = (ui.hooks.status)();
    let line = match &url {
        Some(u) => format!("{status}   {u}"),
        None => status.clone(),
    };
    // SAFETY: GTK calls on the main thread (timer / signal callbacks).
    unsafe {
        if line != ui.last_status {
            let markup = match &url {
                Some(u) => format!(
                    "{}   <a href=\"{}\">{}</a>",
                    escape(&status),
                    escape(u),
                    escape(u)
                ),
                None => escape(&status),
            };
            let m = cs(&markup);
            (a.gtk_label_set_markup)(ui.status, m.as_ptr());
            ui.last_status = line;
        }
        if jobs != ui.last_jobs {
            let j = cs(&jobs);
            (a.gtk_label_set_text)(ui.jobs, j.as_ptr());
            ui.last_jobs = jobs;
        }
        if ui.last_running != Some(running) {
            let t = cs(if running {
                "Stop server"
            } else {
                "Start server"
            });
            (a.gtk_button_set_label)(ui.toggle, t.as_ptr());
            (a.gtk_widget_set_sensitive)(ui.open, running as c_int);
            ui.last_running = Some(running);
        }
    }
    let (lines, seq) = (ui.hooks.log_since)(ui.log_seq);
    ui.log_seq = seq;
    append_log(ui, &lines);
}

fn escape(s: &str) -> String {
    let a = api();
    let c = cs(s);
    // SAFETY: g_markup_escape_text returns a new NUL-terminated string, freed with g_free.
    unsafe {
        let e = (a.g_markup_escape_text)(c.as_ptr(), -1);
        if e.is_null() {
            return String::new();
        }
        let out = CStr::from_ptr(e).to_string_lossy().into_owned();
        (a.g_free)(e as P);
        out
    }
}

fn append_log(ui: &mut Ui, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let a = api();
    let mut text = String::new();
    for l in lines {
        text.push_str(l);
        text.push('\n');
    }
    let c = cs(&text);
    // SAFETY: GTK calls on the main thread; iterators live on this stack frame.
    unsafe {
        // keep the log bounded: drop the oldest half beyond ~400k characters
        if (a.gtk_text_buffer_get_char_count)(ui.buf) > 400_000 {
            let mut s = TextIter::new();
            let mut e = TextIter::new();
            (a.gtk_text_buffer_get_start_iter)(ui.buf, &mut s);
            (a.gtk_text_buffer_get_iter_at_offset)(ui.buf, &mut e, 200_000);
            (a.gtk_text_buffer_delete)(ui.buf, &mut s, &mut e);
        }
        let mut end = TextIter::new();
        (a.gtk_text_buffer_get_end_iter)(ui.buf, &mut end);
        (a.gtk_text_buffer_insert)(ui.buf, &mut end, c.as_ptr(), -1);
        (a.gtk_text_buffer_get_end_iter)(ui.buf, &mut end);
        (a.gtk_text_buffer_move_mark)(ui.buf, ui.end_mark, &end);
        (a.gtk_text_view_scroll_mark_onscreen)(ui.log, ui.end_mark);
    }
}

// ---- colours ------------------------------------------------------------------------------------

/// The GTK theme name (`gtk-theme-name`).
fn theme_name() -> Option<String> {
    let a = api();
    // SAFETY: g_object_get of a string property returns a new string (g_free).
    unsafe {
        let st = (a.gtk_settings_get_default)();
        if st.is_null() {
            return None;
        }
        let mut name: *mut c_char = std::ptr::null_mut();
        (a.g_object_get)(
            st,
            c"gtk-theme-name".as_ptr(),
            &mut name as *mut *mut c_char,
            std::ptr::null::<c_char>(),
        );
        if name.is_null() {
            return None;
        }
        let s = CStr::from_ptr(name).to_string_lossy().into_owned();
        (a.g_free)(name as P);
        Some(s)
    }
}

/// Where GTK 3 looks for a theme's `gtk-3.0` folder.
fn theme_dir(name: &str) -> Option<std::path::PathBuf> {
    use std::path::PathBuf;
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Some(h) = std::env::var_os("HOME") {
        roots.push(PathBuf::from(&h).join(".themes"));
    }
    match std::env::var_os("XDG_DATA_HOME") {
        Some(d) if !d.is_empty() => roots.push(PathBuf::from(d).join("themes")),
        _ => {
            if let Some(h) = std::env::var_os("HOME") {
                roots.push(PathBuf::from(h).join(".local/share/themes"));
            }
        }
    }
    let dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
    for d in dirs.split(':').filter(|d| !d.is_empty()) {
        roots.push(PathBuf::from(d).join("themes"));
    }
    roots
        .into_iter()
        .map(|r| r.join(name).join("gtk-3.0"))
        .find(|p| p.join("gtk.css").is_file())
}

/// The GTK theme to use for light or dark mode, from the desktop's theme `base`: its own dark
/// variant (`gtk-dark.css`, chosen by `gtk-application-prefer-dark-theme`), else its `-dark`
/// sibling, else GTK's built-in Adwaita (which has both).  A theme that is dark by name
/// ("Adwaita-dark", "Yaru-dark", "Breeze-Dark") has its light variant under the base name.
fn theme_for(base: Option<&str>, dark: bool) -> String {
    let builtin = |n: &str| matches!(n, "Adwaita" | "HighContrast");
    let ok = |n: &str| builtin(n) || theme_dir(n).is_some();
    let base = base.unwrap_or("Adwaita");
    let lower = base.to_ascii_lowercase();
    let stripped = if lower.ends_with("-dark") || lower.ends_with("_dark") {
        Some(&base[..base.len() - 5])
    } else {
        None
    };
    let light = match stripped {
        Some(s) if ok(s) => s.to_string(),
        Some(_) if ok(base) => base.to_string(), // only the dark one is installed
        _ if ok(base) => base.to_string(),
        _ => "Adwaita".to_string(),
    };
    if !dark {
        return light;
    }
    if builtin(&light) || theme_dir(&light).is_some_and(|d| d.join("gtk-dark.css").is_file()) {
        return light;
    }
    for sib in [
        format!("{light}-dark"),
        format!("{light}-Dark"),
        format!("{light}_dark"),
    ] {
        if theme_dir(&sib).is_some() {
            return sib;
        }
    }
    if stripped.is_some() && ok(base) {
        return base.to_string();
    }
    "Adwaita".to_string()
}

/// `org.freedesktop.appearance` from the desktop portal: (`color-scheme`, `accent-color`).
fn portal_appearance() -> Option<(u32, Option<[u8; 3]>)> {
    let scheme = portal_read("color-scheme")?;
    let a = api();
    // SAFETY: GVariant accessors on values of the checked types; every reference is released.
    unsafe {
        let s = if (a.g_variant_is_of_type)(scheme, c"u".as_ptr()) != 0 {
            (a.g_variant_get_uint32)(scheme)
        } else {
            0
        };
        (a.g_variant_unref)(scheme);
        let accent = portal_read("accent-color").and_then(|v| {
            let mut rgb = None;
            if (a.g_variant_is_of_type)(v, c"(ddd)".as_ptr()) != 0
                && (a.g_variant_n_children)(v) == 3
            {
                let mut c = [0.0f64; 3];
                for (i, x) in c.iter_mut().enumerate() {
                    let ch = (a.g_variant_get_child_value)(v, i);
                    *x = (a.g_variant_get_double)(ch);
                    (a.g_variant_unref)(ch);
                }
                // out-of-range values mean "no accent colour set"
                if c.iter().all(|x| (0.0..=1.0).contains(x)) {
                    rgb = Some(c.map(|x| (x * 255.0).round() as u8));
                }
            }
            (a.g_variant_unref)(v);
            rgb
        });
        Some((s, accent))
    }
}

/// One setting of the `org.freedesktop.appearance` namespace (the value, unwrapped).
fn portal_read(key: &str) -> Option<P> {
    let a = api();
    // SAFETY: GDBus / GVariant calls with valid arguments; floating references are consumed by
    // the call, returned references released.
    unsafe {
        let mut err: P = std::ptr::null_mut();
        let bus = (a.g_bus_get_sync)(2, std::ptr::null_mut(), &mut err); // G_BUS_TYPE_SESSION
        if bus.is_null() {
            if !err.is_null() {
                (a.g_error_free)(err);
            }
            return None;
        }
        let ns = cs("org.freedesktop.appearance");
        let k = cs(key);
        let args = [
            (a.g_variant_new_string)(ns.as_ptr()),
            (a.g_variant_new_string)(k.as_ptr()),
        ];
        let params = (a.g_variant_new_tuple)(args.as_ptr(), 2);
        let ret = (a.g_dbus_connection_call_sync)(
            bus,
            c"org.freedesktop.portal.Desktop".as_ptr(),
            c"/org/freedesktop/portal/desktop".as_ptr(),
            c"org.freedesktop.portal.Settings".as_ptr(),
            c"Read".as_ptr(),
            params,
            std::ptr::null_mut(),
            0,
            300, // ms
            std::ptr::null_mut(),
            &mut err,
        );
        if ret.is_null() {
            if !err.is_null() {
                (a.g_error_free)(err);
            }
            return None;
        }
        // "(v)", where v holds the value (or, from older portals, another v)
        let mut v = (a.g_variant_get_child_value)(ret, 0);
        (a.g_variant_unref)(ret);
        while (a.g_variant_is_of_type)(v, c"v".as_ptr()) != 0 {
            let inner = (a.g_variant_get_variant)(v);
            (a.g_variant_unref)(v);
            v = inner;
        }
        Some(v)
    }
}

/// Dark mode for the theme choice: the chosen one, else the desktop's.
fn want_dark(ui: &Ui) -> bool {
    match (ui.hooks.theme)() {
        1 => false,
        2 => true,
        _ => match ui.portal {
            Some((1, _)) => true,
            Some((2, _)) => false,
            _ => {
                ui.base_theme
                    .as_deref()
                    .is_some_and(|t| t.to_ascii_lowercase().contains("dark"))
                    || std::env::var("GTK_THEME")
                        .is_ok_and(|t| t.to_ascii_lowercase().contains(":dark"))
            }
        },
    }
}

/// Take the colours of the chosen mode (or the desktop's) and the accent colour.
fn apply_theme(ui: &mut Ui) {
    let dark = want_dark(ui);
    let accent = ui.portal.and_then(|p| p.1);
    if ui.shown == Some((dark, accent)) {
        return;
    }
    ui.shown = Some((dark, accent));
    let a = api();
    // SAFETY: GTK calls on the main thread.
    unsafe {
        let st = (a.gtk_settings_get_default)();
        if !st.is_null() {
            let name = theme_for(ui.base_theme.as_deref(), dark);
            let n = cs(&name);
            (a.g_object_set)(
                st,
                c"gtk-theme-name".as_ptr(),
                n.as_ptr(),
                std::ptr::null::<c_char>(),
            );
            (a.g_object_set)(
                st,
                c"gtk-application-prefer-dark-theme".as_ptr(),
                dark as c_int,
                std::ptr::null::<c_char>(),
            );
        }
        let acc = match accent {
            Some([r, g, b]) => format!("rgb({r},{g},{b})"),
            None => "@theme_selected_bg_color".to_string(),
        };
        // a lighter shade on dark backgrounds (as the Windows window does)
        let acc = if dark {
            format!("shade({acc}, 1.4)")
        } else {
            acc
        };
        let css = format!(
            "@define-color mcsr_accent {acc};\n\
             button.mcsr {{ border: 1px solid @mcsr_accent; border-radius: 6px; padding: 4px 16px; }}\n\
             button.mcsr:hover {{ box-shadow: inset 0 0 0 1px @mcsr_accent; }}\n\
             button.mcsr:active {{ background-image: none; background-color: alpha(@mcsr_accent, 0.25); }}\n\
             button.mcsr:disabled {{ border-color: alpha(@mcsr_accent, 0.35); }}\n\
             label.mcsr-status {{ font-weight: bold; font-size: 115%; }}\n\
             label.mcsr-status link {{ color: @mcsr_accent; }}\n\
             scrolledwindow.mcsr-logframe {{ border: 1px solid alpha(currentColor, 0.2); }}\n"
        );
        let c = cs(&css);
        let mut err: P = std::ptr::null_mut();
        (a.gtk_css_provider_load_from_data)(ui.css, c.as_ptr(), -1, &mut err);
        if !err.is_null() {
            (a.g_error_free)(err);
        }
    }
}

// ---- callbacks ----------------------------------------------------------------------------------

extern "C" fn on_timer(_: P) -> c_int {
    with_ui(|ui| {
        refresh(ui);
        // the desktop's colours: every 2 s (every 20 s while the portal does not answer)
        ui.tick = ui.tick.wrapping_add(1);
        let every = if ui.portal_ok { 8 } else { 80 };
        if ui.tick % every == 0 && (ui.hooks.theme)() == 0 {
            ui.portal = portal_appearance();
            ui.portal_ok = ui.portal.is_some();
            apply_theme(ui);
        }
    });
    1 // G_SOURCE_CONTINUE
}

extern "C" fn on_toggle(_: P, _: P) {
    with_ui(|ui| (ui.hooks.toggle_server)());
}

extern "C" fn on_open(_: P, _: P) {
    with_ui(|ui| (ui.hooks.open_browser)());
}

extern "C" fn on_update(_: P, _: P) {
    with_ui(|ui| (ui.hooks.update_data)());
}

fn entry_text(e: P) -> String {
    let a = api();
    // SAFETY: the entry's own string, valid until it changes; copied at once.
    unsafe {
        let t = (a.gtk_entry_get_text)(e);
        if t.is_null() {
            String::new()
        } else {
            CStr::from_ptr(t).to_string_lossy().into_owned()
        }
    }
}

extern "C" fn on_apply(_: P, _: P) {
    with_ui(|ui| {
        let a = api();
        // SAFETY: GTK call on the main thread.
        let network = unsafe { (a.gtk_combo_box_get_active)(ui.scope) } == 1;
        let port = entry_text(ui.port).trim().parse::<u16>().unwrap_or(0);
        (ui.hooks.apply)(
            network,
            port,
            entry_text(ui.threads),
            entry_text(ui.player).trim().to_string(),
        );
        // the fields show what was applied (or, after a rejected value, what is in force)
        ui.shown_settings = None;
        refresh(ui);
    });
}

extern "C" fn on_channel(_: P, _: P) {
    with_ui(|ui| {
        let a = api();
        // SAFETY: GTK call on the main thread.
        let i = unsafe { (a.gtk_combo_box_get_active)(ui.release) };
        // (setting the row from the settings changes it too: only a real change counts)
        if (0..=1).contains(&i) && ui.shown_release.as_ref().map(|r| r.0) != Some(i as u8) {
            (ui.hooks.set_update_channel)(i as u8);
        }
    });
}

extern "C" fn on_get_update(_: P, _: P) {
    with_ui(|ui| (ui.hooks.download_update)());
}

extern "C" fn on_online(_: P, _: P) {
    with_ui(|ui| {
        let a = api();
        // SAFETY: GTK call on the main thread.
        let on = unsafe { (a.gtk_switch_get_active)(ui.online) } != 0;
        // (setting the switch from the settings moves it too: only a real change counts)
        if ui.shown_online != Some(on) {
            (ui.hooks.set_online)(on);
            show_online(ui, on);
        }
    });
}

extern "C" fn on_theme(_: P, _: P) {
    with_ui(|ui| {
        let a = api();
        // SAFETY: GTK call on the main thread.
        let i = unsafe { (a.gtk_combo_box_get_active)(ui.theme) };
        if (0..=2).contains(&i) {
            (ui.hooks.set_theme)(i as u8);
            if i == 0 {
                ui.portal = portal_appearance();
                ui.portal_ok = ui.portal.is_some();
            }
            apply_theme(ui);
        }
    });
}

/// Closing the window: ask first while optimizations run.  TRUE keeps the window.
extern "C" fn on_delete(_: P, _: P, _: P) -> c_int {
    let busy = with_ui(|ui| (ui.hooks.busy_jobs)()).unwrap_or(0);
    if busy == 0 {
        return 0;
    }
    let a = api();
    let text = cs(&format!(
        "{busy} optimization{} still running. Quit Motion CSR and stop {}?",
        if busy > 1 { "s are" } else { " is" },
        if busy > 1 { "them" } else { "it" }
    ));
    let parent = UI.with(|u| {
        u.borrow()
            .as_ref()
            .map_or(std::ptr::null_mut(), |u| u.window)
    });
    // SAFETY: GTK calls on the main thread.
    unsafe {
        // GTK_DIALOG_MODAL = 1, GTK_MESSAGE_QUESTION = 2, GTK_BUTTONS_YES_NO = 4
        let d = (a.gtk_message_dialog_new)(parent, 1, 2, 4, c"%s".as_ptr(), text.as_ptr());
        (a.gtk_window_set_title)(d, c"Motion CSR".as_ptr());
        let r = (a.gtk_dialog_run)(d);
        (a.gtk_widget_destroy)(d);
        if r == -8 { 0 } else { 1 } // GTK_RESPONSE_YES
    }
}

extern "C" fn on_destroy(_: P, _: P) {
    // SAFETY: GTK call on the main thread.
    unsafe { (api().gtk_main_quit)() };
}
