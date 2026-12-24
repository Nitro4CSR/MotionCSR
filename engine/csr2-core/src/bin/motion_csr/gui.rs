//! Launcher window (2026-10-08, Windows): a native Win32 window instead of the console.  It shows
//! the server state and the launcher log and offers the console's controls as buttons: start /
//! stop, open in the browser, update game data, access (this computer / network), port and
//! threads, the CSR2 Player ID (ZID) the game-data update needs, and (2026-12-19) the online result
//! cache switch, and the update channel with the result of the update check.  Closing the window
//! quits Motion CSR (running jobs are stopped).
//!
//! Colours (2026-10-08): light or dark, following Windows (Settings > Personalisation > Colours,
//! "app mode") or chosen in the window; dark mode also darkens the title bar, buttons, lists and
//! scroll bars through the system's own dark control themes.
//!
//! Buttons (2026-10-08) are drawn by the window itself: rounded, outlined in the Windows accent
//! colour (the shade Windows 11 uses for the light / dark mode, from the accent palette; on
//! Windows 10 the accent colour; else the default Windows blue), tinted on hover and filled
//! when pressed.  They follow accent changes at once.
//!
//! Plain Win32 through a few hand-written declarations (no extra crates); the executable's
//! manifest enables visual styles and per-monitor DPI awareness, so every size here is scaled by
//! the window's DPI.

use std::ffi::c_void;
use std::sync::Mutex;

type Hwnd = *mut c_void;
type Handle = *mut c_void;
type Wparam = usize;
type Lparam = isize;
type Lresult = isize;
type WndProc = unsafe extern "system" fn(Hwnd, u32, Wparam, Lparam) -> Lresult;

#[repr(C)]
struct WndClassExW {
    cb_size: u32,
    style: u32,
    wnd_proc: WndProc,
    cls_extra: i32,
    wnd_extra: i32,
    instance: Handle,
    icon: Handle,
    cursor: Handle,
    background: Handle,
    menu_name: *const u16,
    class_name: *const u16,
    icon_sm: Handle,
}

#[repr(C)]
#[derive(Default)]
struct Point {
    x: i32,
    y: i32,
}

#[repr(C)]
struct Msg {
    hwnd: Hwnd,
    message: u32,
    wparam: Wparam,
    lparam: Lparam,
    time: u32,
    pt: Point,
    private: u32,
}

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct MinMaxInfo {
    reserved: Point,
    max_size: Point,
    max_position: Point,
    min_track_size: Point,
    max_track_size: Point,
}

#[link(name = "user32")]
unsafe extern "system" {
    fn RegisterClassExW(wc: *const WndClassExW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: Hwnd,
        menu: Handle,
        instance: Handle,
        param: *mut c_void,
    ) -> Hwnd;
    fn DefWindowProcW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult;
    fn GetMessageW(msg: *mut Msg, hwnd: Hwnd, min: u32, max: u32) -> i32;
    fn TranslateMessage(msg: *const Msg) -> i32;
    fn DispatchMessageW(msg: *const Msg) -> Lresult;
    fn IsDialogMessageW(hwnd: Hwnd, msg: *mut Msg) -> i32;
    fn PostQuitMessage(code: i32);
    fn ShowWindow(hwnd: Hwnd, cmd: i32) -> i32;
    fn UpdateWindow(hwnd: Hwnd) -> i32;
    fn DestroyWindow(hwnd: Hwnd) -> i32;
    fn SetWindowTextW(hwnd: Hwnd, text: *const u16) -> i32;
    fn GetWindowTextW(hwnd: Hwnd, text: *mut u16, max: i32) -> i32;
    fn SendMessageW(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult;
    fn SetTimer(hwnd: Hwnd, id: usize, ms: u32, f: *const c_void) -> usize;
    fn MoveWindow(hwnd: Hwnd, x: i32, y: i32, w: i32, h: i32, repaint: i32) -> i32;
    fn SetWindowPos(hwnd: Hwnd, after: Hwnd, x: i32, y: i32, w: i32, h: i32, flags: u32) -> i32;
    fn GetClientRect(hwnd: Hwnd, r: *mut Rect) -> i32;
    fn LoadImageW(inst: Handle, name: *const u16, kind: u32, cx: i32, cy: i32, load: u32)
    -> Handle;
    fn LoadCursorW(inst: Handle, name: *const u16) -> Handle;
    fn MessageBoxW(hwnd: Hwnd, text: *const u16, caption: *const u16, kind: u32) -> i32;
    fn EnableWindow(hwnd: Hwnd, enable: i32) -> i32;
    fn GetDpiForWindow(hwnd: Hwnd) -> u32;
    fn GetSystemMetricsForDpi(index: i32, dpi: u32) -> i32;
    fn GetSysColorBrush(index: i32) -> Handle;
    fn GetSysColor(index: i32) -> u32;
    fn SetForegroundWindow(hwnd: Hwnd) -> i32;
    fn FillRect(dc: Handle, r: *const Rect, brush: Handle) -> i32;
    fn InvalidateRect(hwnd: Hwnd, r: *const Rect, erase: i32) -> i32;
    fn RedrawWindow(hwnd: Hwnd, r: *const Rect, rgn: Handle, flags: u32) -> i32;
    fn DrawTextW(dc: Handle, text: *const u16, n: i32, r: *mut Rect, format: u32) -> i32;
    fn TrackMouseEvent(t: *mut TrackMouse) -> i32;
    fn GetWindowTextLengthW(hwnd: Hwnd) -> i32;
}

#[link(name = "comctl32")]
unsafe extern "system" {
    fn SetWindowSubclass(hwnd: Hwnd, proc_: SubclassProc, id: usize, data: usize) -> i32;
    fn DefSubclassProc(hwnd: Hwnd, msg: u32, wparam: Wparam, lparam: Lparam) -> Lresult;
}

type SubclassProc = unsafe extern "system" fn(Hwnd, u32, Wparam, Lparam, usize, usize) -> Lresult;

#[repr(C)]
struct TrackMouse {
    size: u32,
    flags: u32,
    track: Hwnd,
    hover_time: u32,
}

#[repr(C)]
struct DrawItem {
    ctl_type: u32,
    ctl_id: u32,
    item_id: u32,
    item_action: u32,
    item_state: u32,
    item: Hwnd,
    dc: Handle,
    rc: Rect,
    item_data: usize,
}

#[link(name = "uxtheme")]
unsafe extern "system" {
    fn SetWindowTheme(hwnd: Hwnd, app: *const u16, idlist: *const u16) -> i32;
}

#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmSetWindowAttribute(hwnd: Hwnd, attr: u32, value: *const c_void, size: u32) -> i32;
    fn DwmGetColorizationColor(color: *mut u32, opaque: *mut i32) -> i32;
}

#[link(name = "advapi32")]
unsafe extern "system" {
    fn RegGetValueW(
        key: Handle,
        subkey: *const u16,
        value: *const u16,
        flags: u32,
        kind: *mut u32,
        data: *mut c_void,
        size: *mut u32,
    ) -> i32;
}

#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateSolidBrush(color: u32) -> Handle;
    fn CreatePen(style: i32, width: i32, color: u32) -> Handle;
    fn SelectObject(dc: Handle, obj: Handle) -> Handle;
    fn RoundRect(dc: Handle, l: i32, t: i32, r: i32, b: i32, w: i32, h: i32) -> i32;
    fn SetBkMode(dc: Handle, mode: i32) -> i32;
    fn CreateFontW(
        h: i32,
        w: i32,
        esc: i32,
        orient: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strike: u32,
        charset: u32,
        out_prec: u32,
        clip_prec: u32,
        quality: u32,
        pitch: u32,
        face: *const u16,
    ) -> Handle;
    fn DeleteObject(obj: Handle) -> i32;
    fn SetBkColor(dc: Handle, color: u32) -> u32;
    fn SetTextColor(dc: Handle, color: u32) -> u32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Handle;
    fn LoadLibraryW(name: *const u16) -> Handle;
    fn GetProcAddress(module: Handle, name: *const u8) -> *const c_void;
}

const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const WS_CHILD: u32 = 0x4000_0000;
const WS_VISIBLE: u32 = 0x1000_0000;
const WS_TABSTOP: u32 = 0x0001_0000;
const WS_VSCROLL: u32 = 0x0020_0000;
const WS_EX_CLIENTEDGE: u32 = 0x0000_0200;
const BS_OWNERDRAW: u32 = 0xB;
const ES_MULTILINE: u32 = 0x4;
const ES_AUTOVSCROLL: u32 = 0x40;
const ES_READONLY: u32 = 0x800;
const ES_NUMBER: u32 = 0x2000;
const ES_AUTOHSCROLL: u32 = 0x80;
const CBS_DROPDOWNLIST: u32 = 0x3;
const SS_LEFT: u32 = 0;
const SS_CENTERIMAGE: u32 = 0x200;
const SS_ENDELLIPSIS: u32 = 0x4000;
const CW_USEDEFAULT: i32 = 0x8000_0000u32 as i32;

const WM_CREATE: u32 = 0x0001;
const WM_DESTROY: u32 = 0x0002;
const WM_SIZE: u32 = 0x0005;
const WM_CLOSE: u32 = 0x0010;
const WM_GETMINMAXINFO: u32 = 0x0024;
const WM_SETFONT: u32 = 0x0030;
const WM_COMMAND: u32 = 0x0111;
const WM_TIMER: u32 = 0x0113;
const WM_CTLCOLOREDIT: u32 = 0x0133;
const WM_CTLCOLORSTATIC: u32 = 0x0138;
const WM_DPICHANGED: u32 = 0x02E0;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_DRAWITEM: u32 = 0x002B;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_MOUSELEAVE: u32 = 0x02A3;
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;
const ODS_SELECTED: u32 = 0x1;
const ODS_DISABLED: u32 = 0x4;
const ODS_FOCUS: u32 = 0x10;
const WM_SETTINGCHANGE: u32 = 0x001A;
const WM_CTLCOLORLISTBOX: u32 = 0x0134;
const WM_CTLCOLORBTN: u32 = 0x0135;
const CBN_SELCHANGE: u16 = 1;
const EM_SETSEL: u32 = 0x00B1;
const EM_REPLACESEL: u32 = 0x00C2;
const EM_SETLIMITTEXT: u32 = 0x00C5;
const EM_SCROLLCARET: u32 = 0x00B7;
const WM_GETTEXTLENGTH: u32 = 0x000E;
const CB_ADDSTRING: u32 = 0x0143;
const CB_GETCURSEL: u32 = 0x0147;
const CB_SETCURSEL: u32 = 0x014E;
const BN_CLICKED: u16 = 0;
const SW_SHOW: i32 = 5;
const IMAGE_ICON: u32 = 1;
const LR_DEFAULTCOLOR: u32 = 0;
const SM_CXICON: i32 = 11;
const SM_CYICON: i32 = 12;
const SM_CXSMICON: i32 = 49;
const SM_CYSMICON: i32 = 50;
const COLOR_WINDOW: i32 = 5;
const COLOR_WINDOWTEXT: i32 = 8;
const COLOR_GRAYTEXT: i32 = 17;
const MB_OK: u32 = 0;
const MB_ICONERROR: u32 = 0x10;
const MB_YESNO: u32 = 0x4;
const MB_ICONQUESTION: u32 = 0x20;
const IDYES: i32 = 6;
const SWP_NOZORDER: u32 = 0x4;
const SWP_NOACTIVATE: u32 = 0x10;

const ID_TOGGLE: usize = 101;
const ID_OPEN: usize = 102;
const ID_UPDATE: usize = 103;
const ID_SCOPE: usize = 104;
const ID_PORT: usize = 105;
const ID_THREADS: usize = 106;
const ID_APPLY: usize = 107;
const ID_THEME: usize = 108;
const ID_PLAYER: usize = 109;
const ID_ONLINE: usize = 110;
const ID_CHANNEL: usize = 111;
const ID_GET_UPDATE: usize = 112;
const TIMER_REFRESH: usize = 1;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// What the window shows and what it can ask the launcher to do.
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
    /// colours: 0 = as Windows, 1 = light, 2 = dark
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

/// The colours of one mode (COLORREF 0x00BBGGRR).
struct Palette {
    bg: u32,
    field: u32,
    text: u32,
    dim: u32,
}

const DARK: Palette = Palette {
    bg: 0x0020_2020,
    field: 0x002B_2B2B,
    text: 0x00E6_E6E6,
    dim: 0x009E_9E9E,
};

fn light() -> Palette {
    unsafe {
        Palette {
            bg: GetSysColor(COLOR_WINDOW),
            field: GetSysColor(COLOR_WINDOW),
            text: GetSysColor(COLOR_WINDOWTEXT),
            dim: GetSysColor(COLOR_GRAYTEXT),
        }
    }
}

/// The default Windows accent (#0078D4) as COLORREF.
const DEFAULT_ACCENT: u32 = 0x00D4_7800;

fn reg_bytes(path: &str, value: &str, out: &mut [u8]) -> Option<usize> {
    let key = wide(path);
    let val = wide(value);
    let mut size = out.len() as u32;
    let hkcu = 0x8000_0001usize as Handle;
    let ok = unsafe {
        RegGetValueW(
            hkcu,
            key.as_ptr(),
            val.as_ptr(),
            0xFFFF, // RRF_RT_ANY
            std::ptr::null_mut(),
            out.as_mut_ptr() as *mut c_void,
            &mut size,
        )
    };
    (ok == 0).then_some(size as usize)
}

/// The accent colour for the current mode.  Windows 11 (and 10) keep the accent's shades in
/// `Explorer\Accent\AccentPalette` (eight RGBA entries: light 3, 2, 1, base, dark 1, 2, 3, -):
/// controls use light 2 on dark and dark 1 on light backgrounds.  Else the DWM accent colour,
/// else the default blue.
fn accent_color(dark: bool) -> u32 {
    let mut pal = [0u8; 32];
    if reg_bytes(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Accent",
        "AccentPalette",
        &mut pal,
    ) == Some(32)
    {
        let i = if dark { 1 } else { 4 } * 4;
        return pal[i] as u32 | (pal[i + 1] as u32) << 8 | (pal[i + 2] as u32) << 16;
    }
    let mut dw = [0u8; 4];
    if reg_bytes("Software\\Microsoft\\Windows\\DWM", "AccentColor", &mut dw) == Some(4) {
        return u32::from_le_bytes(dw) & 0x00FF_FFFF; // 0xAABBGGRR -> COLORREF
    }
    let (mut c, mut opaque) = (0u32, 0i32);
    if unsafe { DwmGetColorizationColor(&mut c, &mut opaque) } == 0 {
        // 0xAARRGGBB -> COLORREF
        return (c >> 16 & 0xFF) | (c & 0xFF00) | (c & 0xFF) << 16;
    }
    DEFAULT_ACCENT
}

/// `a` mixed with `b` by `t` (0..=1), per channel.
fn mix(a: u32, b: u32, t: f32) -> u32 {
    let ch = |s: u32| -> u32 {
        let (x, y) = ((a >> s & 0xFF) as f32, (b >> s & 0xFF) as f32);
        ((x + (y - x) * t).round() as u32).min(255) << s
    };
    ch(0) | ch(8) | ch(16)
}

/// Black or white, whichever reads better on `c`.
fn text_on(c: u32) -> u32 {
    let l = 0.299 * (c & 0xFF) as f32
        + 0.587 * (c >> 8 & 0xFF) as f32
        + 0.114 * (c >> 16 & 0xFF) as f32;
    if l > 150.0 { 0x0000_0000 } else { 0x00FF_FFFF }
}

/// One owner-drawn button: rounded, accent outline; hover tint, pressed fill.
unsafe fn draw_button(ui: &Ui, di: &DrawItem) {
    unsafe {
        let dc = di.dc;
        let r = di.rc;
        let s = |v: i32| scale(ui.dpi, v);
        let disabled = di.item_state & ODS_DISABLED != 0;
        let pressed = di.item_state & ODS_SELECTED != 0;
        let focus = di.item_state & ODS_FOCUS != 0;
        let hot = di.item == ui.hot && !disabled;
        // the window behind the rounded corners
        FillRect(dc, &r, ui.bg_brush);
        let base = if ui.pal.bg == DARK.bg {
            0x002D_2D2D
        } else {
            0x00FB_FBFB
        };
        let (fill, edge, text) = if disabled {
            (base, ui.pal.dim, ui.pal.dim)
        } else if pressed {
            (ui.accent, ui.accent, text_on(ui.accent))
        } else if hot {
            (mix(base, ui.accent, 0.18), ui.accent, ui.pal.text)
        } else {
            (base, ui.accent, ui.pal.text)
        };
        let width = if focus && !pressed { s(2) } else { s(1) }.max(1);
        let pen = CreatePen(0, width, edge);
        let brush = CreateSolidBrush(fill);
        let old_pen = SelectObject(dc, pen);
        let old_brush = SelectObject(dc, brush);
        let inset = width / 2;
        let rad = s(8);
        RoundRect(
            dc,
            r.left + inset,
            r.top + inset,
            r.right - inset,
            r.bottom - inset,
            rad,
            rad,
        );
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        DeleteObject(pen);
        DeleteObject(brush);
        let n = GetWindowTextLengthW(di.item);
        let mut buf = vec![0u16; n.max(0) as usize + 1];
        let got = GetWindowTextW(di.item, buf.as_mut_ptr(), buf.len() as i32);
        let old_font = SelectObject(dc, ui.font);
        SetBkMode(dc, 1); // TRANSPARENT
        SetTextColor(dc, text);
        let mut tr = r;
        DrawTextW(dc, buf.as_ptr(), got, &mut tr, 0x1 | 0x4 | 0x20); // CENTER | VCENTER | SINGLELINE
        SelectObject(dc, old_font);
    }
}

/// The online cache switch: a rounded track (filled with the accent colour when on) with a knob
/// on the left (off) or right (on), and "On" / "Off" beside it.
unsafe fn draw_toggle(ui: &Ui, di: &DrawItem) {
    unsafe {
        let dc = di.dc;
        let r = di.rc;
        let s = |v: i32| scale(ui.dpi, v);
        let on = ui.shown_online == Some(true);
        let focus = di.item_state & ODS_FOCUS != 0;
        let hot = di.item == ui.hot;
        FillRect(dc, &r, ui.bg_brush);
        let (tw, th) = (s(40), s(20));
        let (l, t) = (r.left + s(2), r.top + (r.bottom - r.top - th) / 2);
        let off_fill = if ui.pal.bg == DARK.bg {
            0x003A_3A3A
        } else {
            0x00E0_E0E0
        };
        let fill = match (on, hot) {
            (true, _) => ui.accent,
            (false, true) => mix(off_fill, ui.accent, 0.18),
            (false, false) => off_fill,
        };
        let edge = if on || hot || focus {
            ui.accent
        } else {
            ui.pal.dim
        };
        let width = if focus { s(2) } else { s(1) }.max(1);
        let pen = CreatePen(0, width, edge);
        let brush = CreateSolidBrush(fill);
        let (old_pen, old_brush) = (SelectObject(dc, pen), SelectObject(dc, brush));
        RoundRect(dc, l, t, l + tw, t + th, th, th);
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        DeleteObject(pen);
        DeleteObject(brush);
        // the knob
        let d = th - s(6);
        let kx = if on { l + tw - s(3) - d } else { l + s(3) };
        let knob = if on { text_on(ui.accent) } else { ui.pal.dim };
        let kpen = CreatePen(0, 1, knob);
        let kbrush = CreateSolidBrush(knob);
        let (old_pen, old_brush) = (SelectObject(dc, kpen), SelectObject(dc, kbrush));
        RoundRect(dc, kx, t + s(3), kx + d, t + s(3) + d, d, d);
        SelectObject(dc, old_pen);
        SelectObject(dc, old_brush);
        DeleteObject(kpen);
        DeleteObject(kbrush);
        // "On" / "Off"
        let text = wide(if on { "On" } else { "Off" });
        let old_font = SelectObject(dc, ui.font);
        SetBkMode(dc, 1); // TRANSPARENT
        SetTextColor(dc, ui.pal.text);
        let mut tr = Rect {
            left: l + tw + s(8),
            ..r
        };
        DrawTextW(dc, text.as_ptr(), -1, &mut tr, 0x4 | 0x20); // VCENTER | SINGLELINE
        SelectObject(dc, old_font);
    }
}

/// Hover tracking for the owner-drawn buttons.
unsafe extern "system" fn button_proc(
    hwnd: Hwnd,
    msg: u32,
    wparam: Wparam,
    lparam: Lparam,
    _id: usize,
    _data: usize,
) -> Lresult {
    unsafe {
        match msg {
            WM_MOUSEMOVE => {
                if let Some(ui) = ui() {
                    if ui.hot != hwnd {
                        let old = ui.hot;
                        ui.hot = hwnd;
                        let mut t = TrackMouse {
                            size: std::mem::size_of::<TrackMouse>() as u32,
                            flags: 0x2, // TME_LEAVE
                            track: hwnd,
                            hover_time: 0,
                        };
                        TrackMouseEvent(&mut t);
                        if !old.is_null() {
                            InvalidateRect(old, std::ptr::null(), 0);
                        }
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
            }
            WM_MOUSELEAVE => {
                if let Some(ui) = ui() {
                    if ui.hot == hwnd {
                        ui.hot = std::ptr::null_mut();
                        InvalidateRect(hwnd, std::ptr::null(), 0);
                    }
                }
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// Windows' app mode: `AppsUseLightTheme` = 0 means dark.
fn system_dark() -> bool {
    let key = wide("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize");
    let val = wide("AppsUseLightTheme");
    let mut data: u32 = 1;
    let mut size: u32 = 4;
    let hkcu = 0x8000_0001usize as Handle;
    let ok = unsafe {
        RegGetValueW(
            hkcu,
            key.as_ptr(),
            val.as_ptr(),
            0x10, // RRF_RT_REG_DWORD
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut c_void,
            &mut size,
        )
    };
    ok == 0 && data == 0
}

/// uxtheme's unnamed `SetPreferredAppMode` (ordinal 135, Windows 10 1903+) and
/// `FlushMenuThemes` (136): dark context menus and scroll bars.  Absent: nothing happens.
fn preferred_app_mode(dark: bool) {
    unsafe {
        let name = wide("uxtheme.dll");
        let m = LoadLibraryW(name.as_ptr());
        if m.is_null() {
            return;
        }
        let set = GetProcAddress(m, 135usize as *const u8);
        if !set.is_null() {
            let f: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set);
            f(if dark { 2 } else { 3 }); // ForceDark / ForceLight
        }
        let flush = GetProcAddress(m, 136usize as *const u8);
        if !flush.is_null() {
            let f: unsafe extern "system" fn() = std::mem::transmute(flush);
            f();
        }
    }
}

struct Ui {
    hooks: Hooks,
    dpi: u32,
    font: Handle,
    bold: Handle,
    mono: Handle,
    status: Hwnd,
    jobs: Hwnd,
    toggle: Hwnd,
    open: Hwnd,
    update: Hwnd,
    l_scope: Hwnd,
    scope: Hwnd,
    l_port: Hwnd,
    port: Hwnd,
    l_threads: Hwnd,
    threads: Hwnd,
    apply: Hwnd,
    l_player: Hwnd,
    player: Hwnd,
    player_note: Hwnd,
    l_online: Hwnd,
    online: Hwnd,
    online_note: Hwnd,
    l_release: Hwnd,
    release: Hwnd,
    get_update: Hwnd,
    release_note: Hwnd,
    log: Hwnd,
    l_theme: Hwnd,
    theme: Hwnd,
    pal: Palette,
    /// accent colour for the button outlines (COLORREF)
    accent: u32,
    /// the button under the mouse
    hot: Hwnd,
    bg_brush: Handle,
    field_brush: Handle,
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
}

// The window lives on the main thread; the pointer is only used there.
struct UiPtr(*mut Ui);
unsafe impl Send for UiPtr {}
static UI: Mutex<UiPtr> = Mutex::new(UiPtr(std::ptr::null_mut()));

fn ui() -> Option<&'static mut Ui> {
    let p = UI.lock().unwrap().0;
    // SAFETY: set once before the message loop, used only by the window procedure (main thread).
    unsafe { p.as_mut() }
}

fn scale(dpi: u32, v: i32) -> i32 {
    (v as i64 * dpi as i64 / 96) as i32
}

unsafe fn make_fonts(ui: &mut Ui) {
    unsafe {
        for f in [ui.font, ui.bold, ui.mono] {
            if !f.is_null() {
                DeleteObject(f);
            }
        }
        let px = |pt: i32| -(pt * ui.dpi as i32 / 72);
        let seg = wide("Segoe UI");
        let mono = wide("Consolas");
        ui.font = CreateFontW(px(9), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, seg.as_ptr());
        ui.bold = CreateFontW(px(10), 0, 0, 0, 600, 0, 0, 0, 1, 0, 0, 5, 0, seg.as_ptr());
        ui.mono = CreateFontW(px(9), 0, 0, 0, 400, 0, 0, 0, 1, 0, 0, 5, 0, mono.as_ptr());
        for (h, f) in [
            (ui.status, ui.bold),
            (ui.jobs, ui.font),
            (ui.toggle, ui.font),
            (ui.open, ui.font),
            (ui.update, ui.font),
            (ui.l_scope, ui.font),
            (ui.scope, ui.font),
            (ui.l_port, ui.font),
            (ui.port, ui.font),
            (ui.l_threads, ui.font),
            (ui.threads, ui.font),
            (ui.apply, ui.font),
            (ui.l_player, ui.font),
            (ui.player, ui.font),
            (ui.player_note, ui.font),
            (ui.l_online, ui.font),
            (ui.online, ui.font),
            (ui.online_note, ui.font),
            (ui.l_release, ui.font),
            (ui.release, ui.font),
            (ui.release_note, ui.font),
            (ui.l_theme, ui.font),
            (ui.theme, ui.font),
            (ui.log, ui.mono),
        ] {
            SendMessageW(h, WM_SETFONT, f as Wparam, 1);
        }
    }
}

unsafe fn child(parent: Hwnd, class: &str, text: &str, style: u32, ex: u32, id: usize) -> Hwnd {
    let c = wide(class);
    let t = wide(text);
    unsafe {
        CreateWindowExW(
            ex,
            c.as_ptr(),
            t.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            0,
            0,
            10,
            10,
            parent,
            id as Handle,
            GetModuleHandleW(std::ptr::null()),
            std::ptr::null_mut(),
        )
    }
}

unsafe fn layout(hwnd: Hwnd, ui: &Ui) {
    let mut r = Rect::default();
    unsafe { GetClientRect(hwnd, &mut r) };
    let s = |v: i32| scale(ui.dpi, v);
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    let m = s(14);
    let row = s(28);
    let gap = s(8);
    let mut y = m;
    let place = |c: Hwnd, x: i32, y: i32, cw: i32, ch: i32| unsafe {
        MoveWindow(c, x, y, cw.max(1), ch.max(1), 1);
    };
    place(ui.status, m, y, w - 2 * m, s(24));
    y += s(26);
    place(ui.jobs, m, y, w - 2 * m, s(20));
    y += s(20) + gap;
    let bw = s(150);
    place(ui.toggle, m, y, bw, row);
    place(ui.open, m + bw + gap, y, bw, row);
    place(ui.update, m + 2 * (bw + gap), y, bw, row);
    let tw = s(110);
    place(ui.theme, w - m - tw, y + s(2), tw, s(200));
    place(ui.l_theme, w - m - tw - s(54), y, s(50), row);
    y += row + gap + s(4);
    // access / port / threads row
    let mut x = m;
    let lw = |t: i32| s(t);
    place(ui.l_scope, x, y, lw(52), row);
    x += lw(52);
    place(ui.scope, x, y + s(2), s(190), s(200));
    x += s(190) + gap * 2;
    place(ui.l_port, x, y, lw(34), row);
    x += lw(34);
    place(ui.port, x, y + s(2), s(64), s(24));
    x += s(64) + gap * 2;
    place(ui.l_threads, x, y, lw(56), row);
    x += lw(56);
    place(ui.threads, x, y + s(2), s(56), s(24));
    x += s(56) + gap * 2;
    place(ui.apply, x, y, s(80), row);
    y += row + gap;
    // Player ID row (applied with the row above)
    let mut x = m;
    place(ui.l_player, x, y, lw(104), row);
    x += lw(104);
    place(ui.player, x, y + s(2), s(150), s(24));
    x += s(150) + gap * 2;
    place(ui.player_note, x, y, (w - m - x).max(1), row);
    y += row + gap;
    // online cache row (takes effect at once)
    let mut x = m;
    place(ui.l_online, x, y, lw(104), row);
    x += lw(104);
    place(ui.online, x, y, s(90), row);
    x += s(150) + gap * 2;
    place(ui.online_note, x, y, (w - m - x).max(1), row);
    y += row + gap;
    // updates row: release channel, download, what the check found
    let mut x = m;
    place(ui.l_release, x, y, lw(104), row);
    x += lw(104);
    place(ui.release, x, y + s(2), s(150), s(200));
    x += s(150) + gap;
    place(ui.get_update, x, y, s(110), row);
    x += s(110) + gap * 2;
    place(ui.release_note, x, y, (w - m - x).max(1), row);
    y += row + gap + s(4);
    place(ui.log, m, y, w - 2 * m, h - y - m);
}

fn text_of(h: Hwnd) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetWindowTextW(h, buf.as_mut_ptr(), buf.len() as i32) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

fn set_text(h: Hwnd, s: &str) {
    let w = wide(s);
    unsafe { SetWindowTextW(h, w.as_ptr()) };
}

fn append_log(ui: &Ui, lines: &[String]) {
    if lines.is_empty() {
        return;
    }
    let mut text = String::new();
    for l in lines {
        text.push_str(l);
        text.push_str("\r\n");
    }
    let w = wide(&text);
    unsafe {
        let len = SendMessageW(ui.log, WM_GETTEXTLENGTH, 0, 0);
        // keep the log bounded: drop the oldest half beyond ~400k characters
        if len > 400_000 {
            SendMessageW(ui.log, EM_SETSEL, 0, 200_000);
            let empty = wide("");
            SendMessageW(ui.log, EM_REPLACESEL, 0, empty.as_ptr() as Lparam);
        }
        let len = SendMessageW(ui.log, WM_GETTEXTLENGTH, 0, 0);
        SendMessageW(ui.log, EM_SETSEL, len as Wparam, len);
        SendMessageW(ui.log, EM_REPLACESEL, 0, w.as_ptr() as Lparam);
        SendMessageW(ui.log, EM_SCROLLCARET, 0, 0);
    }
}

/// The online cache switch and its note.
fn show_online(ui: &mut Ui, on: bool) {
    ui.shown_online = Some(on);
    set_text(ui.online, if on { "On" } else { "Off" });
    set_text(ui.online_note, (ui.hooks.online_note)(on));
    unsafe { InvalidateRect(ui.online, std::ptr::null(), 0) };
}

/// The update row: channel, what the check found, the download button.
fn show_release(ui: &mut Ui, now: (u8, String, bool)) {
    unsafe {
        SendMessageW(ui.release, CB_SETCURSEL, now.0 as Wparam, 0);
        EnableWindow(ui.get_update, now.2 as i32);
        InvalidateRect(ui.get_update, std::ptr::null(), 0);
    }
    set_text(ui.release_note, &now.1);
    ui.shown_release = Some(now);
}

fn refresh(ui: &mut Ui) {
    let (text, avail) = (ui.hooks.update_status)();
    let now = ((ui.hooks.update_channel)(), text, avail);
    if ui.shown_release.as_ref() != Some(&now) {
        show_release(ui, now);
    }
    let st = (ui.hooks.settings)();
    if ui.shown_settings.as_ref() != Some(&st) {
        load_settings_into(ui);
        ui.shown_settings = Some(st);
    }
    let on = (ui.hooks.online)();
    if ui.shown_online != Some(on) {
        show_online(ui, on);
    }
    let (running, status, url, jobs) = (ui.hooks.status)();
    let line = match &url {
        Some(u) => format!("{status}   {u}"),
        None => status,
    };
    if line != ui.last_status {
        set_text(ui.status, &line);
        ui.last_status = line;
    }
    if jobs != ui.last_jobs {
        set_text(ui.jobs, &jobs);
        ui.last_jobs = jobs;
    }
    if ui.last_running != Some(running) {
        set_text(
            ui.toggle,
            if running {
                "Stop server"
            } else {
                "Start server"
            },
        );
        unsafe { EnableWindow(ui.open, running as i32) };
        ui.last_running = Some(running);
    }
    let (lines, seq) = (ui.hooks.log_since)(ui.log_seq);
    ui.log_seq = seq;
    append_log(ui, &lines);
}

/// Take the colours of the chosen mode (or Windows' mode) and repaint everything.
unsafe fn apply_theme(hwnd: Hwnd, ui: &mut Ui) {
    unsafe {
        let choice = (ui.hooks.theme)();
        let dark = match choice {
            1 => false,
            2 => true,
            _ => system_dark(),
        };
        ui.pal = if dark { DARK } else { light() };
        ui.accent = accent_color(dark);
        for b in [ui.bg_brush, ui.field_brush] {
            if !b.is_null() {
                DeleteObject(b);
            }
        }
        ui.bg_brush = CreateSolidBrush(ui.pal.bg);
        ui.field_brush = CreateSolidBrush(ui.pal.field);
        preferred_app_mode(dark);
        // title bar (attribute 20, Windows 10 20H1+ / 11; 19 on earlier Windows 10 builds)
        let flag: i32 = dark as i32;
        let p = &flag as *const i32 as *const c_void;
        if DwmSetWindowAttribute(hwnd, 20, p, 4) != 0 {
            DwmSetWindowAttribute(hwnd, 19, p, 4);
        }
        let explorer = wide(if dark {
            "DarkMode_Explorer"
        } else {
            "Explorer"
        });
        let cfd = wide(if dark { "DarkMode_CFD" } else { "CFD" });
        SetWindowTheme(ui.log, explorer.as_ptr(), std::ptr::null());
        for b in [
            ui.toggle,
            ui.open,
            ui.update,
            ui.apply,
            ui.online,
            ui.get_update,
        ] {
            InvalidateRect(b, std::ptr::null(), 0);
        }
        for c in [
            ui.scope, ui.theme, ui.port, ui.threads, ui.player, ui.release,
        ] {
            SetWindowTheme(c, cfd.as_ptr(), std::ptr::null());
        }
        // repaint the frame, the window and every control
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            0,
            0,
            0x1 | 0x2 | SWP_NOZORDER | SWP_NOACTIVATE | 0x20,
        );
        RedrawWindow(
            hwnd,
            std::ptr::null(),
            std::ptr::null_mut(),
            0x1 | 0x4 | 0x80 | 0x100,
        );
        InvalidateRect(hwnd, std::ptr::null(), 1);
    }
}

fn load_settings_into(ui: &Ui) {
    let (network, port, threads, player) = (ui.hooks.settings)();
    unsafe { SendMessageW(ui.scope, CB_SETCURSEL, network as Wparam, 0) };
    set_text(ui.port, &port.to_string());
    set_text(ui.threads, &threads);
    set_text(ui.player, &player);
    set_text(
        ui.player_note,
        if player.is_empty() {
            "Needed for game data: your Player ID from CSR2's settings."
        } else {
            "For game data updates. It stays on this computer."
        },
    );
    unsafe {
        SendMessageW(
            ui.theme,
            CB_SETCURSEL,
            (ui.hooks.theme)().min(2) as Wparam,
            0,
        )
    };
}

unsafe extern "system" fn wnd_proc(
    hwnd: Hwnd,
    msg: u32,
    wparam: Wparam,
    lparam: Lparam,
) -> Lresult {
    unsafe {
        match msg {
            WM_CREATE => {
                let Some(ui) = ui() else { return -1 };
                ui.dpi = GetDpiForWindow(hwnd).max(96);
                ui.status = child(
                    hwnd,
                    "STATIC",
                    "Starting…",
                    SS_LEFT | SS_CENTERIMAGE | SS_ENDELLIPSIS,
                    0,
                    0,
                );
                ui.jobs = child(hwnd, "STATIC", "", SS_LEFT | SS_ENDELLIPSIS, 0, 0);
                ui.toggle = child(
                    hwnd,
                    "BUTTON",
                    "Start server",
                    BS_OWNERDRAW | WS_TABSTOP,
                    0,
                    ID_TOGGLE,
                );
                ui.open = child(
                    hwnd,
                    "BUTTON",
                    "Open in browser",
                    BS_OWNERDRAW | WS_TABSTOP,
                    0,
                    ID_OPEN,
                );
                ui.update = child(
                    hwnd,
                    "BUTTON",
                    "Update game data",
                    BS_OWNERDRAW | WS_TABSTOP,
                    0,
                    ID_UPDATE,
                );
                ui.l_scope = child(hwnd, "STATIC", "Access", SS_LEFT | SS_CENTERIMAGE, 0, 0);
                ui.scope = child(
                    hwnd,
                    "COMBOBOX",
                    "",
                    CBS_DROPDOWNLIST | WS_TABSTOP | WS_VSCROLL,
                    0,
                    ID_SCOPE,
                );
                for t in ["This computer only", "Devices on my network"] {
                    let w = wide(t);
                    SendMessageW(ui.scope, CB_ADDSTRING, 0, w.as_ptr() as Lparam);
                }
                ui.l_port = child(hwnd, "STATIC", "Port", SS_LEFT | SS_CENTERIMAGE, 0, 0);
                ui.port = child(
                    hwnd,
                    "EDIT",
                    "",
                    ES_NUMBER | ES_AUTOHSCROLL | WS_TABSTOP,
                    WS_EX_CLIENTEDGE,
                    ID_PORT,
                );
                ui.l_threads = child(hwnd, "STATIC", "Threads", SS_LEFT | SS_CENTERIMAGE, 0, 0);
                ui.threads = child(
                    hwnd,
                    "EDIT",
                    "",
                    ES_NUMBER | ES_AUTOHSCROLL | WS_TABSTOP,
                    WS_EX_CLIENTEDGE,
                    ID_THREADS,
                );
                ui.apply = child(
                    hwnd,
                    "BUTTON",
                    "Apply",
                    BS_OWNERDRAW | WS_TABSTOP,
                    0,
                    ID_APPLY,
                );
                ui.l_player = child(
                    hwnd,
                    "STATIC",
                    "Player ID (ZID)",
                    SS_LEFT | SS_CENTERIMAGE,
                    0,
                    0,
                );
                ui.player = child(
                    hwnd,
                    "EDIT",
                    "",
                    ES_AUTOHSCROLL | WS_TABSTOP,
                    WS_EX_CLIENTEDGE,
                    ID_PLAYER,
                );
                ui.player_note = child(hwnd, "STATIC", "", SS_LEFT | SS_CENTERIMAGE, 0, 0);
                ui.l_online = child(
                    hwnd,
                    "STATIC",
                    "Online cache",
                    SS_LEFT | SS_CENTERIMAGE,
                    0,
                    0,
                );
                ui.online = child(hwnd, "BUTTON", "", BS_OWNERDRAW | WS_TABSTOP, 0, ID_ONLINE);
                ui.online_note = child(hwnd, "STATIC", "", SS_LEFT | SS_CENTERIMAGE, 0, 0);
                ui.l_release = child(hwnd, "STATIC", "Updates", SS_LEFT | SS_CENTERIMAGE, 0, 0);
                ui.release = child(
                    hwnd,
                    "COMBOBOX",
                    "",
                    CBS_DROPDOWNLIST | WS_TABSTOP | WS_VSCROLL,
                    0,
                    ID_CHANNEL,
                );
                for t in ["Stable", "Nightly"] {
                    let w = wide(t);
                    SendMessageW(ui.release, CB_ADDSTRING, 0, w.as_ptr() as Lparam);
                }
                ui.get_update = child(
                    hwnd,
                    "BUTTON",
                    "Update",
                    BS_OWNERDRAW | WS_TABSTOP,
                    0,
                    ID_GET_UPDATE,
                );
                ui.release_note = child(hwnd, "STATIC", "", SS_LEFT | SS_CENTERIMAGE, 0, 0);
                ui.l_theme = child(hwnd, "STATIC", "Theme", SS_LEFT | SS_CENTERIMAGE, 0, 0);
                ui.theme = child(
                    hwnd,
                    "COMBOBOX",
                    "",
                    CBS_DROPDOWNLIST | WS_TABSTOP | WS_VSCROLL,
                    0,
                    ID_THEME,
                );
                for t in ["As Windows", "Light", "Dark"] {
                    let w = wide(t);
                    SendMessageW(ui.theme, CB_ADDSTRING, 0, w.as_ptr() as Lparam);
                }
                ui.log = child(
                    hwnd,
                    "EDIT",
                    "",
                    ES_MULTILINE | ES_AUTOVSCROLL | ES_READONLY | WS_VSCROLL,
                    WS_EX_CLIENTEDGE,
                    0,
                );
                SendMessageW(ui.log, EM_SETLIMITTEXT, 0x7FFF_FFFE, 0);
                SendMessageW(ui.port, EM_SETLIMITTEXT, 5, 0);
                SendMessageW(ui.threads, EM_SETLIMITTEXT, 4, 0);
                SendMessageW(ui.player, EM_SETLIMITTEXT, 40, 0);
                for b in [
                    ui.toggle,
                    ui.open,
                    ui.update,
                    ui.apply,
                    ui.online,
                    ui.get_update,
                ] {
                    SetWindowSubclass(b, button_proc, 1, 0);
                }
                make_fonts(ui);
                apply_theme(hwnd, ui);
                load_settings_into(ui);
                refresh(ui);
                SetTimer(hwnd, TIMER_REFRESH, 300, std::ptr::null());
                0
            }
            WM_SIZE => {
                if let Some(ui) = ui() {
                    layout(hwnd, ui);
                }
                0
            }
            WM_GETMINMAXINFO => {
                let dpi = GetDpiForWindow(hwnd).max(96);
                let mm = lparam as *mut MinMaxInfo;
                if !mm.is_null() {
                    (*mm).min_track_size = Point {
                        x: scale(dpi, 720),
                        y: scale(dpi, 480),
                    };
                }
                0
            }
            WM_DPICHANGED => {
                if let Some(ui) = ui() {
                    ui.dpi = (wparam & 0xFFFF) as u32;
                    make_fonts(ui);
                    let r = &*(lparam as *const Rect);
                    SetWindowPos(
                        hwnd,
                        std::ptr::null_mut(),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                    layout(hwnd, ui);
                }
                0
            }
            WM_TIMER => {
                if let Some(ui) = ui() {
                    refresh(ui);
                }
                0
            }
            WM_COMMAND => {
                let id = wparam & 0xFFFF;
                let code = ((wparam >> 16) & 0xFFFF) as u16;
                if let Some(ui) = ui() {
                    if id == ID_THEME && code == CBN_SELCHANGE {
                        let t = SendMessageW(ui.theme, CB_GETCURSEL, 0, 0);
                        if (0..=2).contains(&t) {
                            (ui.hooks.set_theme)(t as u8);
                            apply_theme(hwnd, ui);
                        }
                        return 0;
                    }
                    if id == ID_CHANNEL && code == CBN_SELCHANGE {
                        let i = SendMessageW(ui.release, CB_GETCURSEL, 0, 0);
                        if (0..=1).contains(&i) {
                            (ui.hooks.set_update_channel)(i as u8);
                        }
                        return 0;
                    }
                    if id == ID_GET_UPDATE && code == BN_CLICKED {
                        (ui.hooks.download_update)();
                        return 0;
                    }
                    if id == ID_ONLINE && code == BN_CLICKED {
                        let on = ui.shown_online != Some(true);
                        (ui.hooks.set_online)(on);
                        show_online(ui, on);
                        return 0;
                    }
                    if code == BN_CLICKED {
                        match id {
                            ID_TOGGLE => (ui.hooks.toggle_server)(),
                            ID_OPEN => (ui.hooks.open_browser)(),
                            ID_UPDATE => (ui.hooks.update_data)(),
                            ID_APPLY => {
                                let network = SendMessageW(ui.scope, CB_GETCURSEL, 0, 0) == 1;
                                let port = text_of(ui.port).trim().parse::<u16>().unwrap_or(0);
                                (ui.hooks.apply)(
                                    network,
                                    port,
                                    text_of(ui.threads).trim().to_string(),
                                    text_of(ui.player).trim().to_string(),
                                );
                                // the fields show what was applied (or, after a rejected
                                // value, what is in force)
                                ui.shown_settings = None;
                            }
                            _ => {}
                        }
                        refresh(ui);
                    }
                }
                0
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX | WM_CTLCOLORBTN => {
                let Some(ui) = ui() else {
                    return DefWindowProcW(hwnd, msg, wparam, lparam);
                };
                let dc = wparam as Handle;
                let ctl = lparam as Hwnd;
                // fields (log, port, threads, drop-down lists) and labels on the window colour
                let field = msg == WM_CTLCOLOREDIT || msg == WM_CTLCOLORLISTBOX || ctl == ui.log;
                SetBkColor(dc, if field { ui.pal.field } else { ui.pal.bg });
                SetTextColor(
                    dc,
                    if ctl == ui.jobs
                        || ctl == ui.player_note
                        || ctl == ui.online_note
                        || ctl == ui.release_note
                    {
                        ui.pal.dim
                    } else {
                        ui.pal.text
                    },
                );
                (if field { ui.field_brush } else { ui.bg_brush }) as Lresult
            }
            WM_DRAWITEM => {
                if let Some(ui) = ui() {
                    let di = &*(lparam as *const DrawItem);
                    if di.ctl_type == 4 && di.item == ui.online {
                        draw_toggle(ui, di);
                        return 1;
                    }
                    if di.ctl_type == 4 {
                        // ODT_BUTTON
                        draw_button(ui, di);
                        return 1;
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_DWMCOLORIZATIONCOLORCHANGED => {
                // the accent colour changed
                if let Some(ui) = ui() {
                    apply_theme(hwnd, ui);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_ERASEBKGND => {
                if let Some(ui) = ui() {
                    let mut r = Rect::default();
                    GetClientRect(hwnd, &mut r);
                    FillRect(wparam as Handle, &r, ui.bg_brush);
                    return 1;
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_SETTINGCHANGE => {
                // Windows switched between light and dark app mode
                if let Some(ui) = ui() {
                    let what = lparam as *const u16;
                    let mut is_colors = what.is_null();
                    if !what.is_null() {
                        let want: Vec<u16> = "ImmersiveColorSet".encode_utf16().collect();
                        let mut n = 0usize;
                        while n < 64 && *what.add(n) != 0 {
                            n += 1;
                        }
                        is_colors = std::slice::from_raw_parts(what, n) == want.as_slice();
                    }
                    if is_colors {
                        // app mode and / or accent colour
                        apply_theme(hwnd, ui);
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CLOSE => {
                let busy = ui().map_or(0, |u| (u.hooks.busy_jobs)());
                if busy > 0 {
                    let text = wide(&format!(
                        "{busy} optimization{} still running. Quit Motion CSR and stop {}?",
                        if busy > 1 { "s are" } else { " is" },
                        if busy > 1 { "them" } else { "it" }
                    ));
                    let cap = wide("Motion CSR");
                    if MessageBoxW(
                        hwnd,
                        text.as_ptr(),
                        cap.as_ptr(),
                        MB_YESNO | MB_ICONQUESTION,
                    ) != IDYES
                    {
                        return 0;
                    }
                }
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Show an error box (no console in the windowed launcher).
pub fn error_box(text: &str) {
    let t = wide(text);
    let c = wide("Motion CSR");
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            t.as_ptr(),
            c.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// Run the window until it is closed.
pub fn run(title: &str, hooks: Hooks) {
    let ui = Box::new(Ui {
        hooks,
        dpi: 96,
        font: std::ptr::null_mut(),
        bold: std::ptr::null_mut(),
        mono: std::ptr::null_mut(),
        status: std::ptr::null_mut(),
        jobs: std::ptr::null_mut(),
        toggle: std::ptr::null_mut(),
        open: std::ptr::null_mut(),
        update: std::ptr::null_mut(),
        l_scope: std::ptr::null_mut(),
        scope: std::ptr::null_mut(),
        l_port: std::ptr::null_mut(),
        port: std::ptr::null_mut(),
        l_threads: std::ptr::null_mut(),
        threads: std::ptr::null_mut(),
        apply: std::ptr::null_mut(),
        l_player: std::ptr::null_mut(),
        player: std::ptr::null_mut(),
        player_note: std::ptr::null_mut(),
        l_online: std::ptr::null_mut(),
        online: std::ptr::null_mut(),
        online_note: std::ptr::null_mut(),
        l_release: std::ptr::null_mut(),
        release: std::ptr::null_mut(),
        get_update: std::ptr::null_mut(),
        release_note: std::ptr::null_mut(),
        log: std::ptr::null_mut(),
        l_theme: std::ptr::null_mut(),
        theme: std::ptr::null_mut(),
        pal: DARK,
        accent: DEFAULT_ACCENT,
        hot: std::ptr::null_mut(),
        bg_brush: std::ptr::null_mut(),
        field_brush: std::ptr::null_mut(),
        log_seq: 0,
        last_status: String::new(),
        last_jobs: String::new(),
        last_running: None,
        shown_settings: None,
        shown_online: None,
        shown_release: None,
    });
    UI.lock().unwrap().0 = Box::into_raw(ui);
    unsafe {
        let inst = GetModuleHandleW(std::ptr::null());
        let class = wide("MotionCSRLauncher");
        // the executable's icon resource (id 1, motion-csr.rc): window, taskbar and Alt+Tab
        let icon_id = 1usize as *const u16;
        let dpi = 96;
        let icon = LoadImageW(
            inst,
            icon_id,
            IMAGE_ICON,
            GetSystemMetricsForDpi(SM_CXICON, dpi),
            GetSystemMetricsForDpi(SM_CYICON, dpi),
            LR_DEFAULTCOLOR,
        );
        let icon_sm = LoadImageW(
            inst,
            icon_id,
            IMAGE_ICON,
            GetSystemMetricsForDpi(SM_CXSMICON, dpi),
            GetSystemMetricsForDpi(SM_CYSMICON, dpi),
            LR_DEFAULTCOLOR,
        );
        let wc = WndClassExW {
            cb_size: std::mem::size_of::<WndClassExW>() as u32,
            style: 0,
            wnd_proc: wnd_proc,
            cls_extra: 0,
            wnd_extra: 0,
            instance: inst,
            icon,
            cursor: LoadCursorW(std::ptr::null_mut(), 32512usize as *const u16), // IDC_ARROW
            background: GetSysColorBrush(COLOR_WINDOW),
            menu_name: std::ptr::null(),
            class_name: class.as_ptr(),
            icon_sm,
        };
        if RegisterClassExW(&wc) == 0 {
            error_box("Cannot create the Motion CSR window.");
            return;
        }
        let t = wide(title);
        let hwnd = CreateWindowExW(
            0,
            class.as_ptr(),
            t.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            900,
            630,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            inst,
            std::ptr::null_mut(),
        );
        if hwnd.is_null() {
            error_box("Cannot create the Motion CSR window.");
            return;
        }
        // size for the monitor's DPI (the window was created at 96 DPI units)
        let dpi = GetDpiForWindow(hwnd).max(96);
        SetWindowPos(
            hwnd,
            std::ptr::null_mut(),
            0,
            0,
            scale(dpi, 900),
            scale(dpi, 560),
            0x2 | SWP_NOZORDER | SWP_NOACTIVATE, // SWP_NOMOVE
        );
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
        SetForegroundWindow(hwnd);
        let mut msg = Msg {
            hwnd: std::ptr::null_mut(),
            message: 0,
            wparam: 0,
            lparam: 0,
            time: 0,
            pt: Point::default(),
            private: 0,
        };
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            // Tab / Enter navigation between the controls
            if IsDialogMessageW(hwnd, &mut msg) != 0 {
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}
