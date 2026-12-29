//! Modern Windows 11 dark flyout card anchored above the system tray.
//!
//! Displays every connected Razer peripheral right at the top with device
//! icons, colored battery bars, percentages, and quick controls underneath.

use super::UserEvent;
use super::gdiplus::{Graphics, HAlign, VAlign, argb};
use super::icon::{CHARGING_COLOR, OK_COLOR, level_color};
use crate::config::ViewMode;
use crate::model::{BatteryState, DeviceKey, DeviceKind};
use anyhow::{Result, bail};
use std::ptr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use tao::event_loop::EventLoopProxy;
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmSetWindowAttribute,
};
use windows_sys::Win32::Graphics::Gdi::{
    BeginPaint, BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    EndPaint, GetMonitorInfoW, InvalidateRect, MONITOR_DEFAULTTONEAREST, MONITORINFO,
    MonitorFromPoint, PAINTSTRUCT, SRCCOPY, SelectObject,
};
use windows_sys::Win32::Graphics::GdiPlus::RectF;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_HREDRAW, CS_VREDRAW, CreateWindowExW, DefWindowProcW, DestroyWindow, GWLP_USERDATA,
    GetCursorPos, GetWindowLongPtrW, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IsWindowVisible,
    LoadCursorW, RegisterClassW, SW_HIDE, SWP_SHOWWINDOW, SetCursor, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_ERASEBKGND,
    WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WNDCLASSW, WS_CLIPCHILDREN,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const WM_MOUSELEAVE: u32 = 0x02A3;
const LOGICAL_WIDTH: f32 = 332.0;
const PAD: f32 = 14.0;
const CARD_HEIGHT: f32 = 74.0;
const CARD_GAP: f32 = 8.0;
const TOGGLE_DEBOUNCE: Duration = Duration::from_millis(260);
const FONT_UI: &str = "Microsoft YaHei UI";
const FONT_NUM: &str = "Segoe UI";

// Dark Win11 zinc palette.
const BG_COLOR: u32 = argb(24, 24, 28, 255);
const CARD_BG: u32 = argb(34, 34, 41, 255);
const CARD_HOVER: u32 = argb(44, 44, 54, 255);
const CARD_BORDER: u32 = argb(48, 48, 58, 255);
const ICON_WELL_BG: u32 = argb(46, 46, 56, 255);
const BAR_TRACK: u32 = argb(50, 50, 62, 255);
const DIVIDER_COLOR: u32 = argb(44, 44, 54, 255);
const PILL_BG: u32 = argb(39, 39, 48, 255);
const PILL_HOVER: u32 = argb(52, 52, 64, 255);
const PILL_ACTIVE_BG: u32 = argb(24, 53, 36, 255);
const PILL_ACTIVE_HOVER: u32 = argb(30, 66, 44, 255);
const EXIT_HOVER_BG: u32 = argb(63, 31, 36, 255);
const TEXT_PRIMARY: u32 = argb(244, 244, 246, 255);
const TEXT_SECONDARY: u32 = argb(161, 161, 170, 255);
const TEXT_MUTED: u32 = argb(113, 113, 122, 255);
const TEXT_DANGER: u32 = argb(252, 165, 165, 255);

/// User interaction emitted by the flyout window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum FlyoutAction {
    SelectDevice(DeviceKey),
    ToggleTrackLowest,
    ToggleViewMode,
    StepThreshold(i8),
    ToggleAutostart,
    Refresh,
    Exit,
}

/// Snapshot rendered by the flyout card.
#[derive(Clone, Debug)]
pub(super) struct FlyoutSnapshot {
    pub(super) devices: Vec<BatteryState>,
    pub(super) displayed_key: Option<DeviceKey>,
    pub(super) track_lowest: bool,
    pub(super) view_mode: ViewMode,
    pub(super) low_battery_threshold: u8,
    pub(super) autostart: bool,
}

/// Interactive region in logical pixels.
#[derive(Clone)]
struct HitRegion {
    rect: RectF,
    action: FlyoutAction,
}

impl HitRegion {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.rect.X
            && x <= self.rect.X + self.rect.Width
            && y >= self.rect.Y
            && y <= self.rect.Y + self.rect.Height
    }
}

/// Precomputed layout in logical pixels so painting and hit-testing always match.
struct Layout {
    height: f32,
    refresh_rect: RectF,
    device_rects: Vec<RectF>,
    divider1_y: f32,
    row1_y: f32,
    auto_lowest_rect: RectF,
    view_mode_rect: RectF,
    row2_y: f32,
    thresh_down_rect: RectF,
    thresh_value_rect: RectF,
    thresh_up_rect: RectF,
    divider2_y: f32,
    autostart_rect: RectF,
    exit_rect: RectF,
    hits: Vec<HitRegion>,
}

impl Layout {
    #[expect(
        clippy::too_many_lines,
        reason = "keeps all flyout widget geometry in one readable top-to-bottom table"
    )]
    fn compute(snapshot: &FlyoutSnapshot) -> Self {
        let mut hits = Vec::new();
        let refresh_rect = RectF {
            X: LOGICAL_WIDTH - PAD - 52.0,
            Y: 13.0,
            Width: 52.0,
            Height: 26.0,
        };
        hits.push(HitRegion {
            rect: refresh_rect,
            action: FlyoutAction::Refresh,
        });

        let mut y = 48.0_f32;
        let mut device_rects = Vec::with_capacity(snapshot.devices.len());
        if snapshot.devices.is_empty() {
            y += 64.0;
        } else {
            for (idx, device) in snapshot.devices.iter().enumerate() {
                if idx > 0 {
                    y += CARD_GAP;
                }
                let rect = RectF {
                    X: PAD,
                    Y: y,
                    Width: LOGICAL_WIDTH - PAD * 2.0,
                    Height: CARD_HEIGHT,
                };
                device_rects.push(rect);
                hits.push(HitRegion {
                    rect,
                    action: FlyoutAction::SelectDevice(device.key.clone()),
                });
                y += CARD_HEIGHT;
            }
        }

        let divider1_y = y + 12.0;
        let row1_y = divider1_y + 11.0;
        let view_mode_rect = RectF {
            X: LOGICAL_WIDTH - PAD - 78.0,
            Y: row1_y,
            Width: 78.0,
            Height: 26.0,
        };
        let auto_lowest_rect = RectF {
            X: view_mode_rect.X - 6.0 - 78.0,
            Y: row1_y,
            Width: 78.0,
            Height: 26.0,
        };
        hits.push(HitRegion {
            rect: auto_lowest_rect,
            action: FlyoutAction::ToggleTrackLowest,
        });
        hits.push(HitRegion {
            rect: view_mode_rect,
            action: FlyoutAction::ToggleViewMode,
        });

        let row2_y = row1_y + 34.0;
        let thresh_up_rect = RectF {
            X: LOGICAL_WIDTH - PAD - 28.0,
            Y: row2_y,
            Width: 28.0,
            Height: 26.0,
        };
        let thresh_value_rect = RectF {
            X: thresh_up_rect.X - 66.0,
            Y: row2_y,
            Width: 66.0,
            Height: 26.0,
        };
        let thresh_down_rect = RectF {
            X: thresh_value_rect.X - 28.0,
            Y: row2_y,
            Width: 28.0,
            Height: 26.0,
        };
        hits.push(HitRegion {
            rect: thresh_down_rect,
            action: FlyoutAction::StepThreshold(-5),
        });
        hits.push(HitRegion {
            rect: thresh_up_rect,
            action: FlyoutAction::StepThreshold(5),
        });

        let divider2_y = row2_y + 36.0;
        let footer_y = divider2_y + 10.0;
        let autostart_rect = RectF {
            X: PAD,
            Y: footer_y,
            Width: 96.0,
            Height: 28.0,
        };
        let exit_rect = RectF {
            X: LOGICAL_WIDTH - PAD - 56.0,
            Y: footer_y,
            Width: 56.0,
            Height: 28.0,
        };
        hits.push(HitRegion {
            rect: autostart_rect,
            action: FlyoutAction::ToggleAutostart,
        });
        hits.push(HitRegion {
            rect: exit_rect,
            action: FlyoutAction::Exit,
        });

        Self {
            height: footer_y + 28.0 + 12.0,
            refresh_rect,
            device_rects,
            divider1_y,
            row1_y,
            auto_lowest_rect,
            view_mode_rect,
            row2_y,
            thresh_down_rect,
            thresh_value_rect,
            thresh_up_rect,
            divider2_y,
            autostart_rect,
            exit_rect,
            hits,
        }
    }
}

struct FlyoutState {
    proxy: EventLoopProxy<UserEvent>,
    snapshot: FlyoutSnapshot,
    hovered: Option<usize>,
    tracking_mouse: bool,
    last_hidden_at: Option<Instant>,
}

/// Handle to the hidden/shown Win32 flyout popup window.
pub(super) struct FlyoutWindow {
    hwnd: HWND,
    state: *mut FlyoutState,
}

impl FlyoutWindow {
    pub(super) fn new(proxy: EventLoopProxy<UserEvent>, snapshot: FlyoutSnapshot) -> Result<Self> {
        let class_name = register_window_class()?;
        let state = Box::into_raw(Box::new(FlyoutState {
            proxy,
            snapshot,
            hovered: None,
            tracking_mouse: false,
            last_hidden_at: None,
        }));

        // SAFETY: `class_name` is a registered null-terminated UTF-16 class name;
        // the popup window has no parent and is owned by this thread's event loop.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class_name.as_ptr(),
                ptr::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                332,
                260,
                ptr::null_mut(),
                ptr::null_mut(),
                GetModuleHandleW(ptr::null()),
                ptr::null(),
            )
        };
        if hwnd.is_null() {
            // SAFETY: `state` was allocated via `Box::into_raw` and never stored.
            drop(unsafe { Box::from_raw(state) });
            bail!("CreateWindowExW failed for flyout window");
        }

        // SAFETY: `hwnd` is valid; `state` lives until `FlyoutWindow::drop`.
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize) };
        apply_win11_dwm_style(hwnd);

        Ok(Self { hwnd, state })
    }

    /// Replaces the displayed snapshot and repaints if visible.
    pub(super) fn update(&self, snapshot: FlyoutSnapshot) {
        // SAFETY: `self.state` is owned by `self` and accessed only on the UI thread.
        let state = unsafe { &mut *self.state };
        let count_changed = state.snapshot.devices.len() != snapshot.devices.len();
        state.snapshot = snapshot;
        state.hovered = None;

        if self.is_visible() {
            if count_changed {
                self.position_and_show(false);
            }
            // SAFETY: `self.hwnd` is a valid window owned by this thread.
            unsafe {
                InvalidateRect(self.hwnd, ptr::null(), 0);
            }
        }
    }

    /// Toggles visibility on left-click of the tray icon.
    pub(super) fn toggle(&self) {
        if self.is_visible() {
            self.hide();
            return;
        }
        // Clicking the tray icon while visible deactivates the flyout first;
        // ignore a toggle immediately following that auto-hide.
        // SAFETY: `self.state` is accessed on the UI thread.
        let recently_hidden = unsafe { &*self.state }
            .last_hidden_at
            .is_some_and(|t| t.elapsed() < TOGGLE_DEBOUNCE);
        if recently_hidden {
            return;
        }
        self.position_and_show(true);
    }

    pub(super) fn hide(&self) {
        // SAFETY: `self.hwnd` and `self.state` are valid on the UI thread.
        unsafe {
            ShowWindow(self.hwnd, SW_HIDE);
            (*self.state).hovered = None;
            (*self.state).last_hidden_at = Some(Instant::now());
        }
    }

    fn is_visible(&self) -> bool {
        // SAFETY: `self.hwnd` is a valid window handle.
        unsafe { IsWindowVisible(self.hwnd) != 0 }
    }

    fn position_and_show(&self, activate: bool) {
        let scale = window_scale(self.hwnd);
        // SAFETY: `self.state` is accessed on the UI thread.
        let layout = Layout::compute(&unsafe { &*self.state }.snapshot);
        let phys_w = scale_px(LOGICAL_WIDTH, scale);
        let phys_h = scale_px(layout.height, scale);
        let margin = scale_px(12.0, scale);

        let mut cursor = POINT { x: 0, y: 0 };
        // SAFETY: `cursor` is a valid out pointer.
        unsafe { GetCursorPos(&raw mut cursor) };

        let work = work_area_for_point(cursor);
        let max_x = (work.right - phys_w - margin).max(work.left + margin);
        let desired_x = cursor.x - phys_w / 2;
        let x = desired_x.clamp(work.left + margin, max_x);
        let y = (work.bottom - phys_h - margin).max(work.top + margin);

        // SAFETY: `self.hwnd` is valid; positions the popup above the taskbar.
        unsafe {
            SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                x,
                y,
                phys_w,
                phys_h,
                SWP_SHOWWINDOW,
            );
            InvalidateRect(self.hwnd, ptr::null(), 0);
            if activate {
                SetForegroundWindow(self.hwnd);
            }
        }
    }
}

impl Drop for FlyoutWindow {
    fn drop(&mut self) {
        // SAFETY: Clear `GWLP_USERDATA` before destroying the window so `wnd_proc`
        // cannot dereference `self.state` during teardown, then free `self.state`.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
            drop(Box::from_raw(self.state));
        }
    }
}

fn register_window_class() -> Result<&'static [u16]> {
    static CLASS_NAME: OnceLock<Result<Vec<u16>, ()>> = OnceLock::new();
    let result = CLASS_NAME.get_or_init(|| {
        let mut name: Vec<u16> = "RazerTrayFlyout".encode_utf16().collect();
        name.push(0);
        // SAFETY: `WNDCLASSW` is zero-initialized then populated with valid handles.
        let hinstance = unsafe { GetModuleHandleW(ptr::null()) };
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: ptr::null_mut(),
            // SAFETY: `IDC_ARROW` is a predefined system cursor resource ID.
            hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
            hbrBackground: ptr::null_mut(),
            lpszMenuName: ptr::null(),
            lpszClassName: name.as_ptr(),
        };
        // SAFETY: `wc` has valid pointers for the duration of `RegisterClassW`.
        let atom = unsafe { RegisterClassW(&raw const wc) };
        if atom == 0 { Err(()) } else { Ok(name) }
    });
    match result {
        Ok(name) => Ok(name.as_slice()),
        Err(()) => bail!("RegisterClassW failed for flyout window"),
    }
}

fn apply_win11_dwm_style(hwnd: HWND) {
    let dark = 1i32;
    let round = DWMWCP_ROUND;
    // COLORREF is 0x00BBGGRR: subtle #2E303A hairline border.
    let border: u32 = 0x003A_302E;
    let dword_size = u32::try_from(size_of::<i32>()).expect("i32 fits u32");
    let attr_dark = u32::try_from(DWMWA_USE_IMMERSIVE_DARK_MODE).expect("positive DWM attr");
    let attr_corner = u32::try_from(DWMWA_WINDOW_CORNER_PREFERENCE).expect("positive DWM attr");
    let attr_border = u32::try_from(DWMWA_BORDER_COLOR).expect("positive DWM attr");
    // SAFETY: `DwmSetWindowAttribute` safely ignores unsupported attributes on Windows 10.
    unsafe {
        let _ = DwmSetWindowAttribute(hwnd, attr_dark, (&raw const dark).cast(), dword_size);
        let _ = DwmSetWindowAttribute(hwnd, attr_corner, (&raw const round).cast(), dword_size);
        let _ = DwmSetWindowAttribute(hwnd, attr_border, (&raw const border).cast(), dword_size);
    }
}

fn work_area_for_point(point: POINT) -> RECT {
    // SAFETY: `MonitorFromPoint` and `GetMonitorInfoW` operate on valid stack structs.
    unsafe {
        let monitor = MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: u32::try_from(size_of::<MONITORINFO>()).expect("MONITORINFO fits u32"),
            rcMonitor: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            rcWork: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1040,
            },
            dwFlags: 0,
        };
        GetMonitorInfoW(monitor, &raw mut info);
        info.rcWork
    }
}

#[expect(
    clippy::cast_precision_loss,
    reason = "DPI values (96..384) convert cleanly to f32"
)]
fn window_scale(hwnd: HWND) -> f32 {
    // SAFETY: `hwnd` is a valid window handle.
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    let effective = if dpi == 0 { 96 } else { dpi };
    (effective as f32) / 96.0
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "window coordinates are bounded by screen dimensions"
)]
fn scale_px(logical: f32, scale: f32) -> i32 {
    (logical * scale).round() as i32
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Win32 packs signed 16-bit client coordinates into LPARAM"
)]
const fn lparam_coords(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam & 0xFFFF) as i16;
    let y = ((lparam >> 16) & 0xFFFF) as i16;
    (x as i32, y as i32)
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: `GWLP_USERDATA` holds either null or a valid `*mut FlyoutState`.
    let state_ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut FlyoutState;
    if state_ptr.is_null() {
        // SAFETY: Forward messages before state is attached or after teardown.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: `state_ptr` is exclusively accessed on the UI thread.
    let state = unsafe { &mut *state_ptr };

    match msg {
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            paint_flyout(hwnd, state);
            0
        }
        WM_ACTIVATE => {
            let active = (wparam & 0xFFFF) != usize::try_from(WA_INACTIVE).unwrap_or(0);
            if !active {
                state.hovered = None;
                state.tracking_mouse = false;
                state.last_hidden_at = Some(Instant::now());
                // SAFETY: `hwnd` is valid.
                unsafe {
                    ShowWindow(hwnd, SW_HIDE);
                }
            }
            0
        }
        WM_KEYDOWN => {
            if wparam == usize::from(VK_ESCAPE) {
                state.hovered = None;
                state.last_hidden_at = Some(Instant::now());
                // SAFETY: `hwnd` is valid.
                unsafe {
                    ShowWindow(hwnd, SW_HIDE);
                }
            }
            0
        }
        WM_MOUSEMOVE => {
            if !state.tracking_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: u32::try_from(size_of::<TRACKMOUSEEVENT>()).expect("TME fits u32"),
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                // SAFETY: `tme` is properly initialized for `hwnd`.
                unsafe { TrackMouseEvent(&raw mut tme) };
                state.tracking_mouse = true;
            }
            let (px, py) = lparam_coords(lparam);
            let scale = window_scale(hwnd);
            #[expect(
                clippy::cast_precision_loss,
                reason = "small client coordinates fit accurately in f32"
            )]
            let (lx, ly) = (px as f32 / scale, py as f32 / scale);
            let layout = Layout::compute(&state.snapshot);
            let next_hover = layout.hits.iter().position(|hit| hit.contains(lx, ly));
            if next_hover != state.hovered {
                state.hovered = next_hover;
                // SAFETY: `hwnd` is valid.
                unsafe {
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
            }
            0
        }
        WM_MOUSELEAVE => {
            state.tracking_mouse = false;
            if state.hovered.take().is_some() {
                // SAFETY: `hwnd` is valid.
                unsafe {
                    InvalidateRect(hwnd, ptr::null(), 0);
                }
            }
            0
        }
        WM_SETCURSOR => {
            let cursor_id = if state.hovered.is_some() {
                IDC_HAND
            } else {
                IDC_ARROW
            };
            // SAFETY: `cursor_id` is a predefined Windows system cursor constant.
            unsafe { SetCursor(LoadCursorW(ptr::null_mut(), cursor_id)) };
            1
        }
        WM_LBUTTONUP => {
            let (px, py) = lparam_coords(lparam);
            let scale = window_scale(hwnd);
            #[expect(
                clippy::cast_precision_loss,
                reason = "small client coordinates fit accurately in f32"
            )]
            let (lx, ly) = (px as f32 / scale, py as f32 / scale);
            let layout = Layout::compute(&state.snapshot);
            if let Some(hit) = layout.hits.iter().find(|hit| hit.contains(lx, ly)) {
                let _ = state
                    .proxy
                    .send_event(UserEvent::Flyout(hit.action.clone()));
            }
            0
        }
        // SAFETY: Unhandled messages go to `DefWindowProcW`.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn paint_flyout(hwnd: HWND, state: &FlyoutState) {
    let mut ps = PAINTSTRUCT {
        hdc: ptr::null_mut(),
        fErase: 0,
        rcPaint: RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        },
        fRestore: 0,
        fIncUpdate: 0,
        rgbReserved: [0; 32],
    };
    // SAFETY: `BeginPaint` / `EndPaint` bracket the `WM_PAINT` cycle on `hwnd`.
    let hdc = unsafe { BeginPaint(hwnd, &raw mut ps) };
    if hdc.is_null() {
        return;
    }

    let scale = window_scale(hwnd);
    let layout = Layout::compute(&state.snapshot);
    let phys_w = scale_px(LOGICAL_WIDTH, scale).max(1);
    let phys_h = scale_px(layout.height, scale).max(1);

    // Double-buffer via compatible DC to guarantee zero flicker.
    // SAFETY: All GDI objects created here are selected out and deleted before `EndPaint`.
    unsafe {
        let mem_dc = CreateCompatibleDC(hdc);
        let mem_bmp = CreateCompatibleBitmap(hdc, phys_w, phys_h);
        if !mem_dc.is_null() && !mem_bmp.is_null() {
            let prev_bmp = SelectObject(mem_dc, mem_bmp);
            if let Ok(gfx) = Graphics::from_hdc(mem_dc) {
                draw_flyout_contents(&gfx, &state.snapshot, &layout, state.hovered, scale);
                gfx.flush();
            }
            BitBlt(hdc, 0, 0, phys_w, phys_h, mem_dc, 0, 0, SRCCOPY);
            SelectObject(mem_dc, prev_bmp);
        }
        if !mem_bmp.is_null() {
            DeleteObject(mem_bmp);
        }
        if !mem_dc.is_null() {
            DeleteDC(mem_dc);
        }
        EndPaint(hwnd, &raw const ps);
    }
}

fn draw_flyout_contents(
    gfx: &Graphics,
    snapshot: &FlyoutSnapshot,
    layout: &Layout,
    hovered: Option<usize>,
    s: f32,
) {
    let hovered_action = hovered
        .and_then(|idx| layout.hits.get(idx))
        .map(|h| &h.action);

    gfx.clear(BG_COLOR);
    draw_header(gfx, snapshot, layout, hovered_action, s);
    draw_devices_section(gfx, snapshot, layout, hovered_action, s);
    draw_divider(gfx, layout.divider1_y, s);
    draw_controls_section(gfx, snapshot, layout, hovered_action, s);
    draw_divider(gfx, layout.divider2_y, s);
    draw_footer(gfx, snapshot, layout, hovered_action, s);
}

fn draw_divider(gfx: &Graphics, y: f32, s: f32) {
    gfx.fill_rect(
        PAD * s,
        y * s,
        (LOGICAL_WIDTH - PAD * 2.0) * s,
        (1.0 * s).max(1.0),
        DIVIDER_COLOR,
    );
}

fn draw_header(
    gfx: &Graphics,
    snapshot: &FlyoutSnapshot,
    layout: &Layout,
    hovered_action: Option<&FlyoutAction>,
    scale: f32,
) {
    let dot_color = if snapshot.devices.is_empty() {
        TEXT_MUTED
    } else {
        let [red, green, blue, alpha] = OK_COLOR;
        argb(red, green, blue, alpha)
    };
    gfx.fill_ellipse(
        16.0 * scale,
        22.0 * scale,
        8.0 * scale,
        8.0 * scale,
        dot_color,
    );
    gfx.draw_text(
        "Razer 外设电量",
        FONT_UI,
        13.5 * scale,
        true,
        scale_rect(
            RectF {
                X: 30.0,
                Y: 13.0,
                Width: 180.0,
                Height: 26.0,
            },
            scale,
        ),
        HAlign::Left,
        VAlign::Center,
        TEXT_PRIMARY,
    );

    let refresh_hovered = hovered_action == Some(&FlyoutAction::Refresh);
    draw_pill_button(
        gfx,
        layout.refresh_rect,
        scale,
        "刷新",
        if refresh_hovered { PILL_HOVER } else { PILL_BG },
        None,
        if refresh_hovered {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        },
        11.5,
        false,
    );
}

fn draw_devices_section(
    gfx: &Graphics,
    snapshot: &FlyoutSnapshot,
    layout: &Layout,
    hovered_action: Option<&FlyoutAction>,
    s: f32,
) {
    if snapshot.devices.is_empty() {
        let empty = RectF {
            X: PAD,
            Y: 48.0,
            Width: LOGICAL_WIDTH - PAD * 2.0,
            Height: 64.0,
        };
        gfx.fill_round_rect(
            empty.X * s,
            empty.Y * s,
            empty.Width * s,
            empty.Height * s,
            10.0 * s,
            CARD_BG,
        );
        gfx.draw_text(
            "未检测到在线的雷蛇无线设备",
            FONT_UI,
            12.5 * s,
            false,
            scale_rect(empty, s),
            HAlign::Center,
            VAlign::Center,
            TEXT_SECONDARY,
        );
        return;
    }

    for (device, &rect) in snapshot.devices.iter().zip(&layout.device_rects) {
        let is_hovered = hovered_action == Some(&FlyoutAction::SelectDevice(device.key.clone()));
        let is_displayed = snapshot.displayed_key.as_ref() == Some(&device.key);
        draw_device_card(
            gfx,
            device,
            rect,
            s,
            is_hovered,
            is_displayed,
            snapshot.track_lowest,
        );
    }
}

#[expect(
    clippy::too_many_lines,
    reason = "renders the display mode and low-battery threshold rows together"
)]
fn draw_controls_section(
    gfx: &Graphics,
    snapshot: &FlyoutSnapshot,
    layout: &Layout,
    hovered_action: Option<&FlyoutAction>,
    s: f32,
) {
    gfx.draw_text(
        "托盘显示",
        FONT_UI,
        12.0 * s,
        false,
        scale_rect(
            RectF {
                X: PAD,
                Y: layout.row1_y,
                Width: 110.0,
                Height: 26.0,
            },
            s,
        ),
        HAlign::Left,
        VAlign::Center,
        TEXT_SECONDARY,
    );

    let auto_hovered = hovered_action == Some(&FlyoutAction::ToggleTrackLowest);
    let [gr, gg, gb, _] = OK_COLOR;
    let auto_bg = match (snapshot.track_lowest, auto_hovered) {
        (true, true) => PILL_ACTIVE_HOVER,
        (true, false) => PILL_ACTIVE_BG,
        (false, true) => PILL_HOVER,
        (false, false) => PILL_BG,
    };
    draw_pill_button(
        gfx,
        layout.auto_lowest_rect,
        s,
        "自动最低",
        auto_bg,
        snapshot.track_lowest.then_some(argb(gr, gg, gb, 150)),
        if snapshot.track_lowest {
            argb(gr, gg, gb, 255)
        } else {
            TEXT_SECONDARY
        },
        11.5,
        snapshot.track_lowest,
    );

    let mode_hovered = hovered_action == Some(&FlyoutAction::ToggleViewMode);
    let mode_label = match snapshot.view_mode {
        ViewMode::Text => "数字模式",
        ViewMode::Icon => "电池图标",
    };
    draw_pill_button(
        gfx,
        layout.view_mode_rect,
        s,
        mode_label,
        if mode_hovered { PILL_HOVER } else { PILL_BG },
        None,
        TEXT_PRIMARY,
        11.5,
        false,
    );

    gfx.draw_text(
        "低电量提醒",
        FONT_UI,
        12.0 * s,
        false,
        scale_rect(
            RectF {
                X: PAD,
                Y: layout.row2_y,
                Width: 110.0,
                Height: 26.0,
            },
            s,
        ),
        HAlign::Left,
        VAlign::Center,
        TEXT_SECONDARY,
    );

    let down_hovered = hovered_action == Some(&FlyoutAction::StepThreshold(-5));
    let up_hovered = hovered_action == Some(&FlyoutAction::StepThreshold(5));
    draw_pill_button(
        gfx,
        layout.thresh_down_rect,
        s,
        "−",
        if down_hovered { PILL_HOVER } else { PILL_BG },
        None,
        TEXT_PRIMARY,
        14.0,
        true,
    );
    let threshold_label = format_threshold(snapshot.low_battery_threshold);
    gfx.draw_text(
        &threshold_label,
        FONT_NUM,
        12.5 * s,
        true,
        scale_rect(layout.thresh_value_rect, s),
        HAlign::Center,
        VAlign::Center,
        if snapshot.low_battery_threshold == 0 {
            TEXT_MUTED
        } else {
            TEXT_PRIMARY
        },
    );
    draw_pill_button(
        gfx,
        layout.thresh_up_rect,
        s,
        "+",
        if up_hovered { PILL_HOVER } else { PILL_BG },
        None,
        TEXT_PRIMARY,
        14.0,
        true,
    );
}

fn draw_footer(
    gfx: &Graphics,
    snapshot: &FlyoutSnapshot,
    layout: &Layout,
    hovered_action: Option<&FlyoutAction>,
    s: f32,
) {
    let [gr, gg, gb, _] = OK_COLOR;
    let start_hovered = hovered_action == Some(&FlyoutAction::ToggleAutostart);
    let r = layout.autostart_rect;
    gfx.fill_round_rect(
        r.X * s,
        r.Y * s,
        r.Width * s,
        r.Height * s,
        7.0 * s,
        if start_hovered { PILL_HOVER } else { PILL_BG },
    );
    let start_dot = if snapshot.autostart {
        argb(gr, gg, gb, 255)
    } else {
        TEXT_MUTED
    };
    gfx.fill_ellipse(
        (r.X + 11.0) * s,
        (r.Y + 10.5) * s,
        7.0 * s,
        7.0 * s,
        start_dot,
    );
    gfx.draw_text(
        "开机自启",
        FONT_UI,
        11.5 * s,
        false,
        scale_rect(
            RectF {
                X: r.X + 23.0,
                Y: r.Y,
                Width: r.Width - 26.0,
                Height: r.Height,
            },
            s,
        ),
        HAlign::Left,
        VAlign::Center,
        if snapshot.autostart {
            TEXT_PRIMARY
        } else {
            TEXT_SECONDARY
        },
    );

    let exit_hovered = hovered_action == Some(&FlyoutAction::Exit);
    draw_pill_button(
        gfx,
        layout.exit_rect,
        s,
        "退出",
        if exit_hovered { EXIT_HOVER_BG } else { PILL_BG },
        None,
        if exit_hovered {
            TEXT_DANGER
        } else {
            TEXT_SECONDARY
        },
        11.5,
        false,
    );
}

#[expect(
    clippy::too_many_lines,
    reason = "draws one self-contained device card with icon, labels, percent and bar"
)]
fn draw_device_card(
    gfx: &Graphics,
    device: &BatteryState,
    rect: RectF,
    s: f32,
    is_hovered: bool,
    is_displayed: bool,
    track_lowest: bool,
) {
    let [sr, sg, sb, _] = level_color(device);
    let status_argb = argb(sr, sg, sb, 255);
    let bg = if is_hovered { CARD_HOVER } else { CARD_BG };
    let border = if is_displayed {
        argb(sr, sg, sb, 140)
    } else {
        CARD_BORDER
    };

    gfx.fill_round_rect(
        rect.X * s,
        rect.Y * s,
        rect.Width * s,
        rect.Height * s,
        11.0 * s,
        bg,
    );
    gfx.stroke_round_rect(
        rect.X * s,
        rect.Y * s,
        rect.Width * s,
        rect.Height * s,
        11.0 * s,
        (1.1 * s).max(1.0),
        border,
    );

    // Circular device icon well.
    let well_x = rect.X + 12.0;
    let well_y = rect.Y + 11.0;
    let well_size = 38.0;
    gfx.fill_ellipse(
        well_x * s,
        well_y * s,
        well_size * s,
        well_size * s,
        ICON_WELL_BG,
    );
    let icon_color = if device.charging {
        let [cr, cg, cb, ca] = CHARGING_COLOR;
        argb(cr, cg, cb, ca)
    } else {
        TEXT_PRIMARY
    };
    let cx = (well_x + well_size / 2.0) * s;
    let cy = (well_y + well_size / 2.0) * s;
    match device.kind {
        DeviceKind::Mouse => gfx.draw_mouse_icon(cx, cy, s, icon_color),
        DeviceKind::Headset => gfx.draw_headset_icon(cx, cy, s, icon_color),
    }

    // Device display name + subtle status subtitle.
    let name = device.display_name();
    gfx.draw_text(
        &name,
        FONT_NUM,
        13.0 * s,
        true,
        scale_rect(
            RectF {
                X: rect.X + 60.0,
                Y: rect.Y + 10.0,
                Width: 164.0,
                Height: 20.0,
            },
            s,
        ),
        HAlign::Left,
        VAlign::Center,
        TEXT_PRIMARY,
    );

    let (subtitle, sub_color) = if device.charging {
        let [cr, cg, cb, ca] = CHARGING_COLOR;
        ("正在充电", argb(cr, cg, cb, ca))
    } else if is_displayed {
        let label = if track_lowest {
            "当前最低 · 托盘显示"
        } else {
            "已固定 · 托盘显示"
        };
        (label, TEXT_SECONDARY)
    } else {
        ("点击切换为托盘显示", TEXT_MUTED)
    };
    gfx.draw_text(
        subtitle,
        FONT_UI,
        11.0 * s,
        false,
        scale_rect(
            RectF {
                X: rect.X + 60.0,
                Y: rect.Y + 30.0,
                Width: 164.0,
                Height: 16.0,
            },
            s,
        ),
        HAlign::Left,
        VAlign::Center,
        sub_color,
    );

    // Big bold percentage on the right.
    let pct_text = format!("{}%", device.percent.get());
    gfx.draw_text(
        &pct_text,
        FONT_NUM,
        20.0 * s,
        true,
        scale_rect(
            RectF {
                X: rect.X + rect.Width - 82.0,
                Y: rect.Y + 11.0,
                Width: 70.0,
                Height: 32.0,
            },
            s,
        ),
        HAlign::Right,
        VAlign::Center,
        status_argb,
    );

    // Sleek full-width battery progress bar.
    let bar_x = rect.X + 12.0;
    let bar_y = rect.Y + 56.0;
    let bar_w = rect.Width - 24.0;
    let bar_h = 6.0;
    gfx.fill_round_rect(
        bar_x * s,
        bar_y * s,
        bar_w * s,
        bar_h * s,
        3.0 * s,
        BAR_TRACK,
    );
    let fill_w = (f32::from(device.percent.get()) / 100.0 * bar_w).max(6.0);
    gfx.fill_round_rect(
        bar_x * s,
        bar_y * s,
        fill_w * s,
        bar_h * s,
        3.0 * s,
        status_argb,
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "pill button helper takes visual styling properties"
)]
fn draw_pill_button(
    gfx: &Graphics,
    rect: RectF,
    s: f32,
    label: &str,
    bg: u32,
    border: Option<u32>,
    fg: u32,
    font_size: f32,
    bold: bool,
) {
    gfx.fill_round_rect(
        rect.X * s,
        rect.Y * s,
        rect.Width * s,
        rect.Height * s,
        7.0 * s,
        bg,
    );
    if let Some(border_color) = border {
        gfx.stroke_round_rect(
            rect.X * s,
            rect.Y * s,
            rect.Width * s,
            rect.Height * s,
            7.0 * s,
            (1.0 * s).max(1.0),
            border_color,
        );
    }
    gfx.draw_text(
        label,
        FONT_UI,
        font_size * s,
        bold,
        scale_rect(rect, s),
        HAlign::Center,
        VAlign::Center,
        fg,
    );
}

fn scale_rect(rect: RectF, s: f32) -> RectF {
    RectF {
        X: rect.X * s,
        Y: rect.Y * s,
        Width: rect.Width * s,
        Height: rect.Height * s,
    }
}

/// Formats `low_battery_threshold` (which triggers at `<= value`) as `< N%`.
pub(super) fn format_threshold(threshold: u8) -> String {
    if threshold == 0 {
        "已关闭".to_owned()
    } else {
        format!("< {}%", threshold.saturating_add(1).min(100))
    }
}

/// Steps `low_battery_threshold` in 5% increments between off (`0`) and `< 50%` (`49`).
pub(super) fn step_threshold(current: u8, delta: i8) -> u8 {
    let cutoff = if current == 0 {
        0i16
    } else {
        i16::from(current).saturating_add(1)
    };
    let next = if delta > 0 {
        if cutoff == 0 {
            10
        } else {
            (cutoff + i16::from(delta)).min(50)
        }
    } else if cutoff <= 10 {
        0
    } else {
        (cutoff + i16::from(delta)).max(10)
    };
    if next <= 0 {
        0
    } else {
        u8::try_from(next - 1).expect("stepped threshold fits u8")
    }
}

#[cfg(test)]
mod tests {
    use super::{format_threshold, step_threshold};

    #[test]
    fn threshold_formats_as_strict_less_than() {
        assert_eq!(format_threshold(0), "已关闭");
        assert_eq!(format_threshold(29), "< 30%");
        assert_eq!(format_threshold(14), "< 15%");
    }

    #[test]
    fn threshold_steps_cleanly_between_off_and_fifty() {
        assert_eq!(step_threshold(29, 5), 34);
        assert_eq!(step_threshold(29, -5), 24);
        assert_eq!(step_threshold(9, -5), 0);
        assert_eq!(step_threshold(0, -5), 0);
        assert_eq!(step_threshold(0, 5), 9);
        assert_eq!(step_threshold(49, 5), 49);
    }
}
