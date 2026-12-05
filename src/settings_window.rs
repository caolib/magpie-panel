//! Modeless settings window. Win32 effects always run after releasing panel state.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, DeleteObject, EndPaint, HDC, HGDIOBJ, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetFocus, SetFocus, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_DOWN, VK_END, VK_ESCAPE,
    VK_F, VK_HOME, VK_NEXT, VK_PRIOR, VK_RETURN, VK_SPACE, VK_TAB, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{PCWSTR, PWSTR, w};

use crate::app::{LoginTarget, View};
use crate::config::{AliasKind, OPACITY_MAX, OPACITY_MIN, WindowLevel, WindowState};
use crate::theme::Fonts;
use crate::ui::font_search::{self, SearchBox};
use crate::ui::layout::Rect;
use crate::ui::login::LoginForm;
use crate::ui::settings::{self, Action, Layout};
use crate::worker::Command;
use crate::{Action as PanelAction, State as PanelState, invalidate};

pub struct Popup {
    pub hwnd: HWND,
    owner: HWND,
    fonts: Fonts,
    scale: f32,
    /// Outer size in logical units (96-DPI points). The window is always resized
    /// from this, never by a ratio on its current rectangle: a resize issued
    /// inside the interactive move loop can be reverted by the loop, and
    /// scaling whatever size survived shrinks the window a little on each
    /// crossing.
    logical: (f32, f32),
    /// Set while the user drags a sizing border, so the size they chose is kept
    /// instead of being overwritten by the logical size.
    resizing: bool,
    ui: settings::State,
    anchor: POINT,
    search: Option<SearchBox>,
    /// Panel opacity in percent, typed into a native edit box on the appearance tab.
    opacity: Option<SearchBox>,
    /// Model-alias form: the prefix to match and its short form.
    alias_from: Option<SearchBox>,
    alias_to: Option<SearchBox>,
    /// Model-alias form: the icon file and the colour behind it.
    alias_logo: Option<SearchBox>,
    alias_bg: Option<SearchBox>,
}

/// Horizontal gap between a native edit control and the rounded frame the
/// parent paints around it, in logical pixels.
const EDIT_INSET: f32 = 4.0;
/// Height of a one-line edit control, in logical pixels.
const EDIT_LINE_H: f32 = 18.0;

/// Restore the panel after editing an account, including a previously open form.
pub struct LoginReturn {
    pub geometry: WindowState,
    view: View,
    form: Option<LoginForm>,
    anchor: POINT,
}

/// The settings window follows the Windows per-monitor DPI, not the panel's
/// physical density. Both screens can sit at the same DPI setting while their
/// pixels-per-inch differ wildly (a 189-ppi laptop next to a 92-ppi monitor), and
/// the physical-density rule made the dialog halve in size when dragged between
/// them. A plain dialog keeps its pixel size like every other Windows window.
fn scale_for(hwnd: HWND) -> f32 {
    crate::windows_dpi_scale(hwnd).clamp(0.5, 4.0)
}

pub fn open(owner: HWND, point: POINT) {
    let existing = PanelState::with(|s| s.settings.as_ref().map(|p| p.hwnd)).flatten();
    if let Some(hwnd) = existing {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetWindowRect(hwnd, &mut rc);
        }
        let placed = crate::popup::at_point(point, rc.right - rc.left, rc.bottom - rc.top);
        PanelState::with(|s| {
            if let Some(p) = s.settings.as_mut() {
                p.anchor = point;
            }
        });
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
        focus(hwnd);
        invalidate(hwnd);
        return;
    }
    let scale = scale_for(owner);
    let width = (settings::WIDTH * scale).round() as i32;
    let height = (settings::HEIGHT * scale).round() as i32;
    let placed = crate::popup::at_point(point, width, height);
    let hwnd = unsafe {
        let Ok(instance) = GetModuleHandleW(None) else {
            return;
        };
        let wc = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance.into(),
            lpszClassName: w!("MagpieSettingsWindow"),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(hwnd) = CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("MagpieSettingsWindow"),
            w!("magpie-panel · 设置"),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_CLIPCHILDREN,
            placed.x,
            placed.y,
            placed.width,
            placed.height,
            Some(owner),
            None,
            Some(instance.into()),
            None,
        ) else {
            return;
        };
        hwnd
    };
    let scale = scale_for(hwnd);
    let mut ui = settings::State {
        font_names: crate::font_catalog::installed(),
        ..Default::default()
    };
    ui.set_font_query(String::new());
    PanelState::with(|s| {
        s.settings = Some(Popup {
            hwnd,
            owner,
            scale,
            logical: (settings::WIDTH, settings::HEIGHT),
            resizing: false,
            fonts: Fonts::load(
                scale,
                &s.app.config.font_family,
                &s.app.config.cjk_font_family,
            ),
            ui,
            anchor: point,
            search: None,
            opacity: None,
            alias_from: None,
            alias_to: None,
            alias_logo: None,
            alias_bg: None,
        })
    });
    crate::apply_window_chrome(hwnd);
    // The window may have been created for the owner's monitor but landed on
    // another; size it for the monitor it actually shows on.
    apply_size(hwnd, settings::WIDTH * scale, settings::HEIGHT * scale);
    // The window's own WM_SIZE fires before `settings` is in place, so the
    // edit boxes would otherwise not appear until the first resize.
    sync_edit_boxes(hwnd);
    focus(hwnd);
}

fn focus(hwnd: HWND) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(hwnd));
    }
}

pub fn redraw() {
    if let Some(hwnd) = PanelState::with(|s| s.settings.as_ref().map(|p| p.hwnd)).flatten() {
        invalidate(hwnd);
    }
}

pub fn is_visible() -> bool {
    PanelState::with(|s| s.settings.as_ref().map(|p| p.hwnd))
        .flatten()
        .is_some_and(|hwnd| unsafe { IsWindowVisible(hwnd).as_bool() })
}

pub fn reload_fonts() {
    PanelState::with(|s| {
        if let Some(p) = s.settings.as_mut() {
            p.fonts = Fonts::load(
                p.scale,
                &s.app.config.font_family,
                &s.app.config.cjk_font_family,
            );
        }
    });
    redraw();
}

fn sync_edit_boxes(hwnd: HWND) {
    let Some(layout) = layout(hwnd) else {
        return;
    };
    let state = PanelState::with(|s| {
        let p = s.settings.as_ref()?;
        Some((
            p.ui.font_query.clone(),
            format!("{}", s.app.config.opacity),
            p.ui.scroll,
            p.ui.alias_kind,
        ))
    })
    .flatten();
    let Some((query, opacity_text, scroll, alias_kind)) = state else {
        return;
    };
    let search = layout.edit_box_rect(&Action::FontSearch, scroll);
    let opacity = layout.edit_box_rect(&Action::OpacityInput, scroll);
    let alias_from = layout.edit_box_rect(&Action::AliasFromInput, scroll);
    let alias_to = layout.edit_box_rect(&Action::AliasToInput, scroll);
    let alias_logo = layout.edit_box_rect(&Action::AliasLogoInput, scroll);
    let alias_bg = layout.edit_box_rect(&Action::AliasBgInput, scroll);
    sync_box(hwnd, search, &query, font_search::ID, search_slot);
    sync_box(
        hwnd,
        opacity,
        &opacity_text,
        font_search::OPACITY_ID,
        opacity_slot,
    );
    // Fresh alias boxes start empty; the text lives in the config, not here.
    sync_box(
        hwnd,
        alias_from,
        "",
        font_search::ALIAS_FROM_ID,
        alias_from_slot,
    );
    sync_box(hwnd, alias_to, "", font_search::ALIAS_TO_ID, alias_to_slot);
    sync_box(
        hwnd,
        alias_logo,
        "",
        font_search::ALIAS_LOGO_ID,
        alias_logo_slot,
    );
    sync_box(hwnd, alias_bg, "", font_search::ALIAS_BG_ID, alias_bg_slot);
    // Example values for the mapping form. They follow the active kind, so a
    // provider rule shows a provider-shaped example instead of a model one.
    let (from_cue, to_cue) = match alias_kind {
        AliasKind::Model => ("如 deepseek,ds", "如 ds"),
        AliasKind::Provider => ("如 Anthropic", "如 A社"),
        AliasKind::Agent => ("如 Claude Code", "如 CC"),
    };
    PanelState::with(|s| {
        let Some(p) = s.settings.as_ref() else {
            return;
        };
        if let Some(b) = &p.opacity {
            font_search::set_cue(b.hwnd, &format!("{OPACITY_MIN}–{OPACITY_MAX}"));
        }
        if let Some(b) = &p.alias_from {
            font_search::set_cue(b.hwnd, from_cue);
        }
        if let Some(b) = &p.alias_to {
            font_search::set_cue(b.hwnd, to_cue);
        }
        if let Some(b) = &p.alias_logo {
            font_search::set_cue(b.hwnd, "如 C:\\icons\\ds.png");
        }
        if let Some(b) = &p.alias_bg {
            font_search::set_cue(b.hwnd, "如 #FFFFFF / white / 空");
        }
    });
}

fn search_slot(popup: &mut Popup) -> &mut Option<SearchBox> {
    &mut popup.search
}

fn opacity_slot(popup: &mut Popup) -> &mut Option<SearchBox> {
    &mut popup.opacity
}
fn alias_from_slot(popup: &mut Popup) -> &mut Option<SearchBox> {
    &mut popup.alias_from
}
fn alias_to_slot(popup: &mut Popup) -> &mut Option<SearchBox> {
    &mut popup.alias_to
}
fn alias_logo_slot(popup: &mut Popup) -> &mut Option<SearchBox> {
    &mut popup.alias_logo
}
fn alias_bg_slot(popup: &mut Popup) -> &mut Option<SearchBox> {
    &mut popup.alias_bg
}

/// Place one native edit box over its layout cell: create it on first use,
/// keep its font in step with the monitor scale, and hide it while its tab is
/// not showing. `text` only seeds a freshly created box, so a re-sync never
/// stomps on live typing.
fn sync_box(
    hwnd: HWND,
    rect: Option<Rect>,
    text: &str,
    id: usize,
    slot: fn(&mut Popup) -> &mut Option<SearchBox>,
) {
    let scale = PanelState::with(|s| s.settings.as_ref().map(|p| p.scale)).flatten();
    let Some(scale) = scale else {
        return;
    };
    let existing =
        PanelState::with(|s| slot(s.settings.as_mut()?).as_ref().map(|b| b.hwnd)).flatten();
    let Some(rect) = rect else {
        if let Some(child) = existing {
            unsafe {
                if GetFocus() == child {
                    let _ = SetFocus(Some(hwnd));
                }
                let _ = ShowWindow(child, SW_HIDE);
            }
        }
        return;
    };
    if existing.is_none() {
        let Some(field) = SearchBox::new(hwnd, scale, text, id) else {
            return;
        };
        PanelState::with(|s| {
            if let Some(p) = s.settings.as_mut() {
                *slot(p) = Some(field);
            }
        });
    }
    let ready = PanelState::with(|s| {
        let field = slot(s.settings.as_mut()?).as_mut()?;
        let old = if (field.scale - scale).abs() > 0.01 {
            field.scale = scale;
            Some(std::mem::replace(&mut field.font, font_search::font(scale)))
        } else {
            None
        };
        Some((field.hwnd, field.font, old))
    })
    .flatten();
    if let Some((child, font, old)) = ready {
        unsafe {
            if let Some(old) = old {
                SendMessageW(
                    child,
                    WM_SETFONT,
                    Some(WPARAM(font.0 as usize)),
                    Some(LPARAM(1)),
                );
                let _ = DeleteObject(HGDIOBJ(old.0));
            }
            // Keep the text off the parent's rounded frame. A single-line edit
            // draws its text from the top, so the control is only one line
            // tall and centred in the cell instead of filling it.
            let inset = EDIT_INSET * scale;
            let line_h = (EDIT_LINE_H * scale).round();
            let _ = SetWindowPos(
                child,
                None,
                (rect.x * scale + inset).round() as i32,
                (rect.y * scale + (rect.h * scale - line_h) / 2.0).round() as i32,
                (rect.w * scale - inset * 2.0).round() as i32,
                line_h as i32,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
        }
    }
}

fn focus_control(hwnd: HWND, select_all: bool) {
    let child = PanelState::with(|s| {
        let p = s.settings.as_ref()?;
        match p.ui.focus {
            Some(Action::FontSearch) => p.search.as_ref().map(|b| b.hwnd),
            Some(Action::OpacityInput) => p.opacity.as_ref().map(|b| b.hwnd),
            Some(Action::AliasFromInput) => p.alias_from.as_ref().map(|b| b.hwnd),
            Some(Action::AliasToInput) => p.alias_to.as_ref().map(|b| b.hwnd),
            _ => None,
        }
    })
    .flatten();
    font_search::focus(child.unwrap_or(hwnd), select_all && child.is_some());
}

fn layout(hwnd: HWND) -> Option<Layout> {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetClientRect(hwnd, &mut rc);
    }
    PanelState::with(|s| {
        let popup = s.settings.as_ref()?;
        Some(Layout::new(
            &s.app,
            &popup.ui,
            rc.right as f32 / popup.scale,
            rc.bottom as f32 / popup.scale,
        ))
    })
    .flatten()
}

fn hit(hwnd: HWND, lp: LPARAM) -> Option<Action> {
    let layout = layout(hwnd)?;
    PanelState::with(|s| {
        let p = s.settings.as_ref()?;
        layout.hit(
            &p.ui,
            (lp.0 & 0xFFFF) as i16 as f32 / p.scale,
            ((lp.0 >> 16) & 0xFFFF) as i16 as f32 / p.scale,
        )
    })
    .flatten()
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_COMMAND if wp.0 & 0xFFFF == font_search::ID => {
            if (wp.0 >> 16) as u32 == EN_CHANGE {
                let query = font_search::query(HWND(lp.0 as *mut _));
                PanelState::with(|s| {
                    if let Some(p) = s.settings.as_mut() {
                        p.ui.set_font_query(query);
                    }
                });
                // Filtering resets the scroll. Keep the native search box fully
                // visible even when the appearance sections fill a short window.
                if let Some(layout) = layout(hwnd) {
                    PanelState::with(|s| {
                        if let Some(p) = s.settings.as_mut() {
                            layout.focus_action(&mut p.ui, Action::FontSearch);
                        }
                    });
                }
                sync_edit_boxes(hwnd);
                invalidate(hwnd);
            }
        }
        font_search::WM_SEARCH_FOCUS => {
            let focused = unsafe { GetFocus() };
            PanelState::with(|s| {
                if let Some(p) = s.settings.as_mut() {
                    if p.search.as_ref().is_some_and(|b| b.hwnd == focused) {
                        p.ui.focus = Some(Action::FontSearch);
                    } else if p.opacity.as_ref().is_some_and(|b| b.hwnd == focused) {
                        p.ui.focus = Some(Action::OpacityInput);
                    } else if p.alias_from.as_ref().is_some_and(|b| b.hwnd == focused) {
                        p.ui.focus = Some(Action::AliasFromInput);
                    } else if p.alias_to.as_ref().is_some_and(|b| b.hwnd == focused) {
                        p.ui.focus = Some(Action::AliasToInput);
                    } else if p.alias_logo.as_ref().is_some_and(|b| b.hwnd == focused) {
                        p.ui.focus = Some(Action::AliasLogoInput);
                    } else if p.alias_bg.as_ref().is_some_and(|b| b.hwnd == focused) {
                        p.ui.focus = Some(Action::AliasBgInput);
                    }
                }
            });
            invalidate(hwnd);
        }
        WM_CTLCOLOREDIT => {
            if let Some(color) = PanelState::with(|s| {
                let p = s.settings.as_ref()?;
                [
                    p.search.as_ref(),
                    p.opacity.as_ref(),
                    p.alias_from.as_ref(),
                    p.alias_to.as_ref(),
                    p.alias_logo.as_ref(),
                    p.alias_bg.as_ref(),
                ]
                .into_iter()
                .flatten()
                .find(|b| b.hwnd.0 as isize == lp.0)
                .map(|b| b.color_dc(HDC(wp.0 as *mut _)))
            })
            .flatten()
            {
                return color;
            }
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        WM_PAINT => paint(hwnd),
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEMOVE => {
            let hover = hit(hwnd, lp);
            let changed = PanelState::with(|s| {
                let p = s.settings.as_mut()?;
                let changed = p.ui.hover != hover;
                p.ui.hover = hover;
                Some(changed)
            })
            .flatten()
            .unwrap_or(false);
            unsafe {
                let mut tracking = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tracking);
            }
            if changed {
                invalidate(hwnd);
            }
        }
        crate::WM_MOUSELEAVE => {
            PanelState::with(|s| {
                if let Some(p) = s.settings.as_mut() {
                    p.ui.hover = None;
                    p.ui.pressed = None;
                }
            });
            invalidate(hwnd);
        }
        WM_LBUTTONDOWN => {
            unsafe {
                let _ = SetFocus(Some(hwnd));
            }
            let action = hit(hwnd, lp);
            PanelState::with(|s| {
                if let Some(p) = s.settings.as_mut() {
                    p.ui.focus = action.clone();
                    p.ui.pressed = action;
                }
            });
            invalidate(hwnd);
        }
        WM_LBUTTONUP => {
            let released = hit(hwnd, lp);
            let pressed =
                PanelState::with(|s| s.settings.as_mut().and_then(|p| p.ui.pressed.take()))
                    .flatten();
            if pressed == released
                && let Some(action) = released
            {
                dispatch(hwnd, action);
            }
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as f32 / 120.0;
            scroll(hwnd, -delta * 48.0);
        }
        WM_KEYDOWN => key(hwnd, wp.0 as u16),
        WM_GETMINMAXINFO => {
            let scale = scale_for(hwnd);
            let work = crate::work_area_for(hwnd);
            let info = unsafe { &mut *(lp.0 as *mut MINMAXINFO) };
            info.ptMinTrackSize.x = ((settings::MIN_WIDTH * scale) as i32).min(work.2 - work.0);
            info.ptMinTrackSize.y = ((settings::MIN_HEIGHT * scale) as i32).min(work.3 - work.1);
        }
        WM_WINDOWPOSCHANGING => {
            if lp.0 != 0 {
                let pos = unsafe { &mut *(lp.0 as *mut WINDOWPOS) };
                if !pos.flags.contains(SWP_NOMOVE) || !pos.flags.contains(SWP_NOSIZE) {
                    let mut rc = RECT::default();
                    unsafe {
                        let _ = GetWindowRect(hwnd, &mut rc);
                    }
                    let (x, y) = if pos.flags.contains(SWP_NOMOVE) {
                        (rc.left, rc.top)
                    } else {
                        (pos.x, pos.y)
                    };
                    let (w, h) = if pos.flags.contains(SWP_NOSIZE) {
                        (rc.right - rc.left, rc.bottom - rc.top)
                    } else {
                        (pos.cx, pos.cy)
                    };
                    let proposed = RECT {
                        left: x,
                        top: y,
                        right: x + w,
                        bottom: y + h,
                    };
                    let work = crate::work_area_of_rect(&proposed);
                    let fitted = fit(proposed, work);
                    pos.x = fitted.left;
                    pos.y = fitted.top;
                    pos.cx = fitted.right - fitted.left;
                    pos.cy = fitted.bottom - fitted.top;
                    pos.flags &= !(SWP_NOMOVE | SWP_NOSIZE);
                }
            }
        }
        WM_DPICHANGED | WM_MOVE | WM_DISPLAYCHANGE => sync_scale(hwnd),
        WM_SIZING => {
            // The user is dragging a border: keep the size they pick instead of
            // restamping the logical one when the drag ends.
            PanelState::with(|s| {
                if let Some(p) = s.settings.as_mut() {
                    p.resizing = true;
                }
            });
        }
        WM_EXITSIZEMOVE => {
            let resized =
                PanelState::with(|s| s.settings.as_mut().map(|p| std::mem::take(&mut p.resizing)))
                    .flatten()
                    .unwrap_or(false);
            let logical =
                PanelState::with(|s| s.settings.as_ref().map(|p| (p.logical, p.scale))).flatten();
            match logical {
                Some(_) if resized => remember_size(hwnd),
                // Resizing from inside the move loop can be reverted by the loop
                // itself; apply the logical size once the drag has finished.
                Some((size, scale)) => apply_size(hwnd, size.0 * scale, size.1 * scale),
                None => {}
            }
        }
        WM_SIZE => {
            // `scroll` re-places the edit boxes for the new geometry.
            scroll(hwnd, 0.0);
            invalidate(hwnd);
        }
        WM_CLOSE => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        WM_NCDESTROY => {
            PanelState::with(|s| s.settings = None);
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

fn fit(rect: RECT, work: (i32, i32, i32, i32)) -> RECT {
    let width = (rect.right - rect.left).max(1).min(work.2 - work.0);
    let height = (rect.bottom - rect.top).max(1).min(work.3 - work.1);
    let x = rect.left.clamp(work.0, work.2 - width);
    let y = rect.top.clamp(work.1, work.3 - height);
    RECT {
        left: x,
        top: y,
        right: x + width,
        bottom: y + height,
    }
}

/// Reload the fonts when the monitor scale changed and size the window from its
/// logical size. The size is always recomputed from `logical`, never by scaling
/// the current rectangle: a resize made from inside the interactive move loop
/// can be reverted by the loop itself, and multiplying whatever size survived
/// shrank the window a little on every crossing.
fn sync_scale(hwnd: HWND) {
    let scale = scale_for(hwnd);
    let logical = PanelState::with(|s| {
        let p = s.settings.as_mut()?;
        if (scale - p.scale).abs() < 0.01 {
            return None;
        }
        p.scale = scale;
        p.fonts = Fonts::load(
            scale,
            &s.app.config.font_family,
            &s.app.config.cjk_font_family,
        );
        Some(p.logical)
    })
    .flatten();
    if let Some((width, height)) = logical {
        apply_size(hwnd, width * scale, height * scale);
    }
    sync_edit_boxes(hwnd);
    invalidate(hwnd);
}

/// Resize to `width` x `height` device pixels, keeping the left edge and staying
/// wholly inside the monitor.
fn apply_size(hwnd: HWND, width: f32, height: f32) {
    let mut rect = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rect);
    }
    let proposed = RECT {
        right: rect.left + width.round() as i32,
        bottom: rect.top + height.round() as i32,
        ..rect
    };
    let fitted = fit(proposed, crate::work_area_for(hwnd));
    if fitted == rect {
        return;
    }
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            fitted.left,
            fitted.top,
            fitted.right - fitted.left,
            fitted.bottom - fitted.top,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Remember the size the user dragged the window to, in logical units.
fn remember_size(hwnd: HWND) {
    let mut rect = RECT::default();
    unsafe {
        let _ = GetWindowRect(hwnd, &mut rect);
    }
    PanelState::with(|s| {
        if let Some(p) = s.settings.as_mut() {
            let scale = p.scale.max(0.01);
            p.logical = (
                (rect.right - rect.left) as f32 / scale,
                (rect.bottom - rect.top) as f32 / scale,
            );
        }
    });
}

fn scroll(hwnd: HWND, delta: f32) {
    let Some(layout) = layout(hwnd) else {
        return;
    };
    PanelState::with(|s| {
        if let Some(p) = s.settings.as_mut() {
            p.ui.scroll = (p.ui.scroll + delta).clamp(0.0, layout.max_scroll());
            p.ui.hover = None;
            p.ui.pressed = None;
        }
    });
    // Edit boxes are placed rather than painted, so they must follow the
    // offset themselves.
    sync_edit_boxes(hwnd);
    invalidate(hwnd);
}

fn key(hwnd: HWND, key: u16) {
    let confirming =
        PanelState::with(|s| s.settings.as_ref().is_some_and(|p| p.ui.pending.is_some()))
            .unwrap_or(false);
    if key == VK_F.0 && crate::ctrl_down() && !confirming {
        dispatch(hwnd, Action::Tab(settings::Tab::Appearance));
        if let Some(layout) = layout(hwnd) {
            PanelState::with(|s| {
                if let Some(p) = s.settings.as_mut() {
                    layout.focus_action(&mut p.ui, Action::FontSearch);
                }
            });
            sync_edit_boxes(hwnd);
            focus_control(hwnd, true);
            invalidate(hwnd);
        }
        return;
    }
    let on_fonts = PanelState::with(|s| s.settings.as_ref().is_some_and(|p| p.ui.font_focused()))
        .unwrap_or(false);
    if on_fonts && (key == VK_DOWN.0 || key == VK_UP.0) {
        if let Some(layout) = layout(hwnd) {
            PanelState::with(|s| {
                if let Some(p) = s.settings.as_mut() {
                    layout.move_font_focus(&mut p.ui, key == VK_UP.0);
                }
            });
            sync_edit_boxes(hwnd);
            focus_control(hwnd, false);
            invalidate(hwnd);
        }
        return;
    }
    if key == VK_ESCAPE.0 {
        let pending =
            PanelState::with(|s| s.settings.as_ref().is_some_and(|p| p.ui.pending.is_some()))
                .unwrap_or(false);
        dispatch(
            hwnd,
            if pending {
                Action::Cancel
            } else {
                Action::Close
            },
        );
    } else if key == VK_TAB.0 {
        let Some(layout) = layout(hwnd) else {
            return;
        };
        let backwards = crate::shift_down();
        PanelState::with(|s| {
            if let Some(p) = s.settings.as_mut() {
                layout.focus_next(&mut p.ui, backwards);
            }
        });
        sync_edit_boxes(hwnd);
        focus_control(hwnd, false);
        invalidate(hwnd);
    } else if key == VK_RETURN.0 || key == VK_SPACE.0 {
        let focused =
            PanelState::with(|s| s.settings.as_ref().and_then(|p| p.ui.focus.clone())).flatten();
        if focused == Some(Action::FontSearch) && key == VK_RETURN.0 {
            let first = PanelState::with(|s| {
                let p = s.settings.as_ref()?;
                let index = *p.ui.font_matches.first()?;
                Some(p.ui.font_names[index].name.clone())
            })
            .flatten();
            if let Some(name) = first {
                dispatch(hwnd, Action::FontFamily(name));
            }
        } else if focused == Some(Action::OpacityInput) && key == VK_RETURN.0 {
            dispatch(hwnd, Action::SaveOpacity);
        } else if matches!(
            focused,
            Some(Action::AliasFromInput)
                | Some(Action::AliasToInput)
                | Some(Action::AliasLogoInput)
                | Some(Action::AliasBgInput)
        ) && key == VK_RETURN.0
        {
            // Enter inside either alias box adds the mapping.
            dispatch(hwnd, Action::AddAlias);
        } else if let Some(action) = focused {
            dispatch(hwnd, action);
        }
    } else {
        let page = layout(hwnd).map(|l| l.view_height()).unwrap_or(200.0);
        let delta = match key {
            v if v == VK_DOWN.0 => 36.0,
            v if v == VK_UP.0 => -36.0,
            v if v == VK_NEXT.0 => page,
            v if v == VK_PRIOR.0 => -page,
            v if v == VK_HOME.0 => f32::MIN,
            v if v == VK_END.0 => f32::MAX,
            _ => return,
        };
        scroll(hwnd, delta);
    }
}

/// Ask Windows for an image file the loader can decode (PNG, JPEG, …).
fn pick_image(owner: HWND) -> Option<String> {
    use windows::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_PATHMUSTEXIST, OPENFILENAMEW,
    };
    let filter: Vec<u16> = "图片\0*.png;*.jpg;*.jpeg;*.bmp;*.gif\0所有文件\0*.*\0\0"
        .encode_utf16()
        .collect();
    let mut buffer = vec![0u16; 1024];
    let mut dialog = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: owner,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        lpstrFile: PWSTR(buffer.as_mut_ptr()),
        nMaxFile: buffer.len() as u32,
        Flags: OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        return None;
    }
    let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

fn dispatch(hwnd: HWND, action: Action) {
    let owner = PanelState::with(|s| s.settings.as_ref().map(|p| p.owner)).flatten();
    let Some(owner) = owner else {
        return;
    };
    let mut actions = Vec::new();
    let keep_search_focus = matches!(action, Action::FontFamily(_))
        && PanelState::with(|s| {
            s.settings
                .as_ref()
                .is_some_and(|p| p.ui.focus == Some(Action::FontSearch))
        })
        .unwrap_or(false);
    match action {
        Action::Close => unsafe {
            let _ = DestroyWindow(hwnd);
        },
        Action::Tab(tab) => {
            PanelState::with(|s| {
                if let Some(p) = s.settings.as_mut() {
                    p.ui.tab = tab;
                    p.ui.scroll = 0.0;
                    p.ui.hover = None;
                    p.ui.focus = Some(Action::Tab(tab));
                }
            });
            sync_edit_boxes(hwnd);
            focus_control(hwnd, false);
        }
        Action::Field(field) => {
            PanelState::with(|s| {
                s.app.config.toggle_field(field);
                s.app.save();
            });
            actions.push(PanelAction::RedrawDetail);
        }
        Action::ShowAllFields => {
            PanelState::with(|s| {
                s.app.config.show_all_fields();
                s.app.save();
            });
            actions.push(PanelAction::RedrawDetail);
        }
        Action::MoveField(field, offset) => {
            let moved = PanelState::with(|s| {
                if !s.app.config.move_field(field, offset) {
                    return false;
                }
                s.app.save();
                true
            })
            .unwrap_or(false);
            if moved && let Some(layout) = layout(hwnd) {
                PanelState::with(|s| {
                    if let Some(p) = s.settings.as_mut() {
                        layout.focus_moved_field(&mut p.ui, field, offset);
                    }
                });
            }
        }
        Action::ResetFieldOrder => {
            PanelState::with(|s| {
                s.app.config.reset_field_order();
                s.app.save();
            });
        }
        Action::LiveFirst => {
            PanelState::with(|s| {
                s.app.config.live_first = !s.app.config.live_first;
                s.app.rebuild();
                s.app.save();
            });
        }
        Action::AutoGroup => {
            PanelState::with(|s| {
                s.app.config.auto_group = !s.app.config.auto_group;
                s.app.rebuild();
                s.app.save();
            });
        }
        Action::FableInputAlert => {
            PanelState::with(|s| {
                s.app.config.fable_input_alert = !s.app.config.fable_input_alert;
                s.app.rebuild();
                s.app.save();
            });
        }
        Action::ModelMismatchAlert => {
            PanelState::with(|s| {
                s.app.config.model_mismatch_alert = !s.app.config.model_mismatch_alert;
                s.app.rebuild();
                s.app.save();
            });
        }
        Action::CacheErrorType => {
            PanelState::with(|s| {
                s.app.config.cache_error_type = !s.app.config.cache_error_type;
                s.app.rebuild();
                s.app.save();
            });
        }
        Action::NameColorTheme(theme) => {
            PanelState::with(|s| {
                s.app.config.name_color_theme = theme;
                s.app.save();
            });
        }
        Action::OpacityInput => focus_control(hwnd, true),
        Action::SaveOpacity => {
            let field = PanelState::with(|s| {
                let p = s.settings.as_ref()?;
                Some((p.opacity.as_ref().map(|b| b.hwnd), s.app.config.opacity))
            })
            .flatten();
            if let Some((Some(child), current)) = field {
                // A stray paste or an empty box reverts to the opacity in
                // force; a parsed number is clamped like every other path so
                // the window stays inside what `config` expects.
                let typed = font_search::query(child).trim().parse::<f32>().ok();
                let applied = typed
                    .filter(|v| v.is_finite())
                    .map(|v| v.round().clamp(OPACITY_MIN as f32, OPACITY_MAX as f32) as u8)
                    .unwrap_or(current);
                font_search::set_text(child, &format!("{applied}"));
                if typed.is_some() {
                    actions.push(PanelAction::SetOpacity(applied));
                }
            }
        }
        Action::FontFamily(name) => actions.push(PanelAction::SetFontFamily(name)),
        Action::FontSearch => focus_control(hwnd, false),
        Action::AddAccount => begin_login(owner, LoginTarget::Add),
        Action::Login(id) => {
            // Editing an account starts a fresh round with it; a stale test
            // verdict would only be noise on the form that replaces this list.
            PanelState::with(|s| {
                if s.app.probe.as_ref().is_some_and(|p| p.id == id) {
                    s.app.probe = None;
                }
            });
            begin_login(owner, LoginTarget::Account(id));
        }
        Action::TestAccount(id) => {
            PanelState::with(|s| {
                s.app.begin_probe(&id);
                s.worker.send(Command::TestAccount {
                    account: id.clone(),
                });
            });
        }
        Action::RemoveAccount(_) | Action::ClearKeys => {
            PanelState::with(|s| {
                if let Some(p) = s.settings.as_mut() {
                    p.ui.pending = Some(action);
                    p.ui.focus = Some(Action::Cancel);
                    p.ui.hover = None;
                }
            });
        }
        Action::Cancel => {
            PanelState::with(|s| {
                if let Some(p) = s.settings.as_mut() {
                    p.ui.pending = None;
                    p.ui.focus = None;
                }
            });
        }
        Action::Confirm => {
            let pending = PanelState::with(|s| {
                s.settings.as_mut().and_then(|p| {
                    p.ui.focus = None;
                    p.ui.pending.take()
                })
            })
            .flatten();
            match pending {
                Some(Action::RemoveAccount(id)) => {
                    PanelState::with(|s| {
                        if s.app.probe.as_ref().is_some_and(|p| p.id == id) {
                            s.app.probe = None;
                        }
                    });
                    actions.push(PanelAction::RemoveAccount(id));
                }
                Some(Action::ClearKeys) => actions.push(PanelAction::ClearKeys),
                _ => {}
            }
        }
        Action::ClearProviders => {
            PanelState::with(|s| {
                s.app.config.hidden_providers.clear();
                s.app.scroll = 0.0;
                s.app.rebuild();
                s.app.save();
                s.app.status = Some(("已清除供应商过滤".into(), false));
            });
        }
        Action::Provider(entry) => {
            PanelState::with(|s| {
                s.app
                    .config
                    .toggle_hidden_provider(&entry.account_id, &entry.provider);
                s.app.scroll = 0.0;
                s.app.rebuild();
                s.app.save();
            });
        }
        Action::ProviderAccount(provider) => {
            PanelState::with(|s| {
                s.app.config.toggle_account_provider(&provider);
                s.app.scroll = 0.0;
                s.app.rebuild();
                s.app.save();
            });
        }
        Action::AliasKind(kind) => {
            PanelState::with(|s| {
                if let Some(p) = s.settings.as_mut() {
                    p.ui.alias_kind = kind;
                    p.ui.alias_edit = None;
                    p.ui.hover = None;
                    p.ui.pressed = None;
                }
                s.app.rebuild();
            });
        }
        Action::AliasFromInput
        | Action::AliasToInput
        | Action::AliasLogoInput
        | Action::AliasBgInput => focus_control(hwnd, true),
        Action::PickLogo => {
            if let Some(path) = pick_image(hwnd) {
                let logo_box = PanelState::with(|s| {
                    s.settings
                        .as_ref()
                        .and_then(|p| p.alias_logo.as_ref().map(|b| b.hwnd))
                })
                .flatten();
                if let Some(logo_box) = logo_box {
                    font_search::set_text(logo_box, &path);
                }
            }
        }
        Action::AddAlias => {
            let boxes = PanelState::with(|s| {
                let p = s.settings.as_ref()?;
                Some((
                    p.ui.alias_kind,
                    p.alias_from.as_ref().map(|b| b.hwnd),
                    p.alias_to.as_ref().map(|b| b.hwnd),
                    p.alias_logo.as_ref().map(|b| b.hwnd),
                    p.alias_bg.as_ref().map(|b| b.hwnd),
                ))
            })
            .flatten();
            if let Some((kind, Some(from_box), Some(to_box), logo_box, bg_box)) = boxes {
                let from = font_search::query(from_box).trim().to_string();
                // An empty short form is allowed: it deletes the matched
                // prefix instead of replacing it.
                let to = font_search::query(to_box).trim().to_string();
                let logo = logo_box.map(|b| font_search::query(b).trim().to_string());
                let bg = bg_box.map(|b| font_search::query(b).trim().to_string());
                // Saving an edited entry rewrites the original one; leaving the
                // prefix blank drops it.
                let editing = PanelState::with(|s| {
                    let p = s.settings.as_ref()?;
                    let (edit_kind, old_from) = p.ui.alias_edit.clone()?;
                    (edit_kind == kind).then_some(old_from)
                })
                .flatten();
                if !from.is_empty() || editing.is_some() {
                    PanelState::with(|s| {
                        if let Some(old_from) = editing {
                            s.app.config.remove_alias_from(kind, &old_from);
                        }
                        if !from.is_empty() {
                            match (logo, bg) {
                                (Some(logo), Some(bg)) => s
                                    .app
                                    .config
                                    .upsert_alias_with_logo(kind, &from, &to, &logo, &bg),
                                _ => s.app.config.upsert_alias(kind, &from, &to),
                            }
                        }
                        if let Some(p) = s.settings.as_mut() {
                            p.ui.alias_edit = None;
                        }
                        s.app.save();
                        // Already-visible cards pick up the new names at once.
                        s.app.rebuild();
                    });
                    // A fresh round of input starts from empty boxes.
                    for box_ in [from_box, to_box].into_iter().chain(logo_box).chain(bg_box) {
                        font_search::set_text(box_, "");
                    }
                }
            }
        }
        Action::EditAlias(kind, index) => {
            // Load the entry into the form and remember it: saving replaces it
            // instead of adding a duplicate.
            let filled = PanelState::with(|s| {
                let alias = s.app.config.aliases(kind).get(index)?.clone();
                let p = s.settings.as_mut()?;
                let from = p.alias_from.as_ref()?.hwnd;
                let to = p.alias_to.as_ref()?.hwnd;
                let logo = p.alias_logo.as_ref().map(|b| b.hwnd);
                let bg = p.alias_bg.as_ref().map(|b| b.hwnd);
                p.ui.alias_kind = kind;
                p.ui.alias_edit = Some((kind, alias.from.clone()));
                p.ui.scroll = 0.0;
                p.ui.focus = Some(Action::AliasFromInput);
                p.ui.hover = None;
                p.ui.pressed = None;
                Some((alias, from, to, logo, bg))
            })
            .flatten();
            if let Some((alias, from, to, logo, bg)) = filled {
                font_search::set_text(from, &alias.from);
                font_search::set_text(to, &alias.to);
                if let Some(box_) = logo {
                    font_search::set_text(box_, &alias.logo);
                }
                if let Some(box_) = bg {
                    font_search::set_text(box_, &alias.logo_bg);
                }
                sync_edit_boxes(hwnd);
                focus_control(hwnd, true);
            }
        }
        Action::RemoveAlias(kind, index) => {
            PanelState::with(|s| {
                s.app.config.remove_alias(kind, index);
                if let Some(p) = s.settings.as_mut()
                    && p.ui.alias_edit.as_ref().is_some_and(|(k, _)| *k == kind)
                {
                    p.ui.alias_edit = None;
                }
                s.app.save();
                s.app.rebuild();
            });
        }
    }
    crate::run_actions(owner, actions);
    if keep_search_focus {
        focus_control(hwnd, false);
    }
    invalidate(owner);
    redraw();
}

fn paint(hwnd: HWND) {
    let Some(layout) = layout(hwnd) else {
        unsafe {
            let _ = DefWindowProcW(hwnd, WM_PAINT, WPARAM(0), LPARAM(0));
        }
        return;
    };
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut rc = RECT::default();
        let _ = GetClientRect(hwnd, &mut rc);
        PanelState::with(|s| {
            s.logos.refresh(
                s.app
                    .config
                    .model_aliases
                    .iter()
                    .chain(s.app.config.provider_aliases.iter())
                    .chain(s.app.config.agent_aliases.iter())
                    .map(|alias| alias.logo.trim())
                    .filter(|logo| !logo.is_empty()),
            );
        });
        crate::with_double_buffer(hdc, rc, |painter| {
            PanelState::with(|s| {
                if let Some(p) = s.settings.as_ref() {
                    layout.draw(&painter, &p.fonts, &p.ui, p.scale, &s.logos);
                }
            });
        });
        let _ = EndPaint(hwnd, &ps);
    }
}

fn begin_login(owner: HWND, target: LoginTarget) {
    let mut rc = RECT::default();
    unsafe {
        let _ = GetWindowRect(owner, &mut rc);
    }
    let popup = PanelState::with(|s| {
        s.settings_login = Some(LoginReturn {
            geometry: WindowState {
                x: rc.left,
                y: rc.top,
                width: rc.right - rc.left,
                height: rc.bottom - rc.top,
            },
            view: s.app.view,
            form: s.app.login.take(),
            anchor: s.settings.as_ref().map(|p| p.anchor).unwrap_or_default(),
        });
        s.app.open_login(None, target);
        if let Some(form) = s.app.login.as_mut() {
            form.return_to_settings = true;
        }
        s.settings.as_ref().map(|p| p.hwnd)
    })
    .flatten();
    if let Some(hwnd) = popup {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
    let scale = crate::window_scale(owner);
    let work = crate::work_area_for(owner);
    let fitted = fit(
        RECT {
            right: rc.left + (452.0 * scale) as i32,
            bottom: rc.top + crate::ui::login::window_height(scale),
            ..rc
        },
        work,
    );
    unsafe {
        let _ = SetWindowPos(
            owner,
            Some(HWND_TOP),
            fitted.left,
            fitted.top,
            fitted.right - fitted.left,
            fitted.bottom - fitted.top,
            SWP_NOACTIVATE,
        );
    }
    crate::apply_activation(owner, true);
    PanelState::with(|s| s.activatable = true);
    invalidate(owner);
}

pub fn finish_login(owner: HWND, cancel: bool) {
    let previous = PanelState::with(|s| {
        let previous = s.settings_login.take()?;
        if cancel {
            s.app.view = previous.view;
            s.app.login = previous.form;
        } else {
            s.app.login = None;
        }
        Some((previous.geometry, previous.anchor, s.app.is_login()))
    })
    .flatten();
    let Some((rect, anchor, still_login)) = previous else {
        return;
    };
    if still_login {
        // Cancelling returns to the form, which is taller than the settings
        // window it was shown in; keep it fully visible.
        let scale = crate::window_scale(owner);
        let work = crate::work_area_for(owner);
        let fitted = fit(
            RECT {
                left: rect.x,
                top: rect.y,
                right: rect.x + (452.0 * scale) as i32,
                bottom: rect.y + crate::ui::login::window_height(scale),
            },
            work,
        );
        unsafe {
            let _ = SetWindowPos(
                owner,
                None,
                fitted.left,
                fitted.top,
                fitted.right - fitted.left,
                fitted.bottom - fitted.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        let mut actions = Vec::new();
        crate::sync_activation(&mut actions);
        crate::run_actions(owner, actions);
        invalidate(owner);
        return;
    }
    let mut actions = Vec::new();
    crate::sync_activation(&mut actions);
    // `sync_activation` leaves the panel tall while the form is up; this path
    // is leaving it, so return to the saved list size.
    actions.push(PanelAction::FitLogin(false));
    if PanelState::with(|s| s.app.config.always_on_bottom).unwrap_or(false) {
        actions.push(PanelAction::SetWindowLevel(WindowLevel::Bottommost));
    }
    crate::run_actions(owner, actions);
    invalidate(owner);
    open(owner, anchor);
    PanelState::with(|s| {
        if let Some(p) = s.settings.as_mut() {
            p.ui.tab = settings::Tab::Accounts;
        }
    });
    redraw();
}
