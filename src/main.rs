//! Window lifetime, message loop and input wiring.

#![windows_subsystem = "windows"]

mod app;
mod client;
mod config;
mod font_catalog;
mod format;
mod model;
mod popup;
mod settings_window;
mod theme;
mod time;
mod ui;
mod worker;

#[cfg(test)]
#[path = "tests/main.rs"]
mod tests;

use std::cell::RefCell;

use ui::clipboard::{clipboard_text, set_clipboard_text};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateDCW, CreateSolidBrush,
    DeleteDC, DeleteObject, EndPaint, FillRect, GetDC, GetDeviceCaps, GetMonitorInfoW, HDC,
    HGDIOBJ, HORZSIZE, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO, MONITORINFOEXW,
    MonitorFromPoint, MonitorFromRect, MonitorFromWindow, PAINTSTRUCT, ReleaseDC, SRCCOPY,
    ScreenToClient, SelectObject, VERTSIZE,
};
use windows::Win32::Graphics::GdiPlus::{
    GdiplusShutdown, GdiplusStartup, GdiplusStartupInput, GdiplusStartupOutput,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::UI::HiDpi::SetProcessDpiAwarenessContext;
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, SetFocus, VK_A, VK_C, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_HOME, VK_LEFT,
    VK_NEXT, VK_PRIOR, VK_RIGHT, VK_SHIFT, VK_UP, VK_V, VK_X,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_BACK, VK_ESCAPE, VK_RETURN, VK_TAB,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GWL_EXSTYLE, GetWindowLongPtrW, SetWindowLongPtrW, *,
};
use windows::core::{PCWSTR, w};

use app::{App, LoginTarget, View};
use config::{
    Account, Config, FONT_SIZE_MAX, FONT_SIZE_MIN, OPACITY_MAX, OPACITY_MIN, WindowLevel,
    WindowState,
};
use theme::{Fonts, Painter};
use time::now_unix;
use ui::detail::{self, Button};
use ui::layout::Metrics;
use ui::login::{self, Action as LoginAction};
use ui::panel::{self, ListView};
use worker::{Command, Worker};

const CLASS_NAME: &str = "MagpiePanelWindow";
/// The error-detail popup's class. A second window rather than an overlay: the
/// document is larger than the panel and outlives any single frame of it.
const DETAIL_CLASS: &str = "MagpieDetailWindow";
/// Sent by the tracking requested in `WM_MOUSEMOVE`. Not exported by the
/// windows crate, so it is spelled out here.
const WM_MOUSELEAVE: u32 = 0x02A3;
const TIMER_POLL: usize = 1;
const TIMER_CARET: usize = 2;
/// Repaints so relative timestamps ("3 分钟前") stay honest while idle.
const TIMER_CLOCK: usize = 3;

/// Whether the cursor is over the header query box, in client coordinates.
fn over_query_box(hwnd: HWND) -> bool {
    if State::with(|s| s.app.is_login()).unwrap_or(true) {
        return false;
    }
    let mut cursor = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut cursor);
        let _ = ScreenToClient(hwnd, &mut cursor);
    }
    panel::query_box_rect(metrics_for(hwnd)).contains(cursor.x as f32, cursor.y as f32)
}

/// Whether Ctrl (or Shift for Ctrl+Shift+V) is held.
fn ctrl_down() -> bool {
    unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 }
}

/// Whether Shift is held, which extends the sign-in form's selection.
fn shift_down() -> bool {
    unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
}

/// Left button still down during a mouse move, i.e. a drag rather than a hover.
const MK_LBUTTON: usize = 0x0001;

/// Keep the scroll offset inside the range the current viewport allows.
fn clamp_scroll(hwnd: HWND) {
    let m = metrics_for(hwnd);
    State::with(|s| {
        let max = m.max_scroll(s.app.rows.len());
        s.app.scroll = s.app.scroll.clamp(0.0, max);
    });
}

/// Refit the window when the monitor under it changes *without* a Windows DPI
/// change.
///
/// `WM_DPICHANGED` only fires when the system's per-monitor DPI setting
/// differs between two screens, so dragging the panel between two
/// 100%-scaled monitors of different pixels-per-inch would otherwise leave it
/// the wrong size. This recomputes the physical-density scale, reloads the
/// fonts and resizes the window by the scale ratio, mirroring the
/// `WM_DPICHANGED` path minus its suggested rectangle (the move that triggered
/// this has already placed the window). It is a no-op when the scale is
/// unchanged, so it is cheap to call on every `WM_MOVE`.
fn sync_scale(hwnd: HWND) {
    let scale = window_scale(hwnd);
    let old = State::with(|s| s.scale).unwrap_or(scale);
    if (scale - old).abs() <= 0.01 {
        return;
    }
    State::with(|s| {
        s.fonts = Fonts::load(
            scale,
            &s.app.config.font_family,
            &s.app.config.cjk_font_family,
        );
        s.scale = scale;
    });

    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rc);
    }
    let ratio = if old > 0.0 { scale / old } else { 1.0 };
    let width = ((rc.right - rc.left) as f32 * ratio).round() as i32;
    let mut height = ((rc.bottom - rc.top) as f32 * ratio).round() as i32;

    // Whole rows only: derive the height from the row count so no partial
    // card is left over, and keep the panel inside this monitor's work area.
    let work = work_area_for(hwnd);
    if let Some(fitted) = fitted_list_height(scale, work.3 - work.1) {
        height = fitted;
    }
    let placed = config::clamp_to_virtual_screen(
        WindowState {
            x: rc.left,
            y: rc.top,
            width,
            height,
        },
        work,
        scale,
    );
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            placed.x,
            placed.y,
            placed.width,
            placed.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    clamp_scroll(hwnd);
    invalidate(hwnd);

    // The popup draws with the panel's fonts, so a new scale invalidates the
    // size it had — including a height the user dragged. Let it follow the
    // document again.
    let popup = State::with(|s| {
        let open = s.detail.as_mut()?;
        open.height_fit = true;
        Some(open.hwnd)
    })
    .flatten();
    if let Some(popup) = popup {
        invalidate(popup);
    }
}

/// Row count the panel's height follows. While the ledger has no raw rows at
/// all the window collapses to one row; a height the user chose by hand during
/// that empty spell holds until data comes back. The sign-in form is exempt.
fn list_fit_rows(configured: usize, empty: bool, manual: bool, login: bool) -> usize {
    if !login && empty && !manual {
        1
    } else {
        configured.max(1)
    }
}

fn list_rows(s: &mut State) -> usize {
    list_fit_rows(
        s.app.config.row_limit.max(1) as usize,
        s.app.raw_rows().is_empty(),
        s.empty_manual,
        s.app.is_login(),
    )
}

/// What the end of a hand move or resize means for the list. While the ledger
/// is empty the window is only a display placeholder, so moving it must not
/// overwrite the configured row count the panel returns to once data arrives.
#[derive(Debug, PartialEq, Eq)]
enum HandResize {
    /// Pure move: keep the row count and the current height.
    Moved,
    /// Resize during an empty spell: pause auto-shrink at the dragged height
    /// and adopt it as the row count when it is taller than the placeholder.
    EmptyPause,
    /// Resize with rows on screen (or on the sign-in form): adopt the visible
    /// row count.
    AdoptRows,
}

fn hand_resize(empty: bool, login: bool, height_before: i32, height_after: i32) -> HandResize {
    if !empty || login {
        return HandResize::AdoptRows;
    }
    if (height_after - height_before).abs() <= 1 {
        HandResize::Moved
    } else {
        HandResize::EmptyPause
    }
}

/// Row count a drag during an empty spell chooses: anything taller than the
/// one-row placeholder is a deliberate size the panel should return to when
/// data comes back. Still fitting only the placeholder is edge jitter, so the
/// configured count stays.
fn empty_resize_rows(visible: usize) -> Option<usize> {
    (visible > 1).then_some(visible)
}

/// Height the list window should settle at on a scale change. `None` while the
/// user is holding a hand-dragged height during an empty spell, so a monitor
/// move keeps that pause instead of snapping to the configured row count.
fn fitted_list_height(scale: f32, work_h: i32) -> Option<i32> {
    State::with(|s| {
        if s.empty_manual && s.app.raw_rows().is_empty() && !s.app.is_login() {
            return None;
        }
        Some(ui::layout::height_for_rows(list_rows(s), scale).min(work_h))
    })
    .flatten()
}

/// Rows that fit in the window at its current size.
fn current_visible_rows(hwnd: HWND) -> usize {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let height = (rc.bottom - rc.top) as f32;
    ui::layout::rows_in_height(height, window_scale(hwnd))
}

/// Context-menu command ids.
const MENU_REFRESH: usize = 1001;
const MENU_SETTINGS: usize = 1002;
const MENU_TOPMOST: usize = 1200;
const MENU_PIN_POSITION: usize = 1202;
const MENU_BOTTOMMOST: usize = 1203;
const MENU_NORMAL: usize = 1204;
const MENU_ROWS_5: usize = 1400;
const MENU_ROWS_10: usize = 1401;
const MENU_ROWS_15: usize = 1402;
const MENU_ROWS_20: usize = 1403;
const MENU_ROWS_30: usize = 1404;
const MENU_QUIT: usize = 1300;
/// Font-size submenu items: `MENU_FONT_BASE` = 10 px, `MENU_FONT_BASE + 14` =
/// 24 px. The menu lists common integer steps; the settings field accepts
/// anything in `config::FONT_SIZE_MIN..=FONT_SIZE_MAX`.
const MENU_FONT_BASE: usize = 1500;
const MENU_FONT_MAX: usize = MENU_FONT_BASE + 14;
/// Filter dropdown items, handled inside `show_filter_menu` rather than
/// `WM_COMMAND` because the menu is opened with `TPM_RETURNCMD`.
const MENU_FILTER_BASE: usize = 1600;

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

/// The request-detail popup, while it is open. There is at most one: opening a
/// second request's detail replaces the content instead of stacking windows.
struct DetailPopup {
    hwnd: HWND,
    /// Raw row, matched attempts and the request nonce remain stable across paints.
    session: model::DetailSession,
    /// Four-column log table, rebuilt from raw fields and matched attempts.
    doc: detail::Doc,
    scroll: f32,
    /// Content height as measured by the last paint, so a wheel event between
    /// two frames can clamp the offset without laying the document out again.
    content_h: f32,
    /// Whether the window height still follows the document. Cleared once the
    /// real content has landed or the user drags an edge, set again when the
    /// scale changes and the old size no longer means anything.
    height_fit: bool,
    hover: Option<Button>,
}

struct State {
    app: App,
    worker: Worker,
    fonts: Fonts,
    /// Model icons decoded from the files the mappings point at.
    logos: ui::logo::LogoCache,
    detail: Option<DetailPopup>,
    detail_nonce: u64,
    targets_revision: u64,
    settings: Option<settings_window::Popup>,
    settings_login: Option<settings_window::LoginReturn>,
    /// Whether the window currently lacks `WS_EX_NOACTIVATE`, i.e. can take
    /// keyboard focus. Mirrors `app.is_login()`.
    activatable: bool,
    /// Whether a mouse drag inside the sign-in form is in progress, i.e. the
    /// button went down on a field and has not been released yet.
    login_drag: bool,
    /// A click on a yellow mismatch dot while the upstream-model column is
    /// hidden shows that column for a moment; it hides again once the panel
    /// loses attention.
    peek_upstream: bool,
    /// Foreground window when the peek started. A no-activate panel never
    /// receives `WM_ACTIVATE`, so this is how a switch to another app is seen.
    peek_foreground: HWND,
    /// Draw scale (monitor physical density × `config.fontSize` / 12.5) the
    /// `fonts` were built for. Tracked so a monitor change can tell how much
    /// to grow the window: the panel's size is the same in logical units on
    /// every monitor, so device pixels must change by the ratio of the two
    /// scales.
    scale: f32,
    /// An empty ledger shrinks the window to one row; a hand resize or the
    /// row-count menu during that empty spell takes the height over until data
    /// comes back.
    empty_manual: bool,
}

impl State {
    fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
        STATE.with(|s| s.borrow_mut().as_mut().map(f))
    }
}

/// Width of the invisible grab margin along each window edge.
const RESIZE_BORDER: f32 = 6.0;

/// Which window edge the pointer is over, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Edge {
    Left,
    Right,
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Edge {
    fn hit_test(self) -> u32 {
        match self {
            Edge::Left => HTLEFT,
            Edge::Right => HTRIGHT,
            Edge::Top => HTTOP,
            Edge::Bottom => HTBOTTOM,
            Edge::TopLeft => HTTOPLEFT,
            Edge::TopRight => HTTOPRIGHT,
            Edge::BottomLeft => HTBOTTOMLEFT,
            Edge::BottomRight => HTBOTTOMRIGHT,
        }
    }

    /// Full-window cursor shown while hovering this edge.
    fn cursor_id(self) -> PCWSTR {
        match self {
            Edge::Left | Edge::Right => IDC_SIZEWE,
            Edge::Top | Edge::Bottom => IDC_SIZENS,
            Edge::TopLeft | Edge::BottomRight => IDC_SIZENWSE,
            Edge::TopRight | Edge::BottomLeft => IDC_SIZENESW,
        }
    }
}

/// Distance from the pointer to whichever edge is within the grab margin.
fn edge_at(m: Metrics, x: f32, y: f32) -> Option<Edge> {
    let (w, h) = (m.width, m.height);
    if x < 0.0 || y < 0.0 || x > w || y > h {
        return None;
    }
    // The table's width follows its columns, so a horizontal drag would be
    // undone by the next fit; only the top and bottom edges resize.
    let (left, right) = (false, false);
    let top = y <= RESIZE_BORDER;
    let bottom = y >= h - RESIZE_BORDER;
    Some(match (left, right, top, bottom) {
        (true, _, true, _) => Edge::TopLeft,
        (_, true, true, _) => Edge::TopRight,
        (true, _, _, true) => Edge::BottomLeft,
        (_, true, _, true) => Edge::BottomRight,
        (true, _, _, _) => Edge::Left,
        (_, true, _, _) => Edge::Right,
        (_, _, true, _) => Edge::Top,
        (_, _, _, true) => Edge::Bottom,
        _ => return None,
    })
}

/// Decide what the pointer is over, in the coordinates Windows expects from
/// `WM_NCHITTEST`.
///
/// * window margins  -> a resize edge
/// * anything clickable (cards on the list, controls on the sign-in form)
///   -> `HTCLIENT`, otherwise the press would be eaten as a window drag
fn hit_test(m: Metrics, x: f32, y: f32) -> isize {
    let pinned = State::with(|s| s.app.config.pin_position).unwrap_or(false);

    if !pinned && let Some(edge) = edge_at(m, x, y) {
        return edge.hit_test() as isize;
    }

    let clickable = State::with(|s| {
        if s.app.is_login() {
            s.app
                .login
                .as_ref()
                .is_some_and(|form| login::hit(form, m, x, y).is_some())
        } else {
            // A row is otherwise a drag handle, so a stray click can never open
            // anything; a row with something to explain — a request that failed,
            // or one that only succeeded after a failed attempt — is the
            // exception, since there the reason is one click away. The header
            // filter dropdown and the query box are clickable too.
            let view = list_view(s);
            panel::settings_button(m).contains(x, y)
                || panel::query_box_rect(m).contains(x, y)
                || (!view.pinned && panel::filter_button(m, &view).contains(x, y))
                || panel::hit_action_row(m, &view, x, y).is_some()
        }
    })
    .unwrap_or(false);

    if clickable || pinned {
        HTCLIENT as isize
    } else {
        HTCAPTION as isize
    }
}

fn metrics_for(hwnd: HWND) -> Metrics {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    Metrics::new(
        (rc.right - rc.left) as f32,
        (rc.bottom - rc.top) as f32,
        window_scale(hwnd),
    )
}

/// Windows' per-monitor DPI setting as a scale over the 96-DPI baseline GDI+
/// fonts are authored at. This is the system's *guess* at density and is used
/// only as a fallback when a monitor reports no usable physical size.
fn windows_dpi_scale(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 { 1.0 } else { dpi as f32 / 96.0 }
}

/// Scale that keeps the panel the same *physical* size on whichever monitor it
/// sits on, so two screens with the same Windows scaling but different
/// pixels-per-inch no longer leave the panel too small on the denser one.
///
/// The scale is the monitor's physical density (device pixels per screen inch,
/// from the EDID-reported glass size) over the 96-DPI authoring baseline, then
/// multiplied by `config.fontSize / 12.5` so the whole panel tracks the
/// user-chosen body font size. `GetDpiForWindow` is the fallback when the
/// driver reports no usable EDID.
fn window_scale(hwnd: HWND) -> f32 {
    // `font_size` is the body font in px at the 96-DPI baseline (authored
    // 12.5); scaling by `font_size / 12.5` keeps the whole panel in proportion
    // with the user-chosen text size.
    let tuner = State::with(|s| s.app.config.font_size).unwrap_or(12.5) / 12.5;
    let scale = monitor_density(hwnd)
        .map(|d| d * tuner)
        .unwrap_or_else(|| windows_dpi_scale(hwnd) * tuner);
    scale.clamp(0.25, 8.0)
}

/// Physical-density scale for the monitor nearest `hwnd`, or `None` when the
/// driver reports no usable EDID size (the common case for which `window_scale`
/// falls back to the Windows DPI guess).
fn monitor_density(hwnd: HWND) -> Option<f32> {
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFO>() as u32;
        if !GetMonitorInfoW(hmon, &mut info.monitorInfo).as_bool() {
            return None;
        }
        let rc = info.monitorInfo.rcMonitor;
        let px_w = rc.right - rc.left;
        let px_h = rc.bottom - rc.top;
        // szDevice holds the adapter path (`\\.\DISPLAY1`); CreateDC's driver
        // argument accepts it directly, and a DC on that device reports the
        // monitor's own physical dimensions via GetDeviceCaps.
        if info.szDevice[0] == 0 {
            return None;
        }
        let hdc = CreateDCW(
            PCWSTR(info.szDevice.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            None,
        );
        if hdc.is_invalid() {
            return None;
        }
        let mm_w = GetDeviceCaps(Some(hdc), HORZSIZE) as f32;
        let mm_h = GetDeviceCaps(Some(hdc), VERTSIZE) as f32;
        let _ = DeleteDC(hdc);
        ui::layout::physical_scale(px_w, px_h, mm_w, mm_h)
    }
}

/// 初始化文件日志。在 `main` 中任何可能失败的操作之前调用一次。
///
/// 日志写到 `base_dir()/panel.log`：这是 GUI 程序，控制台不可见，文件才有意义。
/// 初始化失败（目录无法创建、文件无法打开）一律容错——面板照常运行，只是失去
/// 审计轨迹。幂等：重复调用不会 panic，只保留首个 subscriber。
fn init_logging() {
    let dir = config::base_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        // 连日志目录都建不了，放弃文件日志（不可见，无需崩溃）。
        return;
    }
    let path = dir.join("panel.log");

    // 每次写事件重新打开并追加：实现简单、跨线程安全，且无需日志轮转。
    // 失败时退化为 `io::sink`，绝不 panic。
    let make_writer = {
        let path = path.clone();
        move || -> Box<dyn std::io::Write + Send> {
            match std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
            {
                Ok(file) => Box::new(file),
                Err(_) => Box::new(std::io::sink()),
            }
        }
    };

    let subscriber = tracing_subscriber::fmt()
        .with_writer(make_writer)
        .with_ansi(false)
        .with_target(true)
        .with_file(true)
        .with_line_number(true)
        .with_max_level(tracing::Level::INFO)
        .finish();

    // 幂等：已初始化则保留原有 subscriber，忽略错误。
    let _ = tracing::subscriber::set_global_default(subscriber);
}

fn main() {
    unsafe {
        init_logging();
        // A panic escaping a Win32 callback aborts the process; leave a trace
        // in the log so the next launch has something to explain it.
        std::panic::set_hook(Box::new(|info| {
            tracing::error!("panic: {info}");
        }));
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // Dark Win32 menus: load SetPreferredAppMode from uxtheme.dll.
        let uxtheme: Vec<u16> = "uxtheme.dll"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        if let Ok(h) = GetModuleHandleW(PCWSTR(uxtheme.as_ptr()))
            && let Some(proc) = GetProcAddress(h, windows::core::s!("SetPreferredAppMode"))
        {
            let func: unsafe extern "system" fn(u32) -> i32 = std::mem::transmute(proc);
            func(3); // AllowDark
        }

        let mut token = 0usize;
        let input = GdiplusStartupInput {
            GdiplusVersion: 1,
            DebugEventCallback: 0,
            SuppressBackgroundThread: windows::core::BOOL(0),
            SuppressExternalCodecs: windows::core::BOOL(0),
        };
        let mut output = GdiplusStartupOutput::default();
        if GdiplusStartup(&mut token, &input, &mut output).0 != 0 {
            return;
        }

        let mut config = Config::load();
        let stored = config::load_stored().unwrap_or_default();

        // A fresh install polls the gateway that ships with Magpie: it needs no
        // key and needs no setup, so the panel has something to show
        // immediately.
        if config.accounts.is_empty() {
            let id = config.fresh_account_id();
            config.upsert_account(Account {
                id,
                name: config::endpoint_host(&config.endpoint),
                endpoint: config.endpoint.clone(),
            });
            config.save();
        }

        let targets = worker::targets_from(&config, &stored);

        let worker = Worker::spawn(config.clone(), targets.clone());

        let Ok(instance) = windows::Win32::System::LibraryLoader::GetModuleHandleW(None) else {
            return;
        };

        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            hInstance: instance.into(),
            lpszClassName: w!("MagpiePanelWindow"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);

        // The detail popup's class: same drawing, separate lifetime.
        let detail_class: Vec<u16> = DETAIL_CLASS
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let detail_wc = WNDCLASSW {
            lpfnWndProc: Some(detail_proc),
            hInstance: instance.into(),
            lpszClassName: PCWSTR(detail_class.as_ptr()),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&detail_wc);

        let mut app = App::new(config.clone());
        app.stored = stored.clone();

        // Normal windows accept clicks, but only the form takes focus at startup.
        let wants_focus = app.is_login();
        let activatable = app.wants_activation();
        let state = State {
            app,
            worker,
            fonts: Fonts::load(1.0, &config.font_family, &config.cjk_font_family),
            logos: ui::logo::LogoCache::default(),
            detail: None,
            detail_nonce: 0,
            targets_revision: 0,
            settings: None,
            settings_login: None,
            activatable,
            login_drag: false,
            peek_upstream: false,
            peek_foreground: HWND::default(),
            scale: 1.0,
            empty_manual: false,
        };
        STATE.with(|s| *s.borrow_mut() = Some(state));

        let style = WS_POPUP;
        // Pinned layers stay passive except during text entry. Normal windows
        // omit WS_EX_NOACTIVATE so clicking raises them like other windows.
        // WS_EX_LAYERED lets `SetLayeredWindowAttributes` tune the whole-panel
        // opacity; the alpha is set to fully opaque at startup below and
        // adjusted from the settings field.
        let mut ex_style = WS_EX_TOOLWINDOW | WS_EX_LAYERED;
        if !activatable {
            ex_style |= WS_EX_NOACTIVATE;
        }
        if config.window_level() == WindowLevel::Topmost {
            ex_style |= WS_EX_TOPMOST;
        }

        // Create at the saved position with the saved size as a provisional
        // guess. The size that is actually correct depends on the DPI of the
        // monitor the window lands on, and that is only known once the window
        // exists (`GetDpiForWindow`); `GetDpiForMonitor` is deprecated and
        // returns 1.0 for a per-monitor-DPI-aware process, which is why
        // resolving the scale before creation does not work. So: create, read
        // the real scale, then resize to logical x scale.
        let saved = config.window;
        let saved_was_logical = config.logical_window;
        let provisional = if saved.x < 0 && saved.y < 0 {
            // First run: near the top-right of the primary work area. Moved to
            // the exact edge below, once the real size is known.
            let work = work_area_at(0, 0);
            (work.2 - saved.width - 24, work.1 + 24)
        } else {
            (saved.x, saved.y)
        };
        let cls = CLASS_NAME
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>();
        let title = "magpie-panel"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>();
        let Ok(hwnd) = CreateWindowExW(
            ex_style,
            PCWSTR(cls.as_ptr()),
            PCWSTR(title.as_ptr()),
            style,
            provisional.0,
            provisional.1,
            saved.width,
            saved.height,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            GdiplusShutdown(token);
            return;
        };

        // Per-monitor DPI: fonts were authored for 96 DPI, so scale them to the
        // monitor the window actually landed on.
        let scale = window_scale(hwnd);
        State::with(|s| {
            s.fonts = Fonts::load(
                scale,
                &s.app.config.font_family,
                &s.app.config.cjk_font_family,
            );
            s.scale = scale;
        });

        // Rounded corners and a dark title-less frame on Windows 11.
        apply_window_chrome(hwnd);

        // The size is logical from here on; record that so the one-time
        // conversion above is never repeated.
        if !saved_was_logical {
            State::with(|s| {
                s.app.config.logical_window = true;
                s.app.save();
            });
        }

        // Now that the scale is known, size the window so the panel is the same
        // apparent size on this monitor as on any other: the logical size times
        // the scale, with the height snapped to whole cards and clamped to the
        // work area so it can never extend below the screen.
        //
        // A config written before `logicalWindow` existed holds device pixels
        // measured on whatever monitor it was last saved on. Convert it once
        // here, where that monitor's scale is known (it is the one the window
        // just landed on); afterwards the file is written back in logical units.
        let logical_width = if saved_was_logical {
            saved.width
        } else {
            ui::layout::logical_px(saved.width.max(1), scale)
        };
        let work = work_area_for(hwnd);
        let width = ui::layout::device_px(logical_width, scale);
        // The connection form is taller than a short list window; size the
        // window to the form on first launch so every field is visible.
        let height = if wants_focus {
            ui::login::window_height(scale)
        } else {
            let rows = State::with(list_rows).unwrap_or_else(|| config.row_limit.max(1) as usize);
            ui::layout::height_for_rows(rows, scale)
        }
        .min(work.3 - work.1);
        let (x, y) = if saved.x < 0 && saved.y < 0 {
            // First run: pin to the top-right of the primary work area now that
            // the real width is known.
            (work.2 - width - 24, work.1 + 24)
        } else {
            (provisional.0, provisional.1)
        };
        let placed = config::clamp_to_virtual_screen(
            WindowState {
                x,
                y,
                width,
                height,
            },
            work,
            scale,
        );
        let _ = SetWindowPos(
            hwnd,
            None,
            placed.x,
            placed.y,
            placed.width,
            placed.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );

        let _ = ShowWindow(
            hwnd,
            if wants_focus {
                SW_SHOWNORMAL
            } else {
                SW_SHOWNOACTIVATE
            },
        );
        apply_opacity(hwnd, config.opacity);
        if wants_focus {
            // Get the keyboard immediately so the user can start typing.
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
        let _ = SetTimer(Some(hwnd), TIMER_POLL, 250, None);
        let _ = SetTimer(Some(hwnd), TIMER_CARET, 530, None);
        let _ = SetTimer(Some(hwnd), TIMER_CLOCK, 1000, None);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        State::with(|s| s.app.save());
        STATE.with(|s| *s.borrow_mut() = None);
        GdiplusShutdown(token);
    }
}

/// Work area of the monitor `hwnd` currently sits on.
///
/// A null `HWND` would make `MonitorFromWindow` answer for the *primary*
/// monitor, which is wrong the moment the panel lives on a second screen: the
/// saved size would be clamped against the wrong work area and the panel would
/// snap back to the primary monitor on every launch.
fn work_area_for(hwnd: HWND) -> (i32, i32, i32, i32) {
    unsafe {
        let hmon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            return (
                info.rcWork.left,
                info.rcWork.top,
                info.rcWork.right,
                info.rcWork.bottom,
            );
        }
    }
    (0, 0, 1920, 1080)
}

/// Work area of the monitor containing a screen point, for clamping a position
/// that has not been applied to a window yet.
fn work_area_at(x: i32, y: i32) -> (i32, i32, i32, i32) {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            return (
                info.rcWork.left,
                info.rcWork.top,
                info.rcWork.right,
                info.rcWork.bottom,
            );
        }
    }
    (0, 0, 1920, 1080)
}

/// Work area of the monitor a proposed window rectangle belongs to, i.e. the
/// one it overlaps most. Used while a move is still in flight: `MonitorFromWindow`
/// would answer for the monitor the window is *leaving*, which is exactly the
/// wrong screen to clamp a crossing drag against.
fn work_area_of_rect(rect: &RECT) -> (i32, i32, i32, i32) {
    unsafe {
        let hmon = MonitorFromRect(rect, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut info).as_bool() {
            return (
                info.rcWork.left,
                info.rcWork.top,
                info.rcWork.right,
                info.rcWork.bottom,
            );
        }
    }
    (0, 0, 1920, 1080)
}

/// Pull a proposed *outer* window rectangle back inside `work`. The size is
/// kept when it fits and shrunk to the work area when it does not, so the
/// result is always wholly visible — the panel has no title bar, so a piece
/// left off-screen could not be grabbed back.
fn clamp_window_rect(rect: RECT, work: (i32, i32, i32, i32), hwnd: HWND) -> WindowState {
    config::clamp_to_virtual_screen(
        WindowState {
            x: rect.left,
            y: rect.top,
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
        },
        work,
        window_scale(hwnd),
    )
}

/// Apply `clamp_window_rect` to a pending position/size change, honouring the
/// `SWP_NOMOVE`/`SWP_NOSIZE` bits so a caller that only wants to resize does
/// not get its origin moved.
fn constrain_to_work_area(hwnd: HWND, wp: &mut WINDOWPOS) {
    let reposition = !wp.flags.contains(SWP_NOMOVE);
    let resize = !wp.flags.contains(SWP_NOSIZE);
    if !reposition && !resize {
        return;
    }
    let mut current = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut current);
    }
    let (left, top) = if reposition {
        (wp.x, wp.y)
    } else {
        (current.left, current.top)
    };
    let (width, height) = if resize {
        (wp.cx, wp.cy)
    } else {
        (current.right - current.left, current.bottom - current.top)
    };
    if width <= 0 || height <= 0 {
        return;
    }
    let proposed = RECT {
        left,
        top,
        right: left + width,
        bottom: top + height,
    };
    let placed = clamp_window_rect(proposed, work_area_of_rect(&proposed), hwnd);
    if reposition {
        wp.x = placed.x;
        wp.y = placed.y;
    }
    if resize {
        wp.cx = placed.width;
        wp.cy = placed.height;
    }
}

/// Re-clamp the live window against the work area of the monitor it sits on now.
///
/// The modal loop behind a hand move is position-only, so a panel stretched on a
/// large monitor would still be too big for a smaller one it was just dragged
/// onto — `WM_MOVING` cannot shrink it, this can.
fn fit_window_to_work_area(hwnd: HWND) {
    let mut rect = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rect);
    }
    let placed = clamp_window_rect(rect, work_area_for(hwnd), hwnd);
    if placed.x == rect.left
        && placed.y == rect.top
        && placed.width == rect.right - rect.left
        && placed.height == rect.bottom - rect.top
    {
        return;
    }
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            placed.x,
            placed.y,
            placed.width,
            placed.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

fn apply_window_chrome(hwnd: HWND) {
    use windows::Win32::Graphics::Dwm::{DWMWA_WINDOW_CORNER_PREFERENCE, DwmSetWindowAttribute};
    unsafe {
        // DWMWCP_ROUND: match the rounded cards inside the panel.
        let preference: i32 = 2;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &preference as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
        // Dark frame so any system-drawn edge matches the panel background.
        const DWMWA_USE_IMMERSIVE_DARK_MODE: i32 = 20;
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE(DWMWA_USE_IMMERSIVE_DARK_MODE),
            &dark as *const _ as *const core::ffi::c_void,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

/// Apply the panel opacity as a Win32 layered-window alpha. The window must
/// carry `WS_EX_LAYERED` (set at creation); `SetLayeredWindowAttributes` with
/// `LWA_ALPHA` makes the whole window translucent without touching per-pixel
/// transparency. `opacity` is 0–100 percent; 100 is fully opaque.
fn apply_opacity(hwnd: HWND, opacity: u8) {
    let alpha = (opacity as u32 * 255 / 100) as u8;
    unsafe {
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), alpha, LWA_ALPHA);
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // Side effects are parked here rather than run inside the handlers: calls
    // like ShellExecuteW, SetWindowPos and DestroyWindow pump messages, which
    // re-enters this proc. Anything done while `STATE` is borrowed would then
    // panic on the re-entrant borrow.
    let mut actions: Vec<Action> = Vec::new();

    match msg {
        WM_PAINT => {
            if let Some(width) = paint(hwnd) {
                actions.push(Action::FitTableWidth(width));
            }
        }
        WM_NCHITTEST => {
            // A borderless WS_POPUP window has neither a sizing frame nor a
            // draggable title, so both are synthesised here. Anything that must
            // receive clicks has to be reported as HTCLIENT: HTCAPTION makes
            // Windows treat the press as a window drag and the control never
            // sees WM_LBUTTONDOWN.
            let mut rc = RECT::default();
            unsafe {
                let _ = GetWindowRect(hwnd, &mut rc);
            }
            let screen_x = (lp.0 & 0xFFFF) as i16 as f32;
            let screen_y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
            let x = screen_x - rc.left as f32;
            let y = screen_y - rc.top as f32;
            let m = Metrics::new(
                (rc.right - rc.left) as f32,
                (rc.bottom - rc.top) as f32,
                window_scale(hwnd),
            );

            return LRESULT(hit_test(m, x, y));
        }
        WM_NCLBUTTONDOWN => {
            // A press on one of the synthesised drag handles (the header, the
            // empty space, a row without a click) never reaches
            // `WM_LBUTTONDOWN`, so the temporary upstream column ends here.
            let peeked = State::with(|s| {
                if s.app.is_login() || !s.peek_upstream {
                    return false;
                }
                s.peek_upstream = false;
                true
            })
            .unwrap_or(false);
            if peeked {
                invalidate(hwnd);
            }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        WM_SETCURSOR => {
            let mut cursor = POINT::default();
            let mut rc = RECT::default();
            unsafe {
                let _ = GetCursorPos(&mut cursor);
                let _ = GetWindowRect(hwnd, &mut rc);
            }
            let m = Metrics::new(
                (rc.right - rc.left) as f32,
                (rc.bottom - rc.top) as f32,
                window_scale(hwnd),
            );
            let local_x = (cursor.x - rc.left) as f32;
            let local_y = (cursor.y - rc.top) as f32;
            // The connection form's text rows are the one place where the
            // pointer means "put the caret here", so they get the I-beam.
            let over_text = State::with(|s| {
                (s.app.is_login()
                    && s.app
                        .login
                        .as_ref()
                        .is_some_and(|f| login::hit_text_field(f, m, local_x, local_y)))
                    || (!s.app.is_login() && panel::query_box_rect(m).contains(local_x, local_y))
            })
            .unwrap_or(false);
            let pinned = State::with(|s| s.app.config.pin_position).unwrap_or(false);
            let shape = if over_text {
                IDC_IBEAM
            } else {
                match edge_at(m, local_x, local_y) {
                    Some(edge) => edge.cursor_id(),
                    // The hand signals "this is clickable"; pinned mode is not,
                    // so show an arrow even where `hit_test` reports `HTCLIENT`.
                    None if !pinned && hit_test(m, local_x, local_y) == HTCLIENT as isize => {
                        IDC_HAND
                    }
                    None => IDC_ARROW,
                }
            };
            if let Ok(handle) = unsafe { LoadCursorW(None, shape) } {
                unsafe {
                    SetCursor(Some(handle));
                }
                return LRESULT(1);
            }
        }
        WM_GETMINMAXINFO => {
            // Keep the panel usable: wide enough for the header's controls, tall
            // enough for the header and one row.
            let (min_w, min_h) = config::min_window_size(window_scale(hwnd));
            let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
            info.ptMinTrackSize = POINT { x: min_w, y: min_h };
            return LRESULT(0);
        }
        WM_EXITSIZEMOVE => {
            let mut before = RECT::default();
            unsafe {
                let _ = GetWindowRect(hwnd, &mut before);
            }
            // A hand move or resize just ended. The modal loop only moves a
            // window, so a panel stretched on a larger monitor is still too big
            // for the one it was just dragged onto; make it fit before deriving
            // the row count from its height.
            fit_window_to_work_area(hwnd);
            // The account form has a temporary working size; moving/resizing
            // it must not turn that height into a new request-count setting.
            if State::with(|s| s.settings_login.is_some()).unwrap_or(false) {
                save_window_state(hwnd);
                return LRESULT(0);
            }
            let mut after = RECT::default();
            unsafe {
                let _ = GetWindowRect(hwnd, &mut after);
            }
            let (empty, login) = State::with(|s| (s.app.raw_rows().is_empty(), s.app.is_login()))
                .unwrap_or((false, true));
            match hand_resize(
                empty,
                login,
                before.bottom - before.top,
                after.bottom - after.top,
            ) {
                HandResize::Moved => {
                    clamp_scroll(hwnd);
                    actions.push(Action::Save);
                }
                HandResize::EmptyPause => {
                    // Dragging the empty list taller only pauses auto-shrink
                    // at the chosen height; a height taller than the
                    // placeholder row is remembered as the row count so data
                    // comes back at that size.
                    let rows = current_visible_rows(hwnd);
                    clamp_scroll(hwnd);
                    State::with(|s| s.empty_manual = true);
                    if let Some(rows) = empty_resize_rows(rows) {
                        actions.push(Action::RefreshRowCount(rows));
                    }
                    actions.push(Action::Save);
                }
                HandResize::AdoptRows => {
                    // A manual resize changes how many rows fit; remember it and refetch
                    // exactly that many so the list fills the window without overflow.
                    let rows = current_visible_rows(hwnd);
                    clamp_scroll(hwnd);
                    State::with(|s| {
                        if s.app.raw_rows().is_empty() {
                            s.empty_manual = true;
                        }
                    });
                    actions.push(Action::RefreshRowCount(rows));
                    actions.push(Action::Save);
                }
            }
        }
        WM_SIZING => {
            // Hand resize: keep the drag rectangle inside the work area of the
            // monitor it is being dragged over, so the panel cannot be stretched
            // off a screen either.
            if lp.0 != 0 {
                let rect = unsafe { &mut *(lp.0 as *mut RECT) };
                let proposed = *rect;
                let placed = clamp_window_rect(proposed, work_area_of_rect(&proposed), hwnd);
                *rect = RECT {
                    left: placed.x,
                    top: placed.y,
                    right: placed.x + placed.width,
                    bottom: placed.y + placed.height,
                };
            }
        }
        WM_MOVING => {
            // The user is dragging the panel. Clamp the drag rectangle to the
            // work area of the monitor the cursor is over: the panel follows the
            // pointer onto whichever screen it is on, but can never be dragged
            // half off one.
            if lp.0 != 0 {
                let mut cursor = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut cursor);
                }
                let rect = unsafe { &mut *(lp.0 as *mut RECT) };
                let placed = clamp_window_rect(*rect, work_area_at(cursor.x, cursor.y), hwnd);
                *rect = RECT {
                    left: placed.x,
                    top: placed.y,
                    right: placed.x + placed.width,
                    bottom: placed.y + placed.height,
                };
            }
        }
        WM_WINDOWPOSCHANGING => {
            let wp = lp.0 as *mut WINDOWPOS;
            if !wp.is_null() {
                // Keep the panel pinned to the bottom of the Z order when
                // enabled: any attempt to raise it is redirected to HWND_BOTTOM
                // so it never floats above other windows.
                if State::with(|s| s.app.config.always_on_bottom && !s.app.is_login())
                    .unwrap_or(false)
                {
                    unsafe {
                        (*wp).hwndInsertAfter = HWND_BOTTOM;
                    }
                }
                // Every move and resize funnels through here — a hand drag, the
                // row-count menu, a monitor change — so this is the one place
                // that can keep the borderless panel wholly on a screen.
                unsafe {
                    constrain_to_work_area(hwnd, &mut *wp);
                }
            }
        }
        WM_ERASEBKGND => {}
        WM_TIMER => on_timer(hwnd, wp.0, &mut actions),
        WM_MOUSEMOVE => on_mouse_move(hwnd, wp, lp, &mut actions),
        WM_MOUSELEAVE => {
            let changed = State::with(|s| {
                let had = s.app.hover.is_some();
                s.app.hover = None;
                had
            });
            if changed == Some(true) {
                invalidate(hwnd);
            }
        }
        WM_LBUTTONDOWN => on_left_down(hwnd, lp, &mut actions),
        WM_LBUTTONUP => on_left_up(hwnd, lp, &mut actions),
        WM_RBUTTONUP | WM_CONTEXTMENU | WM_NCRBUTTONUP => actions.push(Action::ShowMenu),
        WM_MOUSEWHEEL => on_wheel(hwnd, wp, &mut actions),
        WM_KEYDOWN | WM_CHAR | WM_SYSKEYDOWN => on_key(hwnd, msg, wp, &mut actions),
        WM_DPICHANGED => {
            // Dragging the panel between monitors of different scale changes how
            // large everything must be drawn. The layout is authored in logical
            // units and `Metrics` multiplies by the scale per frame, so the
            // *window* has to grow by the same factor or the panel would render
            // a 1.5x layout inside an unscaled box and look cramped on the
            // high-DPI screen. Width and height are both rescaled from the
            // previous scale, then the height is snapped to whole cards.
            let old_scale = State::with(|s| s.scale).unwrap_or(1.0);
            let scale = window_scale(hwnd);
            let ratio = if old_scale > 0.0 {
                scale / old_scale
            } else {
                1.0
            };
            State::with(|s| {
                s.fonts = Fonts::load(
                    scale,
                    &s.app.config.font_family,
                    &s.app.config.cjk_font_family,
                );
                s.scale = scale;
            });

            let mut rc = RECT::default();
            unsafe {
                let _ = GetWindowRect(hwnd, &mut rc);
            }
            let (mut x, mut y) = (rc.left, rc.top);
            let width = ((rc.right - rc.left) as f32 * ratio).round() as i32;
            let mut height = ((rc.bottom - rc.top) as f32 * ratio).round() as i32;

            // The suggested rectangle carries the new position; take it so the
            // window lands where Windows wants it on the new monitor.
            if lp.0 != 0 {
                let suggested = unsafe { &*(lp.0 as *const RECT) };
                x = suggested.left;
                y = suggested.top;
            }

            // Whole rows only: derive the height from the row count instead of
            // trusting the scaled pixel value, so no partial row is left over.
            let work = work_area_at(x, y);
            if let Some(fitted) = fitted_list_height(scale, work.3 - work.1) {
                height = fitted;
            }

            unsafe {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    x,
                    y,
                    width,
                    height,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
            }
            clamp_scroll(hwnd);
            invalidate(hwnd);
        }
        WM_MOVE => sync_scale(hwnd),
        WM_DISPLAYCHANGE => {
            // A resolution or monitor-configuration change can alter the
            // physical density of the screen the panel sits on without a
            // Windows DPI change, so recompute the scale and refit. `sync_scale`
            // returns early when the scale is unchanged, so the work-area clamp
            // is applied separately: a monitor that was just unplugged must not
            // leave the panel stranded off-screen.
            sync_scale(hwnd);
            fit_window_to_work_area(hwnd);
        }
        WM_COMMAND => on_command(wp, &mut actions),
        WM_MOUSEACTIVATE => {
            // The query box is drawn by the panel, and a layered window with
            // WS_EX_NOACTIVATE never receives the keys for it. Drop the style
            // before this click is delivered so the panel can take them.
            if over_query_box(hwnd) {
                State::with(|s| {
                    s.app.query_editing = true;
                    s.app.query_caret = true;
                    s.activatable = true;
                });
                apply_activation(hwnd, true);
                unsafe {
                    let _ = SetForegroundWindow(hwnd);
                    let _ = SetFocus(Some(hwnd));
                }
                actions.push(Action::Redraw);
                return LRESULT(MA_ACTIVATE as isize);
            }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        WM_ACTIVATE if wp.0 as u32 & 0xFFFF == WA_INACTIVE => {
            // End query entry on focus loss, but normal windows must still be
            // able to activate on the next click.
            let was_list = State::with(|s| {
                if s.app.is_login() {
                    return false;
                }
                s.app.query_editing = false;
                // The temporary upstream-model column follows the panel's
                // attention: without activation it goes back into hiding.
                s.peek_upstream = false;
                true
            })
            .unwrap_or(false);
            if was_list {
                sync_activation(&mut actions);
                actions.push(Action::Redraw);
            }
        }
        WM_SIZE => actions.push(Action::Redraw),
        WM_CLOSE => actions.push(Action::Quit),
        WM_DESTROY => {
            save_window_state(hwnd);
            if let Some(popup) = State::with(|s| s.settings.as_ref().map(|p| p.hwnd)).flatten() {
                unsafe {
                    let _ = DestroyWindow(popup);
                }
            }
            // Owned windows go down with their owner anyway; closing the popup
            // here keeps the teardown explicit and its state cleanup ordered.
            if let Some(popup) = State::with(|s| s.detail.take().map(|p| p.hwnd)).flatten() {
                unsafe {
                    let _ = DestroyWindow(popup);
                }
            }
            unsafe {
                let _ = KillTimer(Some(hwnd), TIMER_POLL);
                let _ = KillTimer(Some(hwnd), TIMER_CARET);
                let _ = KillTimer(Some(hwnd), TIMER_CLOCK);
                PostQuitMessage(0);
            }
        }
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }

    run_actions(hwnd, actions);
    LRESULT(0)
}

/// Side effects that must run outside a `State` borrow.
enum Action {
    Redraw,
    Quit,
    /// State must be written to disk (after a drag or a settings change).
    Save,
    ShowMenu,
    /// Open the header filter dropdown at a screen point.
    ShowFilterMenu(POINT),
    ShowSettings(POINT),
    ReturnToSettings,
    /// Save the connection the form describes.
    SaveConnection,
    /// Resize the panel so the connection form fits (it is taller than a short
    /// list window), or back to the saved list geometry.
    FitLogin(bool),
    /// Apply the selected Z-order mode to the live window.
    SetWindowLevel(WindowLevel),
    /// Forget one saved account and its stored secrets.
    RemoveAccount(String),
    /// The window was resized by hand; fetch this many rows.
    RefreshRowCount(usize),
    /// Change the row count from the menu and resize the window to fit.
    ResizeToRows(usize),
    /// Change the body font size from the menu and refit the window; the whole
    /// panel scales with it.
    SetFontSize(f32),
    SetFontFamily(String),
    /// Change the panel opacity from the settings field; applied as a layered
    /// window alpha so the whole panel becomes translucent.
    SetOpacity(u8),
    /// Resize the window to the client width the table's columns asked for.
    FitTableWidth(i32),
    /// Follow the list's data: shrink to one row while the ledger is empty and
    /// return to the configured height once rows arrive.
    FitListHeight,
    /// Resize the detail popup to the client size its document asked for. The
    /// height is `None` once the user has taken over by dragging an edge.
    FitDetailSize {
        width: i32,
        height: Option<i32>,
    },
    /// Toggle `WS_EX_NOACTIVATE` so the window can (or cannot) take focus.
    SetActivatable(bool),
    /// Open the error-detail popup for a row of the list.
    ShowDetail(usize, POINT),
    /// Refresh a cached detail document after its visibility switches change.
    RedrawDetail,
    /// Close the window whose own proc raised this action.
    CloseWindow,
    /// Copy the open detail document to the clipboard.
    CopyDetail,
    /// Forget every saved gateway key; the connections stay listed.
    ClearKeys,
    /// Paste the clipboard into the focused connection-form field.
    Paste,
    /// Clear the focused connection-form field.
    ClearField,
    /// Put the form's selection on the clipboard.
    CopySelection,
    /// Cut the form's selection: copy it, then remove it. With no selection
    /// this clears the field, which is what the old Ctrl+X did.
    CutSelection,
}

fn run_actions(hwnd: HWND, mut actions: Vec<Action>) {
    // Actions can queue further actions (e.g. entering the sign-in view also
    // toggles the activation style), so drain rather than iterate once.
    while let Some(action) = actions.pop() {
        match action {
            Action::Redraw => invalidate(hwnd),
            Action::RedrawDetail => {
                let popup = State::with(|s| {
                    let open = s.detail.as_mut()?;
                    rebuild_doc(open, &s.app.config);
                    Some(open.hwnd)
                })
                .flatten();
                if let Some(popup) = popup {
                    invalidate(popup);
                }
            }
            Action::Quit => unsafe {
                let _ = DestroyWindow(hwnd);
            },
            Action::Save => save_window_state(hwnd),
            Action::ShowMenu => show_menu(hwnd),
            Action::ShowFilterMenu(point) => show_filter_menu(hwnd, point),
            Action::ShowSettings(point) => {
                if State::with(|s| s.settings_login.is_some()).unwrap_or(false) {
                    settings_window::finish_login(hwnd, true);
                } else {
                    settings_window::open(hwnd, point);
                }
            }
            Action::ReturnToSettings => settings_window::finish_login(hwnd, true),
            Action::SaveConnection => save_connection(hwnd),
            Action::FitLogin(true) => {
                if State::with(|s| s.settings_login.is_none()).unwrap_or(false) {
                    fit_login_window(hwnd);
                }
            }
            Action::FitLogin(false) => {
                if State::with(|s| s.settings_login.is_none()).unwrap_or(false) {
                    restore_list_window(hwnd);
                }
            }
            Action::SetWindowLevel(level) => {
                apply_window_level(hwnd, level);
                sync_activation(&mut actions);
            }
            Action::RefreshRowCount(rows) => {
                let limit = rows.max(1) as i64;
                State::with(|s| {
                    if s.app.config.row_limit != limit {
                        s.app.config.row_limit = limit;
                        s.app.scroll = 0.0;
                        // The worker keeps its own copy of the config, so the new
                        // limit has to be sent to it rather than only stored here.
                        s.worker.send(Command::SetRowLimit(limit));
                    }
                });
            }
            Action::ResizeToRows(rows) => {
                let limit = rows.max(1) as i64;
                State::with(|s| {
                    s.app.config.row_limit = limit;
                    s.app.scroll = 0.0;
                    // A height picked by hand while the list is empty holds
                    // until data comes back, just like a hand resize.
                    s.empty_manual = s.app.raw_rows().is_empty();
                    s.worker.send(Command::SetRowLimit(limit));
                });
                let scale = window_scale(hwnd);
                let work = work_area_for(hwnd);
                let height = ui::layout::height_for_rows(rows, scale).min(work.3 - work.1);
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut rc);
                }
                let _ = unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        rc.right - rc.left,
                        height,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
                save_window_state(hwnd);
                invalidate(hwnd);
            }
            Action::SetFontFamily(name) => {
                if !name.is_empty() && !theme::font_available(&name) {
                    continue;
                }
                let detail = State::with(|s| {
                    s.app.config.font_family = name;
                    s.fonts = Fonts::load(
                        s.scale,
                        &s.app.config.font_family,
                        &s.app.config.cjk_font_family,
                    );
                    s.app.save();
                    // Different glyph widths re-wrap the log, so the popup
                    // height no longer matches its document.
                    let open = s.detail.as_mut()?;
                    open.height_fit = true;
                    Some(open.hwnd)
                })
                .flatten();
                settings_window::reload_fonts();
                invalidate(hwnd);
                if let Some(detail) = detail {
                    invalidate(detail);
                }
            }
            Action::SetFontSize(size) => {
                // Clamp here too, so a value that slipped past the field (or a
                // stale config from a future range) cannot blow the layout up.
                let size = size.clamp(FONT_SIZE_MIN, FONT_SIZE_MAX);
                State::with(|s| s.app.config.font_size = size);
                // Re-derive the draw scale from the new font size, reload the
                // fonts and refit the window — `sync_scale` is the same path a
                // monitor change takes, so the panel stays consistent. It
                // reloads fonts, resizes, clamps scroll and invalidates.
                sync_scale(hwnd);
                save_window_state(hwnd);
            }
            Action::SetOpacity(opacity) => {
                let opacity = opacity.clamp(OPACITY_MIN, OPACITY_MAX);
                State::with(|s| {
                    s.app.config.opacity = opacity;
                    s.app.save();
                });
                apply_opacity(hwnd, opacity);
            }
            Action::FitListHeight => {
                let scale = window_scale(hwnd);
                let rows = State::with(|s| {
                    (s.settings_login.is_none() && !s.app.is_login()).then(|| list_rows(s))
                })
                .flatten();
                let Some(rows) = rows else { continue };
                let work = work_area_for(hwnd);
                let height = ui::layout::height_for_rows(rows, scale).min(work.3 - work.1);
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut rc);
                }
                if ((rc.bottom - rc.top) - height).abs() <= 1 {
                    continue;
                }
                let _ = unsafe {
                    SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        rc.right - rc.left,
                        height,
                        SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
                    )
                };
                invalidate(hwnd);
            }
            Action::FitTableWidth(width) => {
                // The table asked for a width the window does not have yet.
                // Clamping may pull the window back in (a table wider than the
                // screen stays at the screen's edge) and may shift x with it;
                // when nothing changed there is nothing to do, which is also
                // what stops a too-wide table from resizing on every paint.
                let scale = window_scale(hwnd);
                let work = work_area_for(hwnd);
                let mut rc = RECT::default();
                unsafe {
                    let _ = GetWindowRect(hwnd, &mut rc);
                }
                if width == rc.right - rc.left {
                    continue;
                }
                let placed = config::clamp_to_virtual_screen(
                    WindowState {
                        x: rc.left,
                        y: rc.top,
                        width,
                        height: rc.bottom - rc.top,
                    },
                    work,
                    scale,
                );
                if placed.width == rc.right - rc.left && placed.x == rc.left {
                    continue;
                }
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        placed.x,
                        placed.y,
                        placed.width,
                        placed.height,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                save_window_state(hwnd);
                invalidate(hwnd);
            }
            Action::FitDetailSize { width, height } => fit_detail_size(hwnd, width, height),
            Action::Paste => {
                if let Some(text) = clipboard_text() {
                    State::with(|s| {
                        if let Some(form) = s.app.login.as_mut() {
                            form.paste(&text);
                        }
                    });
                    invalidate(hwnd);
                }
            }
            Action::ClearField => {
                State::with(|s| {
                    if let Some(form) = s.app.login.as_mut() {
                        form.clear_focused();
                    }
                });
                invalidate(hwnd);
            }
            Action::CopySelection => {
                let text =
                    State::with(|s| s.app.login.as_ref().and_then(|form| form.selected_text()))
                        .flatten();
                if let Some(text) = text {
                    set_clipboard_text(&text);
                }
            }
            Action::CutSelection => {
                let cut =
                    State::with(|s| s.app.login.as_mut().and_then(|form| form.take_selection()))
                        .flatten();
                match cut {
                    Some(text) => set_clipboard_text(&text),
                    // Nothing selected: Ctrl+X keeps its old meaning of
                    // "replace this value".
                    None => actions.push(Action::ClearField),
                }
                invalidate(hwnd);
            }
            Action::SetActivatable(enabled) => {
                apply_activation(hwnd, enabled);
                State::with(|s| s.activatable = enabled);
            }
            Action::RemoveAccount(id) => {
                State::with(|s| {
                    // `remove_account` also drops the connection's provider
                    // filters; the key blob is the only other place it lives.
                    s.app.config.remove_account(&id);
                    s.app.issues.retain(|issue| issue.id != id);
                    s.app.open_accounts.retain(|account| account != &id);
                    s.app.accounts = s.app.config.accounts.clone();
                    let mut stored = s.app.stored.clone();
                    stored.forget_account(&id);
                    s.app.stored = stored;
                    s.app.config.store(&s.app.stored.clone());
                    s.app.save();
                    s.app.rebuild();
                    send_targets(s);
                    // Deleting the last connection leaves nothing to poll, so
                    // the form comes back up for a new one.
                    if s.app.accounts.is_empty() {
                        s.app
                            .open_login(Some("已删除连接,请添加一个".into()), LoginTarget::Add);
                    } else {
                        s.app.status = Some(("已删除连接".into(), false));
                    }
                });
                sync_activation(&mut actions);
                invalidate(hwnd);
            }
            Action::ShowDetail(index, point) => open_detail(hwnd, index, point),
            Action::CloseWindow => unsafe {
                let _ = DestroyWindow(hwnd);
            },
            Action::CopyDetail => copy_detail_text(),
            Action::ClearKeys => {
                config::clear_stored();
                // The connections keep their names and endpoints — only the
                // gateway keys go — so a remote gateway simply starts failing
                // its polls until a key is supplied again.
                State::with(|s| {
                    s.app.stored = config::Stored::default();
                    s.app.probe = None;
                    s.app.status = Some(("已清除保存的网关密钥".into(), false));
                    send_targets(s);
                });
                invalidate(hwnd);
            }
        }
    }
    settings_window::redraw();
}

fn invalidate(hwnd: HWND) {
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn save_window_state(hwnd: HWND) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rc);
    }
    // Persist the size in logical (96-DPI) units. Storing device pixels would
    // make the remembered size depend on which monitor the panel happened to be
    // on when it was last closed, so reopening on a different screen would come
    // back the wrong size. Position stays in device pixels — it is a screen
    // coordinate, not a length.
    let scale = window_scale(hwnd);
    State::with(|s| {
        // Account editing temporarily expands a compact panel. Persist its
        // original geometry rather than the form's working size.
        if let Some(previous) = &s.settings_login {
            let original = previous.geometry;
            rc = RECT {
                left: original.x,
                top: original.y,
                right: original.x + original.width,
                bottom: original.y + original.height,
            };
        }
        // An empty list's collapsed or hand-dragged height is only a display
        // state; persist the configured list height instead.
        let empty_auto =
            s.app.raw_rows().is_empty() && (s.settings_login.is_some() || !s.app.is_login());
        let height = if empty_auto {
            ui::layout::height_for_rows(s.app.config.row_limit.max(1) as usize, scale)
        } else {
            (rc.bottom - rc.top).max(240)
        };
        s.app.config.logical_window = true;
        s.app.config.window = WindowState {
            x: rc.left,
            y: rc.top,
            width: ui::layout::logical_px((rc.right - rc.left).max(320), scale),
            height: ui::layout::logical_px(height, scale),
        };
        s.app.save();
    });
}

/// Make the window tall enough for the sign-in form without writing that
/// temporary height to the saved list geometry.
fn fit_login_window(hwnd: HWND) {
    let scale = window_scale(hwnd);
    let work = work_area_for(hwnd);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rc);
    }
    let height = ui::login::window_height(scale).min(work.3 - work.1);
    if (rc.bottom - rc.top) >= height {
        return;
    }
    let placed = config::clamp_to_virtual_screen(
        WindowState {
            x: rc.left,
            y: rc.top,
            width: rc.right - rc.left,
            height,
        },
        work,
        scale,
    );
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            placed.x,
            placed.y,
            placed.width,
            placed.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    invalidate(hwnd);
}

/// Return to the saved list size after the sign-in form. `save_window_state`
/// kept the list geometry while the form was up, so it is still the truth.
fn restore_list_window(hwnd: HWND) {
    let (rows, logical_width) = State::with(|s| (list_rows(s), s.app.config.window.width.max(320)))
        .unwrap_or((config::DEFAULT_ROWS, 452));
    let scale = window_scale(hwnd);
    let work = work_area_for(hwnd);
    let height = ui::layout::height_for_rows(rows, scale).min(work.3 - work.1);
    let width = ui::layout::device_px(logical_width, scale);
    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rc);
    }
    let placed = config::clamp_to_virtual_screen(
        WindowState {
            x: rc.left,
            y: rc.top,
            width,
            height,
        },
        work,
        scale,
    );
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            placed.x,
            placed.y,
            placed.width,
            placed.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    invalidate(hwnd);
}

/// One character typed into the header query box.
fn type_query_char(app: &mut App, ch: char) -> bool {
    if ch.is_control() || app.query_draft.chars().count() >= 64 {
        return false;
    }
    app.query_draft.push(ch);
    app.query_caret = true;
    true
}

/// Enter in the header box narrows the list locally; an empty box clears it.
/// The rows are already in memory, so no round trip is needed.
fn submit_query(hwnd: HWND) {
    State::with(|s| s.app.apply_query());
    invalidate(hwnd);
}

/// Render a frame into an off-screen bitmap and present it with a single
/// `BitBlt`. Centralises the double-buffer scaffolding shared by `paint` and
/// `paint_detail`, and bails out cleanly if either GDI allocation fails
/// (design issue #14) so a failed `CreateCompatibleDC`/`CreateCompatibleBitmap`
/// can never feed a null handle into `SelectObject`/`BitBlt`. Returns whatever
/// `draw` produced, or `None` if the buffer could not be set up.
fn with_double_buffer<F, R>(hdc: HDC, rc: RECT, draw: F) -> Option<R>
where
    F: FnOnce(Painter) -> R,
{
    unsafe {
        let mem = CreateCompatibleDC(Some(hdc));
        if mem.is_invalid() {
            return None;
        }
        let bitmap = CreateCompatibleBitmap(hdc, rc.right.max(1), rc.bottom.max(1));
        if bitmap.is_invalid() {
            let _ = DeleteDC(mem);
            return None;
        }
        let previous = SelectObject(mem, HGDIOBJ(bitmap.0));

        let brush = CreateSolidBrush(COLORREF(theme::BG & 0x00FF_FFFF));
        FillRect(mem, &rc, brush);
        let _ = DeleteObject(HGDIOBJ(brush.0));

        let result = Painter::new(mem).map(draw);

        let _ = BitBlt(hdc, 0, 0, rc.right, rc.bottom, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, previous);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(mem);
        result
    }
}

/// Paint one frame. Returns the client width the panel wants to be — the
/// table's column fit — when it differs from the one it has, so the caller can
/// queue a resize; `None` means the current size is right.
fn paint(hwnd: HWND) -> Option<i32> {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        let m = Metrics::new(
            (rc.right - rc.left) as f32,
            (rc.bottom - rc.top) as f32,
            window_scale(hwnd),
        );

        // Draw the whole frame into an off-screen bitmap and present it with one
        // BitBlt. Painting the window DC directly lets each invalidate show a
        // partially drawn frame, which the user sees as flicker.
        let desired = with_double_buffer(hdc, rc, |painter| {
            State::with(|s| {
                if s.app.is_login() {
                    if let Some(form) = s.app.login.as_ref() {
                        login::draw(&painter, &s.fonts, form, m);
                    }
                    None
                } else {
                    // Re-read any icon whose file changed since the last frame;
                    // the cache checks one timestamp per distinct source.
                    s.logos.refresh(s.app.rows.iter().flat_map(|row| {
                        [
                            row.logo.as_deref(),
                            row.provider_logo.as_deref(),
                            row.agent_logo.as_deref(),
                        ]
                        .into_iter()
                        .flatten()
                        .map(|logo| logo.source.as_str())
                    }));
                    let view = ListView {
                        rows: &s.app.rows,
                        now: now_unix(),
                        scroll: s.app.scroll,
                        hover: s.app.hover,
                        selected: s.app.selected,
                        status_text: s.app.status.clone(),
                        accounts: &s.app.accounts,
                        settings_alert: s.app.any_issue(),
                        pinned: s.app.config.pin_position,
                        filter: s.app.filter,
                        hidden_fields: &s.app.config.hidden_fields,
                        peek_upstream: s.peek_upstream,
                        field_order: s.app.config.ordered_fields(),
                        name_color_theme: s.app.config.name_color_theme,
                        query: s.app.query.as_deref(),
                        query_draft: &s.app.query_draft,
                        query_editing: s.app.query_editing,
                        query_caret: s.app.query_caret,
                    };
                    panel::draw(&painter, &s.fonts, m, &view, &s.logos)
                }
            })
            .flatten()
        })
        .flatten();

        let _ = EndPaint(hwnd, &ps);

        // Within a pixel is already right: rounding alone must not queue a
        // resize, or every repaint would ask for one more.
        desired
            .filter(|w| (w - m.width).abs() > 1.0)
            .map(|w| w.ceil() as i32)
    }
}

fn on_timer(hwnd: HWND, id: usize, actions: &mut Vec<Action>) {
    match id {
        TIMER_POLL => {
            pump_worker(actions);
            // A topmost no-activate panel never receives `WM_ACTIVATE`, so the
            // peek also ends when another window takes the foreground.
            let peek_ended = State::with(|s| {
                if !s.peek_upstream || unsafe { GetForegroundWindow() } == s.peek_foreground {
                    return false;
                }
                s.peek_upstream = false;
                true
            })
            .unwrap_or(false);
            if peek_ended {
                actions.push(Action::Redraw);
            }
            let done =
                State::with(|s| s.settings_login.is_some() && !s.app.is_login()).unwrap_or(false);
            if done {
                settings_window::finish_login(hwnd, false);
            }
        }
        // Only the ages change between polls, and only while the list is shown.
        TIMER_CLOCK => {
            if State::with(|s| s.app.is_login()) == Some(false) {
                actions.push(Action::Redraw);
            }
        }
        TIMER_CARET => {
            // Blink the caret while a text field holds focus.
            let blink = State::with(|s| {
                if s.app.query_editing {
                    s.app.query_caret = !s.app.query_caret;
                    return true;
                }
                if !s.app.is_login() {
                    return false;
                }
                let Some(form) = s.app.login.as_mut() else {
                    return false;
                };
                form.caret_on = !form.caret_on;
                true
            });
            if blink == Some(true) {
                actions.push(Action::Redraw);
            }
        }
        _ => {}
    }
    let _ = hwnd;
}

/// Apply worker output; the list redraws only when something actually changed.
fn pump_worker(actions: &mut Vec<Action>) {
    let mut popup: Option<HWND> = None;
    let mut left_login = false;
    let mut refit = false;
    let changed = State::with(|s| {
        let updates = s.worker.drain();
        if updates.is_empty() {
            return false;
        }
        let was_login = s.app.is_login();
        let was_empty = s.app.raw_rows().is_empty();
        let was_manual = s.empty_manual;
        let mut app_updates = Vec::new();
        for update in updates {
            match update {
                worker::Update::Detail { ticket, detail } => {
                    let endpoint = s
                        .app
                        .config
                        .account(&ticket.identity.account_id)
                        .map(|a| a.endpoint.as_str());
                    if let Some(open) = s.detail.as_mut() {
                        open.session
                            .receive(&ticket, detail, s.targets_revision, endpoint);
                    }
                }
                other => app_updates.push(other),
            }
        }
        s.app.apply_updates(app_updates);
        let now_empty = s.app.raw_rows().is_empty();
        if !now_empty {
            // Data is back: a height chosen during the empty spell no longer
            // holds, and the next empty spell collapses again.
            s.empty_manual = false;
        }
        refit = now_empty != was_empty || was_manual != s.empty_manual;
        if let Some(open) = s.detail.as_mut() {
            let endpoint = s
                .app
                .config
                .account(&open.session.ticket.identity.account_id)
                .map(|a| a.endpoint.as_str());
            if open.session.ticket.revision == s.targets_revision
                && endpoint == Some(open.session.ticket.endpoint.as_str())
            {
                open.session.refresh(s.app.raw_rows());
            }
            rebuild_doc(open, &s.app.config);
        }
        left_login = was_login && !s.app.is_login();
        popup = s.detail.as_ref().map(|p| p.hwnd);
        true
    });
    if changed == Some(true) {
        actions.push(Action::Redraw);
        if refit {
            actions.push(Action::FitListHeight);
        }
        // The popup is a separate window: `Action::Redraw` only reaches the one
        // that raised it.
        if let Some(hwnd) = popup {
            invalidate(hwnd);
        }
        sync_activation(actions);
        if left_login {
            actions.push(Action::FitLogin(false));
        }
    }
}

/// Rebuild the log table after new data or name mappings arrive.
fn rebuild_doc(open: &mut DetailPopup, config: &config::Config) {
    open.doc = detail::Doc::with_detail(&open.session.raw_row, &open.session.detail, config);
}

/// Normal windows accept focus on click; pinned layers only need it for the
/// connection form or query entry. A poll must not take it away mid-entry.
fn sync_activation(actions: &mut Vec<Action>) {
    let (wants, login, has) =
        State::with(|s| (s.app.wants_activation(), s.app.is_login(), s.activatable))
            .unwrap_or((false, false, false));
    if wants != has {
        actions.push(Action::SetActivatable(wants));
    }
    // The form is taller than a short list window, so the panel grows while it
    // is up and returns to the list size afterwards. Pushed even when the
    // activation style did not change, since a different account form can be
    // the same size as the last one.
    if login {
        actions.push(Action::FitLogin(true));
    }
}

fn apply_window_level(hwnd: HWND, level: WindowLevel) {
    let insert_after = match level {
        WindowLevel::Normal => HWND_NOTOPMOST,
        WindowLevel::Topmost => HWND_TOPMOST,
        WindowLevel::Bottommost => HWND_BOTTOM,
    };
    unsafe {
        let flags = SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE;
        let _ = SetWindowPos(hwnd, Some(insert_after), 0, 0, 0, 0, flags);
        if level == WindowLevel::Normal {
            // NOTOPMOST does not raise an already non-topmost window, so a
            // panel leaving bottom mode also needs a one-time raise.
            let _ = SetWindowPos(hwnd, Some(HWND_TOP), 0, 0, 0, 0, flags);
        }
    }
}

/// Add or remove `WS_EX_NOACTIVATE`. The style is cached, so it is flushed
/// before anything tries to focus a child of this window.
pub(crate) fn apply_activation(hwnd: HWND, enabled: bool) {
    unsafe {
        let current = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let no_activate = WS_EX_NOACTIVATE.0 as isize;
        let next = if enabled {
            current & !no_activate
        } else {
            current | no_activate
        };
        if next != current {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, next);
            let _ = SetWindowPos(
                hwnd,
                None,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
            );
        }
    }
    // Both the sign-in form and the header id field are drawn by the panel,
    // so the panel itself takes the keyboard.
    let typing = State::with(|s| s.app.is_login() || s.app.query_editing).unwrap_or(false);
    if enabled && !settings_window::is_visible() && typing {
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
    }
}

fn on_mouse_move(hwnd: HWND, wp: WPARAM, lp: LPARAM, actions: &mut Vec<Action>) {
    let x = (lp.0 & 0xFFFF) as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
    let m = metrics_for(hwnd);

    // A drag inside the sign-in form extends its selection, the way dragging
    // over text does anywhere else.
    let dragging = State::with(|s| s.app.is_login() && s.login_drag).unwrap_or(false);
    if dragging && wp.0 & MK_LBUTTON != 0 {
        let hdc = unsafe { GetDC(Some(hwnd)) };
        if !hdc.is_invalid() {
            let painter = Painter::new(hdc);
            let changed = State::with(|s| {
                let fonts = &s.fonts;
                let Some(form) = s.app.login.as_mut() else {
                    return false;
                };
                painter
                    .as_ref()
                    .is_some_and(|p| login::place_caret(p, fonts, form, m, x, y, false))
            });
            drop(painter);
            unsafe {
                let _ = ReleaseDC(Some(hwnd), hdc);
            }
            if changed == Some(true) {
                actions.push(Action::Redraw);
            }
        }
        return;
    }

    let mut needs_paint = false;
    State::with(|s| {
        if s.app.is_login() {
            return;
        }
        let hover = m.row_at(y, s.app.scroll, s.app.rows.len());
        if hover != s.app.hover {
            s.app.hover = hover;
            needs_paint = true;
        }
    });

    unsafe {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        let _ = TrackMouseEvent(&mut tme);
    }
    let _ = x;
    if needs_paint {
        actions.push(Action::Redraw);
    }
}

fn on_left_down(hwnd: HWND, lp: LPARAM, actions: &mut Vec<Action>) {
    let x = (lp.0 & 0xFFFF) as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
    let m = metrics_for(hwnd);

    // A press anywhere but a yellow row ends the temporary upstream column.
    let peek_ended = State::with(|s| {
        if s.app.is_login() {
            return false;
        }
        end_upstream_peek(s, m, x, y)
    })
    .unwrap_or(false);
    if peek_ended {
        actions.push(Action::Redraw);
    }

    if State::with(|s| !s.app.is_login()).unwrap_or(false)
        && panel::settings_button(m).contains(x, y)
    {
        actions.push(Action::ShowSettings(popup::click_point(hwnd, lp)));
        return;
    }

    // A click that lands on the well around the edit (its border is a pixel
    // or two wider than the control) still has to put the caret there.
    if State::with(|s| !s.app.is_login()).unwrap_or(false)
        && panel::query_box_rect(m).contains(x, y)
    {
        State::with(|s| {
            s.app.query_editing = true;
            s.app.query_caret = true;
            s.activatable = true;
        });
        apply_activation(hwnd, true);
        unsafe {
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(hwnd));
        }
        actions.push(Action::Redraw);
        return;
    }

    // The header filter button opens a dropdown; pinned mode is display-only.
    let on_filter = State::with(|s| {
        if s.app.is_login() || s.app.config.pin_position {
            return false;
        }
        let view = list_view(s);
        panel::filter_button(m, &view).contains(x, y)
    })
    .unwrap_or(false);
    if on_filter {
        State::with(|s| s.app.query_editing = false);
        actions.push(Action::ShowFilterMenu(popup::click_point(hwnd, lp)));
        return;
    }

    let mut redraw = false;

    // A GDI+ session to measure text with, so the caret can be placed at the
    // character under the pointer. One DC and one graphics object per click.
    let hdc = unsafe { GetDC(Some(hwnd)) };
    let painter = (!hdc.is_invalid()).then(|| Painter::new(hdc)).flatten();

    State::with(|s| {
        if s.app.is_login() {
            let action = s.app.login.as_ref().and_then(|f| login::hit(f, m, x, y));
            redraw = true;
            match action {
                Some(LoginAction::Back) => actions.push(Action::ReturnToSettings),
                Some(LoginAction::Submit) => actions.push(Action::SaveConnection),
                Some(LoginAction::Focus(field)) => {
                    // The press both focuses the field and drops the caret
                    // where it landed; a drag that follows extends the
                    // selection from there.
                    if let Some(f) = s.app.login.as_mut() {
                        if let Some(p) = painter.as_ref() {
                            login::place_caret(p, &s.fonts, f, m, x, y, true);
                        } else {
                            f.focus_field(field);
                        }
                    }
                    // The button is down on a field: whatever moves next is a
                    // drag, until it is released.
                    s.login_drag = true;
                }
                None => {}
            }
            return;
        }

        // Filter chips take the press; row selection only happens on the list
        // proper. Pinned mode is display-only: a click must not select a row,
        // only the right-click menu opens anything. Filtering is local — the
        // fetched rows are already in memory — so no round trip is needed.
        if !s.app.config.pin_position
            && let Some(index) = panel::hit_row(m, &list_view(s), x, y)
        {
            s.app.selected = Some(index);
        }
        s.app.query_editing = false;
    });

    drop(painter);
    if !hdc.is_invalid() {
        unsafe {
            let _ = ReleaseDC(Some(hwnd), hdc);
        }
    }

    if redraw {
        actions.push(Action::Redraw);
    }
    let _ = hwnd;
}

fn on_left_up(hwnd: HWND, lp: LPARAM, actions: &mut Vec<Action>) {
    let x = (lp.0 & 0xFFFF) as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
    let m = metrics_for(hwnd);

    // End a drag on the sign-in form: a press that never moved leaves a
    // zero-width anchor behind, which has to go.
    let ended = State::with(|s| {
        if !s.login_drag {
            return false;
        }
        s.login_drag = false;
        if let Some(form) = s.app.login.as_mut() {
            form.collapse_selection();
        }
        true
    });
    if ended == Some(true) {
        actions.push(Action::Redraw);
    }

    // Only act if the pointer is still over the card it went down on, so
    // dragging off cancels the action; pinned mode is display-only. Only a card
    // that takes a click can get here — `hit_test` leaves every other one as
    // the window's drag handle.
    let click = State::with(|s| {
        if s.app.is_login() || s.app.config.pin_position {
            return None;
        }
        let view = list_view(s);
        let index = panel::hit_action_row(m, &view, x, y)?;
        let row = view.rows.get(index)?;
        // A yellow dot on a hidden upstream-model column is a one-click look
        // at the reply model. A row that also failed keeps its detail one
        // more click away, so revealing the column never stacks a popup on it.
        if view.peeks_upstream(row) && !s.peek_upstream {
            return Some(RowClick::Peek);
        }
        (row.is_error() && s.app.selected == Some(index)).then_some(RowClick::Detail(index))
    })
    .flatten();

    match click {
        Some(RowClick::Peek) => {
            let foreground = unsafe { GetForegroundWindow() };
            State::with(|s| {
                s.peek_upstream = true;
                s.peek_foreground = foreground;
            });
            actions.push(Action::Redraw);
        }
        Some(RowClick::Detail(index)) => {
            actions.push(Action::ShowDetail(index, popup::click_point(hwnd, lp)));
        }
        None => {}
    }
}

/// What a released click on the list asked for.
enum RowClick {
    /// Show the hidden upstream-model column until the panel loses attention.
    Peek,
    /// Open the detail popup for this row.
    Detail(usize),
}

/// End a temporary look at the upstream-model column unless the press landed
/// on a row whose yellow dot keeps it open.
fn end_upstream_peek(s: &mut State, m: Metrics, x: f32, y: f32) -> bool {
    if !s.peek_upstream {
        return false;
    }
    let keeps = {
        let view = list_view(s);
        panel::hit_row(m, &view, x, y)
            .and_then(|index| view.rows.get(index))
            .is_some_and(|row| view.peeks_upstream(row))
    };
    if keeps {
        return false;
    }
    s.peek_upstream = false;
    true
}

fn list_view(s: &State) -> ListView<'_> {
    ListView {
        rows: &s.app.rows,
        now: now_unix(),
        scroll: s.app.scroll,
        hover: s.app.hover,
        selected: s.app.selected,
        status_text: None,
        accounts: &s.app.accounts,
        settings_alert: s.app.any_issue(),
        pinned: s.app.config.pin_position,
        filter: s.app.filter,
        hidden_fields: &s.app.config.hidden_fields,
        peek_upstream: s.peek_upstream,
        field_order: s.app.config.ordered_fields(),
        name_color_theme: s.app.config.name_color_theme,
        query: s.app.query.as_deref(),
        query_draft: &s.app.query_draft,
        query_editing: s.app.query_editing,
        query_caret: s.app.query_caret,
    }
}

/// Hand the worker the current set of accounts and credentials.
fn send_targets(s: &mut State) {
    s.targets_revision = s.targets_revision.wrapping_add(1);
    let targets = worker::targets_from(&s.app.config, &s.app.stored);
    s.worker.send(Command::SetTargets(targets));
    if let Some(open) = s.detail.as_mut() {
        open.session.detail =
            model::ExecutionDetail::unavailable("连接或凭据已更新，请重新打开详情");
        rebuild_doc(open, &s.app.config);
    }
}

fn on_wheel(hwnd: HWND, wp: WPARAM, actions: &mut Vec<Action>) {
    let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as f32 / 120.0;
    let m = metrics_for(hwnd);
    State::with(|s| {
        if s.app.is_login() {
            return;
        }
        let step = m.pitch();
        let max = m.max_scroll(s.app.rows.len());
        s.app.scroll = (s.app.scroll - delta * step).clamp(0.0, max);
    });
    actions.push(Action::Redraw);
}

fn on_key(hwnd: HWND, msg: u32, wp: WPARAM, actions: &mut Vec<Action>) {
    // WM_CHAR carries text; WM_KEYDOWN carries the virtual key.
    if msg == WM_CHAR {
        let Some(ch) = char::from_u32(wp.0 as u32) else {
            return;
        };
        if matches!(ch, '\r' | '\t' | '\u{8}' | '\u{1b}') {
            return;
        }
        // Ctrl+V and friends also produce WM_CHAR; the KEYDOWN handler already
        // acted on them, so typing them again would duplicate the paste.
        if ctrl_down() {
            return;
        }
        let changed = State::with(|s| {
            if s.app.query_editing {
                type_query_char(&mut s.app, ch)
            } else if let Some(form) = s.app.login.as_mut() {
                form.insert(ch);
                true
            } else {
                false
            }
        });
        if changed == Some(true) {
            actions.push(Action::Redraw);
        }
        return;
    }

    let vk = wp.0 as u16;

    // Clipboard and selection shortcuts. Handled here because this window
    // draws its own controls: there is no edit control to implement them.
    if ctrl_down() && State::with(|s| s.app.is_login()).unwrap_or(false) {
        // A plain 'v' arrives as WM_CHAR too, so swallow that one; see below.
        match vk {
            v if v == VK_V.0 => {
                actions.push(Action::Paste);
                return;
            }
            v if v == VK_A.0 => {
                State::with(|s| {
                    if let Some(form) = s.app.login.as_mut() {
                        form.select_all();
                    }
                });
                actions.push(Action::Redraw);
                return;
            }
            v if v == VK_C.0 => {
                actions.push(Action::CopySelection);
                return;
            }
            v if v == VK_X.0 => {
                actions.push(Action::CutSelection);
                return;
            }
            _ => {}
        }
    }

    // Arrow keys move the caret; with Shift they drag the selection anchor,
    // which is what makes the fields behave like edit controls.
    let extend = shift_down();

    let mut quit = false;
    let mut submit = false;
    let mut lookup = false;
    let handled = State::with(|s| {
        if s.app.query_editing {
            match vk {
                v if v == VK_BACK.0 => {
                    s.app.query_draft.pop();
                    s.app.query_caret = true;
                }
                v if v == VK_RETURN.0 => lookup = true,
                v if v == VK_ESCAPE.0 => {
                    s.app.query_draft.clear();
                    s.app.query_editing = false;
                    lookup = true;
                }
                _ => return false,
            }
            return true;
        }
        if s.app.is_login() {
            let Some(form) = s.app.login.as_mut() else {
                return false;
            };
            match vk {
                v if v == VK_BACK.0 => form.backspace(),
                v if v == VK_DELETE.0 => form.delete_forward(),
                v if v == VK_LEFT.0 => form.move_caret(-1, extend),
                v if v == VK_RIGHT.0 => form.move_caret(1, extend),
                v if v == VK_HOME.0 => form.caret_to_edge(false, extend),
                v if v == VK_END.0 => form.caret_to_edge(true, extend),
                v if v == VK_TAB.0 => form.focus_next(false),
                v if v == VK_RETURN.0 => submit = true,
                v if v == VK_ESCAPE.0 => quit = true,
                _ => return false,
            }
            return true;
        }
        if vk == VK_ESCAPE.0 {
            quit = true;
            return true;
        }
        false
    });

    if quit {
        if State::with(|s| s.settings_login.is_some()).unwrap_or(false) {
            actions.push(Action::ReturnToSettings);
        } else {
            actions.push(Action::Quit);
        }
        return;
    }
    if lookup {
        // Escape clears the box, which also drops the filter.
        if State::with(|s| !s.app.query_editing).unwrap_or(false) {
            sync_activation(actions);
        }
        submit_query(hwnd);
    } else if submit {
        actions.push(Action::SaveConnection);
    } else if handled == Some(true) {
        actions.push(Action::Redraw);
    }
    let _ = hwnd;
}

/// Save the connection the form describes. A gateway key is optional: a
/// loopback gateway answers without one, so the form's only requirement is a
/// usable endpoint.
fn save_connection(hwnd: HWND) {
    let prepared = State::with(|s| {
        let form = s.app.login.as_mut()?;
        if form.busy {
            return None;
        }
        if let Err(message) = form.validate() {
            form.error = Some(message);
            return None;
        }
        form.busy = true;
        form.error = None;
        let id = match form.editing.clone() {
            Some(id) => id,
            None => s.app.config.fresh_account_id(),
        };
        let account = Account {
            id: id.clone(),
            name: form.resolved_name(),
            endpoint: form.trimmed_endpoint(),
        };
        let key = form.trimmed_key();
        s.app.config.upsert_account(account);
        s.app.accounts = s.app.config.accounts.clone();
        let mut stored = s.app.stored.clone();
        stored.set_key(&id, &key);
        s.app.stored = stored;
        s.app.config.store(&s.app.stored);
        s.app.save();
        send_targets(s);
        s.app.view = View::List;
        s.app.login = None;
        s.app.status = Some(("连接已保存".into(), false));
        // A fresh save should look at the new gateway right away rather than
        // wait out the current poll interval.
        s.worker.send(Command::RefreshNow);
        Some(())
    })
    .flatten();

    if prepared.is_none() {
        invalidate(hwnd);
        return;
    }

    let done = State::with(|s| s.settings_login.is_some() && !s.app.is_login()).unwrap_or(false);
    if done {
        settings_window::finish_login(hwnd, false);
    }
    let mut actions = Vec::new();
    sync_activation(&mut actions);
    if State::with(|s| !s.app.is_login() && s.settings_login.is_none()).unwrap_or(false) {
        actions.push(Action::FitLogin(false));
    }
    run_actions(hwnd, actions);
    invalidate(hwnd);
}

fn on_command(wp: WPARAM, actions: &mut Vec<Action>) {
    let id = wp.0 & 0xFFFF;
    if !is_menu_command(id) {
        return;
    }
    let level = menu_window_level(id);
    State::with(|s| {
        if let Some(level) = level {
            s.app.config.set_window_level(level);
            actions.push(Action::SetWindowLevel(level));
            return;
        }
        match id {
            MENU_REFRESH => s.worker.send(Command::RefreshNow),
            MENU_PIN_POSITION => {
                s.app.config.pin_position = !s.app.config.pin_position;
            }
            MENU_SETTINGS => actions.push(Action::ShowSettings(popup::cursor())),
            MENU_QUIT => actions.push(Action::Quit),
            MENU_ROWS_5 => actions.push(Action::ResizeToRows(5)),
            MENU_ROWS_10 => actions.push(Action::ResizeToRows(10)),
            MENU_ROWS_15 => actions.push(Action::ResizeToRows(15)),
            MENU_ROWS_20 => actions.push(Action::ResizeToRows(20)),
            MENU_ROWS_30 => actions.push(Action::ResizeToRows(30)),
            _ if (MENU_FONT_BASE..=MENU_FONT_MAX).contains(&id) => {
                actions.push(Action::SetFontSize((10 + (id - MENU_FONT_BASE)) as f32));
            }
            _ => {}
        }
    });
    // Settings changed by a menu command are persisted after the borrow ends.
    if level.is_some() || id == MENU_PIN_POSITION {
        actions.push(Action::Save);
    }
    actions.push(Action::Redraw);
}

fn menu_window_level(id: usize) -> Option<WindowLevel> {
    match id {
        MENU_NORMAL => Some(WindowLevel::Normal),
        MENU_TOPMOST => Some(WindowLevel::Topmost),
        MENU_BOTTOMMOST => Some(WindowLevel::Bottommost),
        _ => None,
    }
}

fn is_menu_command(id: usize) -> bool {
    menu_window_level(id).is_some()
        || matches!(
            id,
            MENU_REFRESH
                | MENU_SETTINGS
                | MENU_QUIT
                | MENU_PIN_POSITION
                | MENU_ROWS_5
                | MENU_ROWS_10
                | MENU_ROWS_15
                | MENU_ROWS_20
                | MENU_ROWS_30
        )
        || (MENU_FONT_BASE..=MENU_FONT_MAX).contains(&id)
}

fn show_menu(hwnd: HWND) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let mut cursor = POINT::default();
        let _ = GetCursorPos(&mut cursor);

        let label =
            |text: &str| -> Vec<u16> { text.encode_utf16().chain(std::iter::once(0)).collect() };

        let add = |text: &str, id: usize, checked: bool, enabled: bool| {
            let mut wide = label(text);
            let mut flags = MF_STRING;
            if checked {
                flags |= MF_CHECKED;
            }
            if !enabled {
                flags |= MF_GRAYED;
            }
            let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_mut_ptr()));
        };

        let (pinned, level) =
            State::with(|s| (s.app.config.pin_position, s.app.config.window_level()))
                .unwrap_or((false, WindowLevel::Normal));
        add("设置…", MENU_SETTINGS, false, true);
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        // Row count submenu.
        let current_rows = State::with(|s| s.app.config.row_limit as usize).unwrap_or(12);
        if let Ok(rows_menu) = CreatePopupMenu() {
            let items: &[(&str, usize, usize)] = &[
                ("5 条", MENU_ROWS_5, 5),
                ("10 条", MENU_ROWS_10, 10),
                ("15 条", MENU_ROWS_15, 15),
                ("20 条", MENU_ROWS_20, 20),
                ("30 条", MENU_ROWS_30, 30),
            ];
            for &(text, mid, count) in items {
                let mut wide = text
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect::<Vec<u16>>();
                let mut flags = MF_STRING;
                if current_rows == count {
                    flags |= MF_CHECKED;
                }
                let _ = AppendMenuW(rows_menu, flags, mid, PCWSTR(wide.as_mut_ptr()));
            }
            let mut sub_label = "显示数量"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect::<Vec<u16>>();
            let _ = AppendMenuW(
                menu,
                MF_STRING | MF_POPUP,
                rows_menu.0 as usize,
                PCWSTR(sub_label.as_mut_ptr()),
            );
        }
        // Font-size submenu: body font in px at the 96-DPI baseline, 10–24.
        let current_font = State::with(|s| s.app.config.font_size).unwrap_or(12.5);
        if let Ok(font_menu) = CreatePopupMenu() {
            for size in 10..=24 {
                let text = size.to_string();
                let mut wide = text
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect::<Vec<u16>>();
                let mid = MENU_FONT_BASE + (size - 10) as usize;
                let mut flags = MF_STRING;
                // Only an exact integer match is checked, so the authored
                // 12.5 default shows no tick until the user picks a size.
                if (current_font - size as f32).abs() < 0.01 {
                    flags |= MF_CHECKED;
                }
                let _ = AppendMenuW(font_menu, flags, mid, PCWSTR(wide.as_mut_ptr()));
            }
            let mut sub_label = "字号"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect::<Vec<u16>>();
            let _ = AppendMenuW(
                menu,
                MF_STRING | MF_POPUP,
                font_menu.0 as usize,
                PCWSTR(sub_label.as_mut_ptr()),
            );
        }
        add("刷新", MENU_REFRESH, false, true);

        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add("固定窗口位置", MENU_PIN_POSITION, pinned, true);
        // Z-order mode submenu: normal, topmost and bottommost are one choice.
        if let Ok(level_menu) = CreatePopupMenu() {
            let add_level = |text: &str, id: usize| {
                let mut wide = text
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect::<Vec<u16>>();
                let mut flags = MF_STRING;
                if menu_window_level(id) == Some(level) {
                    flags |= MF_CHECKED;
                }
                let _ = AppendMenuW(level_menu, flags, id, PCWSTR(wide.as_mut_ptr()));
            };
            add_level("普通窗口", MENU_NORMAL);
            add_level("置顶", MENU_TOPMOST);
            add_level("置底", MENU_BOTTOMMOST);
            let mut sub_label = "窗口层级"
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect::<Vec<u16>>();
            let _ = AppendMenuW(
                menu,
                MF_STRING | MF_POPUP,
                level_menu.0 as usize,
                PCWSTR(sub_label.as_mut_ptr()),
            );
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add("退出", MENU_QUIT, false, true);

        let command = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            cursor.x,
            cursor.y,
            Some(0),
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);

        if command.0 != 0 {
            let _ = SetForegroundWindow(hwnd);
            let _ = PostMessageW(
                Some(hwnd),
                WM_COMMAND,
                WPARAM(command.0 as usize),
                LPARAM(0),
            );
        }
    }
}

/// Open the header filter dropdown. Status filters toggle, so the menu reopens
/// after each pick until the user clicks elsewhere or chooses 全部; that keeps
/// the old multi-select behaviour without spending header space on chips.
fn show_filter_menu(hwnd: HWND, at: POINT) {
    let scale = metrics_for(hwnd).scale;
    // Drop the menu below the button instead of over it.
    let at = POINT {
        x: at.x,
        y: at.y + (22.0 * scale) as i32,
    };
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        loop {
            let Ok(menu) = CreatePopupMenu() else { return };
            let mask = State::with(|s| s.app.filter).unwrap_or(model::FILTER_NONE);
            for (i, filter) in panel::FILTERS.into_iter().enumerate() {
                let checked = if filter == model::Filter::All {
                    mask == model::FILTER_NONE
                } else {
                    mask & filter.mask() != 0
                };
                let mut wide = filter
                    .label()
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect::<Vec<u16>>();
                let mut flags = MF_STRING;
                if checked {
                    flags |= MF_CHECKED;
                }
                let _ = AppendMenuW(menu, flags, MENU_FILTER_BASE + i, PCWSTR(wide.as_mut_ptr()));
            }
            let command = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_LEFTALIGN | TPM_TOPALIGN | TPM_NONOTIFY,
                at.x,
                at.y,
                Some(0),
                hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            let id = command.0 as usize;
            if id == 0 {
                return;
            }
            let Some(filter) = panel::FILTERS
                .get(id.wrapping_sub(MENU_FILTER_BASE))
                .copied()
            else {
                return;
            };
            let changed = State::with(|s| {
                let changed = s.app.click_filter(filter);
                if changed {
                    s.app.scroll = 0.0;
                }
                changed
            })
            .unwrap_or(false);
            if changed {
                invalidate(hwnd);
            }
            // 全部 clears the mask, so the pick is complete; status toggles
            // reopen the menu so several can be combined.
            if filter == model::Filter::All {
                return;
            }
        }
    }
}

// --- error-detail popup ------------------------------------------------------

/// Metrics for the popup's client area. The scale is the panel's rather than
/// the popup's own monitor: the popup draws with the panel's fonts, so a
/// different scale would size the boxes for text that is not being drawn.
fn detail_metrics(hwnd: HWND) -> detail::Popup {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    let scale = detail_scale(hwnd);
    detail::Popup::new(
        (rc.right - rc.left) as f32,
        (rc.bottom - rc.top) as f32,
        scale,
    )
}

/// The scale the popup is drawn with: the panel's, not its own monitor's, so
/// the boxes always match the fonts they hold. Minimum and maximum sizes must
/// use the same source or the limits disagree with the layout.
fn detail_scale(hwnd: HWND) -> f32 {
    State::with(|s| s.scale).unwrap_or_else(|| window_scale(hwnd))
}

/// Open at the clicked card, keeping the whole popup inside that monitor.
fn detail_geometry(point: POINT, scale: f32) -> WindowState {
    let width = ui::layout::device_px(detail::POPUP_W as i32, scale);
    let height = ui::layout::device_px(detail::POPUP_H as i32, scale);
    popup::at_point(point, width, height)
}

/// Measure the document with the panel's fonts without painting anything, so a
/// freshly opened popup can be sized before it is shown. The width is measured
/// first because the height depends on how the log wraps at that width.
fn detail_wanted_size(hwnd: HWND) -> Option<(i32, i32)> {
    let popup = detail_metrics(hwnd);
    let work = work_area_for(hwnd);
    let work_h = work.3 - work.1;
    let hdc = unsafe { GetDC(Some(hwnd)) };
    if hdc.is_invalid() {
        return None;
    }
    let size = Painter::new(hdc).and_then(|painter| {
        State::with(|s| {
            let open = s.detail.as_ref()?;
            let measure = |text: &str| painter.dual_measure(&s.fonts.small, text);
            let width = detail::desired_width(&popup, &open.doc, measure);
            let sized = detail::Popup::new(width, popup.height, popup.scale);
            let height = detail::desired_height(&sized, &open.doc, work_h, measure, |text, w| {
                painter.wrap(&s.fonts.small, text, w)
            });
            Some((width.ceil() as i32, height.ceil() as i32))
        })
        .flatten()
    });
    unsafe {
        let _ = ReleaseDC(Some(hwnd), hdc);
    }
    size
}

/// Resize the popup to the client size its document asked for. The top edge
/// stays put so the popup grows downward; when that would cross the work
/// area's bottom it slides up instead. `height` is `None` while the user's
/// dragged height is to be kept.
fn fit_detail_size(hwnd: HWND, client_w: i32, client_h: Option<i32>) {
    let scale = detail_scale(hwnd);
    let mut wr = RECT::default();
    let mut cr = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut wr);
        let _ = GetClientRect(hwnd, &mut cr);
    }
    let frame_w = (wr.right - wr.left) - (cr.right - cr.left);
    let frame_h = (wr.bottom - wr.top) - (cr.bottom - cr.top);
    let current_w = wr.right - wr.left;
    let current_h = wr.bottom - wr.top;
    let work = work_area_for(hwnd);
    let floor = detail::min_height(scale).ceil() as i32;
    let ceiling = (detail::max_height(scale, work.3 - work.1) as i32).max(floor);
    let min_w = ui::layout::device_px(detail::MIN_W as i32, scale);
    let max_w = (detail::MAX_W as i32).max(min_w);
    let wanted_w = (client_w + frame_w).clamp(min_w, max_w);
    let wanted_h = match client_h {
        Some(h) => (h + frame_h).clamp(floor, ceiling),
        None => current_h,
    };
    let width = wanted_w.min((work.2 - work.0).max(1));
    let height = wanted_h.min((work.3 - work.1).max(1));
    if (width - current_w).abs() < 2 && (height - current_h).abs() < 2 {
        return;
    }
    let x = wr.left.clamp(work.0, (work.2 - width).max(work.0));
    let y = if wr.top + height > work.3 {
        (work.3 - height).max(work.1)
    } else {
        wr.top
    };
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            x,
            y,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Create the popup window. It is owned by the panel, so it always stays above
/// it and goes away with it.
fn create_detail_window(panel: HWND, geom: WindowState) -> Option<HWND> {
    let instance = unsafe { GetModuleHandleW(None) }.ok()?;
    let class: Vec<u16> = DETAIL_CLASS
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let title: Vec<u16> = "请求详情"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut ex_style = WS_EX_TOOLWINDOW;
    if State::with(|s| s.app.config.window_level() == WindowLevel::Topmost).unwrap_or(false) {
        ex_style |= WS_EX_TOPMOST;
    }
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            PCWSTR(class.as_ptr()),
            PCWSTR(title.as_ptr()),
            WS_POPUP,
            geom.x,
            geom.y,
            geom.width,
            geom.height,
            Some(panel),
            None,
            Some(instance.into()),
            None,
        )
    }
    .ok()?;
    apply_window_chrome(hwnd);
    Some(hwnd)
}

/// Action-owned window operations run only after releasing the State borrow.
/// The UI builds a summary now and queues one detail fetch, not one per paint.
fn open_detail(panel: HWND, index: usize, point: POINT) {
    let prepared = State::with(|s| {
        let identity = s.app.rows.get(index)?.detail_identity();
        let raw = s
            .app
            .raw_rows()
            .iter()
            .find(|r| r.detail_identity() == identity)?
            .clone();
        Some((s.detail.as_ref().map(|p| p.hwnd), raw, s.scale))
    })
    .flatten();
    let Some((existing, raw, scale)) = prepared else {
        return;
    };
    let hwnd = match existing {
        Some(hwnd) => hwnd,
        None => match create_detail_window(panel, detail_geometry(point, scale)) {
            Some(hwnd) => hwnd,
            None => return,
        },
    };
    State::with(|s| {
        let identity = raw.detail_identity();
        let endpoint = s
            .app
            .config
            .account(&raw.account_id)
            .map(|a| a.endpoint.clone())
            .unwrap_or_default();
        let same = s.detail.as_ref().is_some_and(|p| {
            p.session.ticket.identity == identity
                && p.session.ticket.revision == s.targets_revision
                && p.session.ticket.endpoint == endpoint
        });
        if same {
            let open = s.detail.as_mut().unwrap();
            open.session.raw_row = raw;
            rebuild_doc(open, &s.app.config);
        } else {
            s.detail_nonce = s.detail_nonce.wrapping_add(1);
            let ticket = model::DetailTicket {
                nonce: s.detail_nonce,
                revision: s.targets_revision,
                endpoint,
                identity,
            };
            let session = model::DetailSession::new(raw.clone(), ticket.clone());
            let doc = detail::Doc::with_detail(&raw, &session.detail, &s.app.config);
            s.detail = Some(DetailPopup {
                hwnd,
                session,
                doc,
                scroll: 0.0,
                content_h: 0.0,
                height_fit: true,
                hover: None,
            });
            s.worker.send(Command::FetchDetail {
                ticket: Box::new(ticket),
                row: Box::new(raw),
            });
        }
    });
    // Measure before showing or moving: the first frame should already have the
    // size the document asks for, not open at the default and snap in. The
    // height is only applied while it still follows the document, so clicking
    // the same row again does not undo a height the user dragged.
    let follows = State::with(|s| s.detail.as_ref().is_some_and(|p| p.height_fit)).unwrap_or(false);
    if let Some((width, height)) = detail_wanted_size(hwnd) {
        fit_detail_size(hwnd, width, follows.then_some(height));
    }
    place_detail_at(hwnd, point);
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
    invalidate(hwnd);
}

fn place_detail_at(hwnd: HWND, point: POINT) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rc);
    }
    let placed = popup::at_point(point, rc.right - rc.left, rc.bottom - rc.top);
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            placed.x,
            placed.y,
            placed.width,
            placed.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Put the whole detail document on the clipboard.
fn copy_detail_text() {
    let text = State::with(|s| s.detail.as_ref().map(|p| detail::plain_text(&p.doc))).flatten();
    if let Some(text) = text {
        set_clipboard_text(&text);
    }
}

unsafe extern "system" fn detail_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let mut actions: Vec<Action> = Vec::new();

    match msg {
        WM_ACTIVATE => {
            if wp.0 as u32 & 0xFFFF == WA_INACTIVE {
                popup::dismiss_later(hwnd);
            }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        popup::WM_DISMISS => popup::dismiss_if_inactive(hwnd),
        WM_PAINT => {
            if let Some((width, height)) = paint_detail(hwnd) {
                actions.push(Action::FitDetailSize { width, height });
            }
        }
        WM_ERASEBKGND => {}
        WM_NCHITTEST => {
            let mut rc = RECT::default();
            unsafe {
                let _ = GetWindowRect(hwnd, &mut rc);
            }
            let x = (lp.0 & 0xFFFF) as i16 as f32 - rc.left as f32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32 - rc.top as f32;
            let popup = detail_metrics(hwnd);
            if detail::hit_button(&popup, x, y).is_some() {
                return LRESULT(HTCLIENT as isize);
            }
            let m = Metrics::new(popup.width, popup.height, popup.scale);
            if let Some(edge) = edge_at(m, x, y) {
                return LRESULT(edge.hit_test() as isize);
            }
            // Everything else is the window's drag handle.
            return LRESULT(HTCAPTION as isize);
        }
        WM_SETCURSOR => {
            let mut cursor = POINT::default();
            let mut rc = RECT::default();
            unsafe {
                let _ = GetCursorPos(&mut cursor);
                let _ = GetWindowRect(hwnd, &mut rc);
            }
            let popup = detail_metrics(hwnd);
            let x = (cursor.x - rc.left) as f32;
            let y = (cursor.y - rc.top) as f32;
            let m = Metrics::new(popup.width, popup.height, popup.scale);
            let shape = match edge_at(m, x, y) {
                Some(edge) => edge.cursor_id(),
                None if detail::hit_button(&popup, x, y).is_some() => IDC_HAND,
                None => IDC_ARROW,
            };
            if let Ok(handle) = unsafe { LoadCursorW(None, shape) } {
                unsafe {
                    SetCursor(Some(handle));
                }
                return LRESULT(1);
            }
        }
        WM_MOUSEMOVE => detail_mouse_move(hwnd, lp, &mut actions),
        WM_MOUSELEAVE => {
            let changed =
                State::with(|s| s.detail.as_mut().is_some_and(|p| p.hover.take().is_some()));
            if changed == Some(true) {
                actions.push(Action::Redraw);
            }
        }
        WM_LBUTTONUP => {
            let x = (lp.0 & 0xFFFF) as i16 as f32;
            let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
            let popup = detail_metrics(hwnd);
            match detail::hit_button(&popup, x, y) {
                Some(Button::Close) => actions.push(Action::CloseWindow),
                Some(Button::Copy) => actions.push(Action::CopyDetail),
                None => {}
            }
        }
        WM_MOUSEWHEEL => detail_wheel(hwnd, wp, &mut actions),
        WM_KEYDOWN => detail_key(hwnd, wp, &mut actions),
        WM_GETMINMAXINFO => {
            // Same scale the layout uses, so the limits match what is drawn.
            let scale = detail_scale(hwnd);
            let work = work_area_for(hwnd);
            let min_h = detail::min_height(scale).ceil() as i32;
            let min_w = ui::layout::device_px(detail::MIN_W as i32, scale);
            let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
            info.ptMinTrackSize = POINT { x: min_w, y: min_h };
            info.ptMaxTrackSize = POINT {
                x: (detail::MAX_W as i32)
                    .max(min_w)
                    .min((work.2 - work.0).max(1)),
                y: (detail::max_height(scale, work.3 - work.1) as i32).max(min_h),
            };
            return LRESULT(0);
        }
        WM_SIZING => {
            if lp.0 != 0 {
                // A hand drag takes the height over: later content updates and
                // repaints must not snap it back.
                State::with(|s| {
                    if let Some(open) = s.detail.as_mut() {
                        open.height_fit = false;
                    }
                });
                let rect = unsafe { &mut *(lp.0 as *mut RECT) };
                let proposed = *rect;
                let placed = clamp_window_rect(proposed, work_area_of_rect(&proposed), hwnd);
                *rect = RECT {
                    left: placed.x,
                    top: placed.y,
                    right: placed.x + placed.width,
                    bottom: placed.y + placed.height,
                };
            }
        }
        WM_MOVING => {
            if lp.0 != 0 {
                let mut cursor = POINT::default();
                unsafe {
                    let _ = GetCursorPos(&mut cursor);
                }
                let rect = unsafe { &mut *(lp.0 as *mut RECT) };
                let placed = clamp_window_rect(*rect, work_area_at(cursor.x, cursor.y), hwnd);
                *rect = RECT {
                    left: placed.x,
                    top: placed.y,
                    right: placed.x + placed.width,
                    bottom: placed.y + placed.height,
                };
            }
        }
        WM_WINDOWPOSCHANGING => {
            let window_pos = lp.0 as *mut WINDOWPOS;
            if !window_pos.is_null() {
                unsafe {
                    constrain_to_work_area(hwnd, &mut *window_pos);
                }
            }
        }
        WM_SIZE => actions.push(Action::Redraw),
        WM_DPICHANGED => {
            // The popup keeps the panel's scale, but it still has to take the
            // rectangle Windows suggests for the monitor it landed on.
            if lp.0 != 0 {
                let suggested = unsafe { &*(lp.0 as *const RECT) };
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        suggested.left,
                        suggested.top,
                        suggested.right - suggested.left,
                        suggested.bottom - suggested.top,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
            }
            actions.push(Action::Redraw);
        }
        WM_DISPLAYCHANGE => {
            fit_window_to_work_area(hwnd);
            actions.push(Action::Redraw);
        }
        WM_CLOSE => actions.push(Action::CloseWindow),
        WM_DESTROY => {
            State::with(|s| {
                if s.detail.as_ref().is_some_and(|p| p.hwnd == hwnd) {
                    s.detail = None;
                    s.worker.send(Command::CancelDetail);
                }
            });
        }
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }

    run_actions(hwnd, actions);
    LRESULT(0)
}

fn detail_mouse_move(hwnd: HWND, lp: LPARAM, actions: &mut Vec<Action>) {
    let x = (lp.0 & 0xFFFF) as i16 as f32;
    let y = ((lp.0 >> 16) & 0xFFFF) as i16 as f32;
    let popup = detail_metrics(hwnd);
    let hover = detail::hit_button(&popup, x, y);

    let changed = State::with(|s| {
        let Some(open) = s.detail.as_mut() else {
            return false;
        };
        if open.hover == hover {
            return false;
        }
        open.hover = hover;
        true
    });
    unsafe {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        let _ = TrackMouseEvent(&mut tme);
    }
    if changed == Some(true) {
        actions.push(Action::Redraw);
    }
}

fn detail_wheel(hwnd: HWND, wp: WPARAM, actions: &mut Vec<Action>) {
    let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as f32 / 120.0;
    let m = detail_metrics(hwnd);
    let step = m.row_h() * 3.0;
    let view_h = m.content_view_h();

    let changed = State::with(|s| {
        let Some(open) = s.detail.as_mut() else {
            return false;
        };
        let max = (open.content_h - view_h).max(0.0);
        let next = (open.scroll - delta * step).clamp(0.0, max);
        if (next - open.scroll).abs() < 0.01 {
            return false;
        }
        open.scroll = next;
        true
    });
    if changed == Some(true) {
        actions.push(Action::Redraw);
    }
}

fn detail_key(hwnd: HWND, wp: WPARAM, actions: &mut Vec<Action>) {
    let vk = wp.0 as u16;
    if ctrl_down() && vk == VK_C.0 {
        actions.push(Action::CopyDetail);
        return;
    }
    if vk == VK_ESCAPE.0 {
        actions.push(Action::CloseWindow);
        return;
    }

    let m = detail_metrics(hwnd);
    let row = m.row_h();
    let page = (m.content_view_h() - row).max(row);
    let delta = match vk {
        v if v == VK_DOWN.0 => row,
        v if v == VK_UP.0 => -row,
        v if v == VK_NEXT.0 => page,
        v if v == VK_PRIOR.0 => -page,
        v if v == VK_HOME.0 => f32::MIN,
        v if v == VK_END.0 => f32::MAX,
        _ => return,
    };
    let view_h = m.content_view_h();

    let changed = State::with(|s| {
        let Some(open) = s.detail.as_mut() else {
            return false;
        };
        let max = (open.content_h - view_h).max(0.0);
        let next = (open.scroll + delta).clamp(0.0, max);
        if (next - open.scroll).abs() < 0.01 {
            return false;
        }
        open.scroll = next;
        true
    });
    if changed == Some(true) {
        actions.push(Action::Redraw);
    }
}

/// Paint one popup frame. Returns the client size the document wants when that
/// differs from the one it has, so the caller can queue a resize. The height is
/// only included while it still follows the document.
fn paint_detail(hwnd: HWND) -> Option<(i32, Option<i32>)> {
    let popup = detail_metrics(hwnd);
    let view_h = popup.content_view_h();
    let frame;

    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);

        // Clamp with the height the previous frame measured, so a document that
        // just got shorter cannot paint past its end while this frame renders.
        State::with(|s| {
            if let Some(open) = s.detail.as_mut() {
                open.scroll = open.scroll.clamp(0.0, (open.content_h - view_h).max(0.0));
            }
        });

        frame = with_double_buffer(hdc, rc, |painter| {
            State::with(|s| {
                let Some(open) = s.detail.as_ref() else {
                    return detail::Frame::default();
                };
                let view = detail::View {
                    doc: &open.doc,
                    scroll: open.scroll,
                    hover: open.hover,
                };
                detail::draw(&painter, &s.fonts, &popup, &view)
            })
            .unwrap_or_default()
        })
        .unwrap_or_default();

        let _ = EndPaint(hwnd, &ps);
    }

    State::with(|s| {
        if let Some(open) = s.detail.as_mut() {
            open.content_h = frame.height;
        }
    });

    // The width is fitted on every frame; the height only until the real
    // content lands or the user drags an edge. While the width is still
    // changing the height has to wait: wrapping — and so the content height —
    // depends on it.
    let width_wants = (frame.width - popup.width).abs() > 1.0;
    let work = work_area_for(hwnd);
    let height = if width_wants {
        None
    } else {
        State::with(|s| {
            let open = s.detail.as_mut()?;
            if !open.height_fit
                || matches!(&open.session.detail.source, model::DetailSource::Loading)
            {
                return None;
            }
            // The document has landed: size to it once, then hold that height.
            open.height_fit = false;
            Some(detail::height_for_content(
                frame.height,
                popup.scale,
                work.3 - work.1,
            ))
        })
        .flatten()
    };
    if !width_wants && height.is_none() {
        return None;
    }
    Some((frame.width.ceil() as i32, height.map(|h| h.ceil() as i32)))
}
