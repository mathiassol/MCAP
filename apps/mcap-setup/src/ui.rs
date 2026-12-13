//! The Setup window: a small custom-painted Win32 window in the MCAP monochrome style
//! (near-black background, light text, one accent grey). No controls library, GDI only,
//! per-monitor-v2 DPI aware (see the manifest in assets/icon/app.manifest).

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, AtomicIsize, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mcap_update::{Error, Layout};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM,
};
use windows::Win32::Graphics::Dwm::{DWMWA_CAPTION_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateCompatibleBitmap, CreateCompatibleDC,
    CreateFontW, CreateSolidBrush, DEFAULT_CHARSET, DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_SINGLELINE, DT_CENTER,
    DT_VCENTER, DT_WORDBREAK, DeleteDC, DeleteObject, DrawTextW, EndPaint, FF_SWISS, FillRect, FrameRect, HBRUSH,
    HDC, HFONT, HGDIOBJ, InvalidateRect, OUT_DEFAULT_PRECIS, PAINTSTRUCT, SRCCOPY, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT, DRAW_TEXT_FORMAT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::{AdjustWindowRectExForDpi, GetDpiForSystem, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, PCWSTR, w};

use crate::flow::{self, AppDecision, Options, Reporter};

const CLASS: PCWSTR = w!("MCAPSetupWindow");
const WM_APP_REFRESH: u32 = WM_APP + 1;
const TIMER_ANIM: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_AUTOCLOSE: usize = 2;

// Palette (COLORREF is 0x00BBGGRR).
const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    r as u32 | (g as u32) << 8 | (b as u32) << 16
}
const BG: u32 = rgb(0x0E, 0x0F, 0x11);
const TEXT: u32 = rgb(0xE6, 0xE6, 0xE6);
const ACCENT: u32 = rgb(0x8A, 0x8E, 0x95);
const TRACK: u32 = rgb(0x24, 0x26, 0x2B);
const EDGE: u32 = rgb(0x3A, 0x3D, 0x43);
const HOVER: u32 = rgb(0x1A, 0x1C, 0x20);
const WHITE: u32 = rgb(0xFF, 0xFF, 0xFF);

// Layout in 96-DPI units.
const W: i32 = 480;
const H: i32 = 236;
const M: i32 = 28;

// ---------------------------------------------------------------------------------------------
// Shared state between the window (UI thread) and the install worker
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    Working,
    WaitingForApp,
    Done { launched: bool },
    Failed,
}

#[derive(Debug, Clone)]
struct View {
    headline: String,
    status: String,
    detail: String,
    progress: Option<f32>,
    phase: Phase,
}

const DECIDE_NONE: u8 = 0;
const DECIDE_CLOSE_APP: u8 = 1;
const DECIDE_CANCEL: u8 = 2;

struct Shared {
    view: Mutex<View>,
    hwnd: AtomicIsize,
    decision: AtomicU8,
    code: AtomicI32,
}

impl Shared {
    fn update(&self, f: impl FnOnce(&mut View)) {
        if let Ok(mut v) = self.view.lock() {
            f(&mut v);
        }
        let hwnd = HWND(self.hwnd.load(Ordering::Acquire) as *mut c_void);
        if !hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_APP_REFRESH, WPARAM(0), LPARAM(0));
            }
        }
    }
    fn snapshot(&self) -> View {
        self.view.lock().map(|v| v.clone()).unwrap_or_else(|p| p.into_inner().clone())
    }
}

struct GuiReporter(Arc<Shared>);

impl Reporter for GuiReporter {
    fn headline(&self, text: &str) {
        self.0.update(|v| v.headline = text.to_owned());
    }
    fn status(&self, text: &str, detail: &str) {
        self.0.update(|v| {
            v.status = text.to_owned();
            v.detail = detail.to_owned();
        });
    }
    fn progress(&self, fraction: Option<f32>) {
        self.0.update(|v| v.progress = fraction);
    }
    fn wait_for_app(&self, layout: &Layout, _pids: &[u32]) -> AppDecision {
        self.0.decision.store(DECIDE_NONE, Ordering::Release);
        self.0.update(|v| {
            v.phase = Phase::WaitingForApp;
            v.status = "MCAP is running".into();
            v.detail = "Close MCAP to continue, or let Setup close it for you.".into();
            v.progress = None;
        });
        let result = loop {
            std::thread::sleep(Duration::from_millis(250));
            let pids = layout.running_instances();
            if pids.is_empty() {
                break AppDecision::Closed;
            }
            match self.0.decision.swap(DECIDE_NONE, Ordering::AcqRel) {
                DECIDE_CLOSE_APP => {
                    log::info!("user asked Setup to close MCAP");
                    mcap_update::install::request_close(&pids);
                    self.0.update(|v| v.detail = "Waiting for MCAP to close…".into());
                }
                DECIDE_CANCEL => break AppDecision::Cancel,
                _ => {}
            }
        };
        self.0.update(|v| v.phase = Phase::Working);
        result
    }
}

fn spawn_worker(shared: Arc<Shared>, opts: Options) {
    shared.update(|v| {
        *v = View {
            headline: "Setup".into(),
            status: "Starting…".into(),
            detail: String::new(),
            progress: None,
            phase: Phase::Working,
        }
    });
    std::thread::spawn(move || {
        let res = flow::run(opts, &GuiReporter(shared.clone()));
        match res {
            Ok(o) => {
                log::info!("{}", o.summary);
                shared.code.store(0, Ordering::Release);
                shared.update(|v| {
                    v.phase = Phase::Done { launched: o.launched };
                    v.status = o.summary.clone();
                    v.detail = if o.launched {
                        "MCAP is starting. You can close this window.".into()
                    } else {
                        "Start it any time from the Start menu or the desktop.".into()
                    };
                    v.progress = Some(1.0);
                });
            }
            Err(e) => {
                log::error!("setup failed: {e}");
                shared.code.store(flow::exit_code(&e), Ordering::Release);
                let detail = match &e {
                    Error::Cancelled => "Nothing was changed.".to_owned(),
                    Error::NoRelease => "There is nothing to install yet. Try again later.".to_owned(),
                    _ => format!("{e}\nDetails: %LOCALAPPDATA%\\MCAP\\setup.log"),
                };
                shared.update(|v| {
                    v.phase = Phase::Failed;
                    v.status = match &e {
                        Error::Cancelled => "Setup was cancelled".into(),
                        Error::NoRelease => "No MCAP release is available yet".into(),
                        Error::Offline(_) => "Can't reach GitHub".into(),
                        _ => "Setup could not finish".into(),
                    };
                    v.detail = detail;
                    v.progress = None;
                });
            }
        }
    });
}

// ---------------------------------------------------------------------------------------------
// Window
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Retry,
    Close,
    CloseApp,
    Cancel,
}

struct Button {
    action: Action,
    label: &'static str,
    primary: bool,
    rect: RECT,
}

struct Fonts {
    title: HFONT,
    body: HFONT,
    small: HFONT,
    button: HFONT,
}

impl Fonts {
    fn new(dpi: u32) -> Fonts {
        let mk = |px: i32, weight: i32| unsafe {
            CreateFontW(
                -scale(px, dpi),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                FF_SWISS.0 as u32,
                w!("Segoe UI"),
            )
        };
        Fonts { title: mk(21, 600), body: mk(15, 400), small: mk(13, 400), button: mk(13, 600) }
    }
}

impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            for f in [self.title, self.body, self.small, self.button] {
                let _ = DeleteObject(HGDIOBJ(f.0));
            }
        }
    }
}

struct App {
    shared: Arc<Shared>,
    opts: Options,
    hinst: HINSTANCE,
    dpi: u32,
    fonts: Fonts,
    icon: HICON,
    hover: Option<Action>,
    pressed: Option<Action>,
    tracking: bool,
    anim: f32,
    anim_on: bool,
}

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

fn scale(v: i32, dpi: u32) -> i32 {
    (v as i64 * dpi as i64 / 96) as i32
}

fn load_icon(hinst: HINSTANCE, px: i32) -> HICON {
    unsafe {
        LoadImageW(Some(hinst), PCWSTR(1 as *const u16), IMAGE_ICON, px, px, LR_DEFAULTCOLOR)
            .map(|h| HICON(h.0))
            .unwrap_or_default()
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

impl App {
    fn s(&self, v: i32) -> i32 {
        scale(v, self.dpi)
    }

    fn buttons(&self, phase: Phase) -> Vec<Button> {
        let spec: &[(Action, &str, bool)] = match phase {
            Phase::Working => &[],
            Phase::WaitingForApp => &[(Action::Cancel, "Cancel", false), (Action::CloseApp, "Close MCAP", true)],
            Phase::Done { .. } => &[(Action::Close, "Close", true)],
            Phase::Failed => &[(Action::Close, "Close", false), (Action::Retry, "Try again", true)],
        };
        let (bw, bh, gap) = (self.s(104), self.s(32), self.s(8));
        let top = self.s(H - M - 32);
        let mut right = self.s(W - M);
        let mut out: Vec<Button> = spec
            .iter()
            .rev()
            .map(|&(action, label, primary)| {
                let rect = RECT { left: right - bw, top, right, bottom: top + bh };
                right -= bw + gap;
                Button { action, label, primary, rect }
            })
            .collect();
        out.reverse();
        out
    }

    fn hit(&self, x: i32, y: i32) -> Option<Action> {
        let phase = self.shared.snapshot().phase;
        self.buttons(phase)
            .into_iter()
            .find(|b| x >= b.rect.left && x < b.rect.right && y >= b.rect.top && y < b.rect.bottom)
            .map(|b| b.action)
    }

    fn paint(&self, hdc: HDC, width: i32, height: i32) {
        let v = self.shared.snapshot();
        unsafe {
            let fill = |r: RECT, c: u32| {
                let b = CreateSolidBrush(windows::Win32::Foundation::COLORREF(c));
                FillRect(hdc, &r, b);
                let _ = DeleteObject(HGDIOBJ(b.0));
            };
            let frame = |r: RECT, c: u32| {
                let b = CreateSolidBrush(windows::Win32::Foundation::COLORREF(c));
                FrameRect(hdc, &r, b);
                let _ = DeleteObject(HGDIOBJ(b.0));
            };
            let text = |s: &str, font: HFONT, color: u32, mut r: RECT, fmt: DRAW_TEXT_FORMAT| {
                let old = SelectObject(hdc, HGDIOBJ(font.0));
                SetTextColor(hdc, windows::Win32::Foundation::COLORREF(color));
                let mut buf = wide(s);
                if !buf.is_empty() {
                    DrawTextW(hdc, &mut buf, &mut r, fmt | DT_NOPREFIX);
                }
                SelectObject(hdc, old);
            };
            fill(RECT { left: 0, top: 0, right: width, bottom: height }, BG);
            SetBkMode(hdc, TRANSPARENT);

            // Header: icon, product name, headline.
            let icon_px = self.s(40);
            if !self.icon.is_invalid() {
                let _ = DrawIconEx(hdc, self.s(M), self.s(M - 2), self.icon, icon_px, icon_px, 0, None, DI_NORMAL);
            }
            let tx = self.s(M) + icon_px + self.s(14);
            let right = self.s(W - M);
            text("MCAP", self.fonts.title, TEXT, RECT { left: tx, top: self.s(M - 5), right, bottom: self.s(M + 22) }, DT_LEFT | DT_SINGLELINE);
            text(&v.headline, self.fonts.small, ACCENT, RECT { left: tx, top: self.s(M + 19), right, bottom: self.s(M + 38) }, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);

            // Status + detail.
            let (sx, sy) = (self.s(M), self.s(92));
            text(&v.status, self.fonts.body, TEXT, RECT { left: sx, top: sy, right, bottom: sy + self.s(22) }, DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS);
            let detail_bottom = if v.phase == Phase::Failed { self.s(H - M - 40) } else { self.s(152) };
            text(&v.detail, self.fonts.small, ACCENT, RECT { left: sx, top: sy + self.s(26), right, bottom: detail_bottom }, DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS);

            // Progress bar (hidden on failure).
            if v.phase != Phase::Failed {
                let (bx, by, bw, bh) = (self.s(M), self.s(160), self.s(W - 2 * M), self.s(3).max(2));
                fill(RECT { left: bx, top: by, right: bx + bw, bottom: by + bh }, TRACK);
                match v.progress {
                    Some(f) => {
                        let fw = (bw as f32 * f.clamp(0.0, 1.0)).round() as i32;
                        fill(RECT { left: bx, top: by, right: bx + fw, bottom: by + bh }, TEXT);
                    }
                    None => {
                        let seg = 0.28f32;
                        let start = self.anim * (1.0 + seg) - seg;
                        let l = bx + (bw as f32 * start.max(0.0)) as i32;
                        let r = bx + (bw as f32 * (start + seg).min(1.0)) as i32;
                        if r > l {
                            fill(RECT { left: l, top: by, right: r, bottom: by + bh }, TEXT);
                        }
                    }
                }
            }

            // Buttons: square, crisp; primary is filled light, secondary is outlined.
            for b in self.buttons(v.phase) {
                let hot = self.hover == Some(b.action);
                let down = hot && self.pressed == Some(b.action);
                if b.primary {
                    fill(b.rect, if hot && !down { WHITE } else { TEXT });
                    text(b.label, self.fonts.button, BG, b.rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                } else {
                    if hot {
                        fill(b.rect, HOVER);
                    }
                    frame(b.rect, if hot { ACCENT } else { EDGE });
                    text(b.label, self.fonts.button, TEXT, b.rect, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
                }
            }
        }
    }
}

fn with_app<R>(f: impl FnOnce(&mut App) -> R) -> Option<R> {
    APP.with(|a| a.try_borrow_mut().ok().and_then(|mut g| g.as_mut().map(f)))
}

fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn do_action(hwnd: HWND, action: Action) {
    let Some((shared, opts)) = with_app(|a| (a.shared.clone(), a.opts)) else { return };
    match action {
        Action::Retry => {
            log::info!("retry");
            spawn_worker(shared, opts);
        }
        Action::Close => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        Action::CloseApp => shared.decision.store(DECIDE_CLOSE_APP, Ordering::Release),
        Action::Cancel => shared.decision.store(DECIDE_CANCEL, Ordering::Release),
    }
}

fn refresh(hwnd: HWND) {
    let Some(phase_progress) = with_app(|a| {
        let v = a.shared.snapshot();
        let want_anim = v.progress.is_none() && v.phase != Phase::Failed;
        if want_anim != a.anim_on {
            a.anim_on = want_anim;
            unsafe {
                if want_anim {
                    SetTimer(Some(hwnd), TIMER_ANIM, 16, None);
                } else {
                    let _ = KillTimer(Some(hwnd), TIMER_ANIM);
                }
            }
        }
        // Keep the hover state valid when the button set changes.
        if a.hover.is_some() && !a.buttons(v.phase).iter().any(|b| Some(b.action) == a.hover) {
            a.hover = None;
        }
        v.phase
    }) else {
        return;
    };
    if let Phase::Done { launched: true } = phase_progress {
        unsafe { SetTimer(Some(hwnd), TIMER_AUTOCLOSE, 2500, None) };
    }
    invalidate(hwnd);
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut rc = RECT::default();
                let _ = GetClientRect(hwnd, &mut rc);
                let (w, h) = (rc.right - rc.left, rc.bottom - rc.top);
                let mem = CreateCompatibleDC(Some(hdc));
                let bmp = CreateCompatibleBitmap(hdc, w, h);
                let old = SelectObject(mem, HGDIOBJ(bmp.0));
                with_app(|a| a.paint(mem, w, h));
                let _ = BitBlt(hdc, 0, 0, w, h, Some(mem), 0, 0, SRCCOPY);
                SelectObject(mem, old);
                let _ = DeleteObject(HGDIOBJ(bmp.0));
                let _ = DeleteDC(mem);
                let _ = EndPaint(hwnd, &ps);
                return LRESULT(0);
            }
            WM_APP_REFRESH => {
                refresh(hwnd);
                return LRESULT(0);
            }
            WM_TIMER => {
                match wp.0 {
                    TIMER_ANIM => {
                        with_app(|a| a.anim = (a.anim + 0.011) % 1.0);
                        invalidate(hwnd);
                    }
                    TIMER_AUTOCLOSE => {
                        let _ = KillTimer(Some(hwnd), TIMER_AUTOCLOSE);
                        let _ = DestroyWindow(hwnd);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
                let changed = with_app(|a| {
                    if !a.tracking {
                        let mut tme = TRACKMOUSEEVENT {
                            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                            dwFlags: TME_LEAVE,
                            hwndTrack: hwnd,
                            dwHoverTime: 0,
                        };
                        a.tracking = TrackMouseEvent(&mut tme).is_ok();
                    }
                    let h = a.hit(x, y);
                    let changed = h != a.hover;
                    a.hover = h;
                    changed
                });
                if changed == Some(true) {
                    invalidate(hwnd);
                }
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                with_app(|a| {
                    a.tracking = false;
                    a.hover = None;
                    a.pressed = None;
                });
                invalidate(hwnd);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                with_app(|a| a.pressed = a.hover);
                invalidate(hwnd);
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let (x, y) = ((lp.0 & 0xFFFF) as i16 as i32, ((lp.0 >> 16) & 0xFFFF) as i16 as i32);
                let fire = with_app(|a| {
                    let hit = a.hit(x, y);
                    let p = a.pressed.take();
                    (hit.is_some() && hit == p).then_some(hit).flatten()
                })
                .flatten();
                invalidate(hwnd);
                if let Some(action) = fire {
                    do_action(hwnd, action);
                }
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                if (lp.0 & 0xFFFF) as u32 == HTCLIENT && with_app(|a| a.hover.is_some()) == Some(true) {
                    if let Ok(c) = LoadCursorW(None, IDC_HAND) {
                        SetCursor(Some(c));
                        return LRESULT(1);
                    }
                }
            }
            WM_KEYDOWN => {
                let key = wp.0 as u16;
                let pick = with_app(|a| {
                    let btns = a.buttons(a.shared.snapshot().phase);
                    if key == VK_RETURN.0 {
                        btns.iter().find(|b| b.primary).map(|b| b.action)
                    } else if key == VK_ESCAPE.0 {
                        btns.iter().find(|b| !b.primary).map(|b| b.action).or(Some(Action::Close))
                    } else {
                        None
                    }
                })
                .flatten();
                if let Some(action) = pick {
                    do_action(hwnd, action);
                    return LRESULT(0);
                }
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xFFFF) as u32;
                let r = &*(lp.0 as *const RECT);
                with_app(|a| {
                    a.dpi = dpi;
                    a.fonts = Fonts::new(dpi);
                    a.icon = load_icon(a.hinst, scale(40, dpi));
                });
                let _ = SetWindowPos(hwnd, None, r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOZORDER | SWP_NOACTIVATE);
                invalidate(hwnd);
                return LRESULT(0);
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wp, lp)
    }
}

/// Runs the windowed installer; returns the process exit code.
pub fn run(opts: Options) -> i32 {
    let shared = Arc::new(Shared {
        view: Mutex::new(View {
            headline: "Setup".into(),
            status: "Starting…".into(),
            detail: String::new(),
            progress: None,
            phase: Phase::Working,
        }),
        hwnd: AtomicIsize::new(0),
        decision: AtomicU8::new(DECIDE_NONE),
        code: AtomicI32::new(1602),
    });
    unsafe {
        let hinst: HINSTANCE = GetModuleHandleW(None).map(Into::into).unwrap_or_default();
        let dpi = GetDpiForSystem().max(96);
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            hInstance: hinst,
            hIcon: load_icon(hinst, GetSystemMetrics(SM_CXICON)),
            hIconSm: load_icon(hinst, GetSystemMetrics(SM_CXSMICON)),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH::default(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassExW(&wc) == 0 {
            log::error!("RegisterClassExW failed");
            return 1;
        }
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let mut rc = RECT { left: 0, top: 0, right: scale(W, dpi), bottom: scale(H, dpi) };
        let _ = AdjustWindowRectExForDpi(&mut rc, style, false, WINDOW_EX_STYLE(0), dpi);
        let (ww, wh) = (rc.right - rc.left, rc.bottom - rc.top);
        let mut work = RECT::default();
        let _ = SystemParametersInfoW(SPI_GETWORKAREA, 0, Some(&mut work as *mut RECT as *mut c_void), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
        let x = work.left + ((work.right - work.left) - ww) / 2;
        let y = work.top + ((work.bottom - work.top) - wh) / 2;

        APP.with(|a| {
            *a.borrow_mut() = Some(App {
                shared: shared.clone(),
                opts,
                hinst,
                dpi,
                fonts: Fonts::new(dpi),
                icon: load_icon(hinst, scale(40, dpi)),
                hover: None,
                pressed: None,
                tracking: false,
                anim: 0.0,
                anim_on: false,
            })
        });

        let hwnd = match CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            w!("MCAP Setup"),
            style,
            x,
            y,
            ww,
            wh,
            None,
            None,
            Some(hinst),
            None,
        ) {
            Ok(h) => h,
            Err(e) => {
                log::error!("CreateWindowExW failed: {e}");
                return 1;
            }
        };
        // Actual DPI of the monitor the window landed on.
        let real = GetDpiForWindow(hwnd);
        if real != 0 && real != dpi {
            with_app(|a| {
                a.dpi = real;
                a.fonts = Fonts::new(real);
                a.icon = load_icon(a.hinst, scale(40, real));
            });
            let mut rc = RECT { left: 0, top: 0, right: scale(W, real), bottom: scale(H, real) };
            let _ = AdjustWindowRectExForDpi(&mut rc, style, false, WINDOW_EX_STYLE(0), real);
            let _ = SetWindowPos(hwnd, None, 0, 0, rc.right - rc.left, rc.bottom - rc.top, SWP_NOMOVE | SWP_NOZORDER);
        }
        // Dark, background-matched title bar (Windows 10 20H1+ / Windows 11; ignored elsewhere).
        let dark = BOOL(1);
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const c_void, 4);
        let caption = BG;
        let _ = DwmSetWindowAttribute(hwnd, DWMWA_CAPTION_COLOR, &caption as *const _ as *const c_void, 4);

        shared.hwnd.store(hwnd.0 as isize, Ordering::Release);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        spawn_worker(shared.clone(), opts);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        shared.hwnd.store(0, Ordering::Release);
        APP.with(|a| a.borrow_mut().take());
    }
    shared.code.load(Ordering::Acquire)
}

/// Named mutex so two setups never race on the same install.
pub struct SingleInstance(HANDLE);

impl SingleInstance {
    pub fn acquire() -> Option<SingleInstance> {
        unsafe {
            let h = CreateMutexW(None, false, w!("Local\\MCAP-Setup-SingleInstance")).ok()?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(h);
                return None;
            }
            Some(SingleInstance(h))
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// Brings an already-running Setup window to the front.
pub fn focus_existing() {
    unsafe {
        if let Ok(h) = FindWindowW(CLASS, PCWSTR::null()) {
            let _ = ShowWindow(h, SW_RESTORE);
            let _ = SetForegroundWindow(h);
        }
    }
}

/// Simple modal message (used for `--help`).
pub fn message(text: &str, error: bool) {
    let t: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let style = if error { MB_ICONERROR } else { MB_ICONINFORMATION };
    unsafe {
        MessageBoxW(None, PCWSTR(t.as_ptr()), w!("MCAP Setup"), style | MB_OK);
    }
}
