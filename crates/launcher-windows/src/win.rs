// SPDX-License-Identifier: AGPL-3.0-only

//! Hand-declared Win32 ABI types, constants, and FFI imports used by the launcher.

#![allow(non_snake_case, non_camel_case_types)]
// Keep exact Win32 SDK casing for ABI readability.
#![allow(clippy::upper_case_acronyms)]

use core::ffi::c_void;

pub type BOOL = i32;
pub type UINT = u32;
pub type DWORD = u32;
pub type WPARAM = usize;
pub type LPARAM = isize;
pub type LRESULT = isize;

pub type HANDLE = *mut c_void;
pub type HINSTANCE = *mut c_void;
pub type HWND = *mut c_void;
pub type HDC = *mut c_void;
pub type HBRUSH = *mut c_void;
pub type HFONT = *mut c_void;
pub type HICON = *mut c_void;
pub type HBITMAP = *mut c_void;
pub type HRGN = *mut c_void;
pub type HHOOK = *mut c_void;
pub type HMENU = *mut c_void;
pub type HMONITOR = *mut c_void;
pub type HDROP = *mut c_void;

pub type DPI_AWARENESS_CONTEXT = isize;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct RECT {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct POINT {
    pub x: i32,
    pub y: i32,
}

#[repr(C)]
pub struct MSG {
    pub hwnd: HWND,
    pub message: UINT,
    pub wParam: WPARAM,
    pub lParam: LPARAM,
    pub time: DWORD,
    pub pt: POINT,
}

#[repr(C)]
pub struct PAINTSTRUCT {
    pub hdc: HDC,
    pub fErase: BOOL,
    pub rcPaint: RECT,
    pub fRestore: BOOL,
    pub fIncUpdate: BOOL,
    pub rgbReserved: [u8; 32],
}

#[repr(C)]
pub struct WNDCLASSEXW {
    pub cbSize: UINT,
    pub style: UINT,
    pub lpfnWndProc: Option<unsafe extern "system" fn(HWND, UINT, WPARAM, LPARAM) -> LRESULT>,
    pub cbClsExtra: i32,
    pub cbWndExtra: i32,
    pub hInstance: HINSTANCE,
    pub hIcon: HANDLE,
    pub hCursor: HANDLE,
    pub hbrBackground: HBRUSH,
    pub lpszMenuName: *const u16,
    pub lpszClassName: *const u16,
    pub hIconSm: HANDLE,
}

#[repr(C)]
pub struct KBDLLHOOKSTRUCT {
    pub vkCode: DWORD,
    pub scanCode: DWORD,
    pub flags: DWORD,
    pub time: DWORD,
    pub dwExtraInfo: usize,
}

#[repr(C)]
pub struct SHFILEINFOW {
    pub hIcon: HICON,
    pub iIcon: i32,
    pub dwAttributes: DWORD,
    pub szDisplayName: [u16; 260],
    pub szTypeName: [u16; 80],
}

#[repr(C)]
pub struct MONITORINFO {
    pub cbSize: DWORD,
    pub rcMonitor: RECT,
    pub rcWork: RECT,
    pub dwFlags: DWORD,
}

#[repr(C)]
pub struct MONITORINFOEXW {
    pub info: MONITORINFO,
    pub szDevice: [u16; 32],
}

/// What the platform says about a display device, or a monitor on one.
#[repr(C)]
pub struct DISPLAY_DEVICEW {
    pub cb: DWORD,
    pub DeviceName: [u16; 32],
    pub DeviceString: [u16; 128],
    pub StateFlags: DWORD,
    /// For a monitor asked with [`EDD_GET_DEVICE_INTERFACE_NAME`], its device interface path.
    pub DeviceID: [u16; 128],
    pub DeviceKey: [u16; 128],
}

const _: () = assert!(core::mem::size_of::<MONITORINFOEXW>() == 104);
const _: () = assert!(core::mem::offset_of!(MONITORINFOEXW, szDevice) == 40);
const _: () = assert!(core::mem::size_of::<DISPLAY_DEVICEW>() == 840);
const _: () = assert!(core::mem::offset_of!(DISPLAY_DEVICEW, StateFlags) == 324);
const _: () = assert!(core::mem::offset_of!(DISPLAY_DEVICEW, DeviceID) == 328);

/// The platform's own identifier, as the shell carries it.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct GUID {
    pub Data1: u32,
    pub Data2: u16,
    pub Data3: u16,
    pub Data4: [u8; 8],
}

/// `hbmMask` must precede `hbmColor` (`WinUser.h`); swapping them renders alpha bits as a 1-bit mask.
#[repr(C)]
pub struct ICONINFO {
    pub fIcon: BOOL,
    pub xHotspot: DWORD,
    pub yHotspot: DWORD,
    pub hbmMask: HICON,
    pub hbmColor: HICON,
}

#[repr(C)]
pub struct NOTIFYICONDATAW {
    pub cbSize: DWORD,
    pub hWnd: HWND,
    pub uID: UINT,
    pub uFlags: UINT,
    pub uCallbackMessage: UINT,
    pub hIcon: HICON,
    pub szTip: [u16; 128],
    pub dwState: DWORD,
    pub dwStateMask: DWORD,
    pub szInfo: [u16; 256],
    pub uVersion: UINT,
    pub szInfoTitle: [u16; 64],
    pub dwInfoFlags: DWORD,
    pub guidItem: GUID,
    pub hBalloonIcon: HICON,
}

const _: () = assert!(core::mem::size_of::<NOTIFYICONDATAW>() == 976);
const _: () = assert!(core::mem::offset_of!(NOTIFYICONDATAW, hWnd) == 8);
const _: () = assert!(core::mem::offset_of!(NOTIFYICONDATAW, szTip) == 40);
const _: () = assert!(core::mem::offset_of!(NOTIFYICONDATAW, szInfo) == 304);
const _: () = assert!(core::mem::offset_of!(NOTIFYICONDATAW, szInfoTitle) == 820);
const _: () = assert!(core::mem::offset_of!(NOTIFYICONDATAW, guidItem) == 952);
const _: () = assert!(core::mem::size_of::<ICONINFO>() == 32);
const _: () = assert!(core::mem::offset_of!(ICONINFO, hbmMask) == 16);
const _: () = assert!(core::mem::offset_of!(ICONINFO, hbmColor) == 24);
const _: () = assert!(core::mem::size_of::<GUID>() == 16);

#[repr(C)]
pub struct BitmapInfoHeader {
    pub size: u32,
    pub width: i32,
    pub height: i32,
    pub planes: u16,
    pub bits: u16,
    pub compression: u32,
    pub image_size: u32,
    pub x_pixels_per_meter: i32,
    pub y_pixels_per_meter: i32,
    pub colors_used: u32,
    pub colors_important: u32,
}

/// The bitmap's information: the header, and the room for the colours.
#[repr(C)]
pub struct BitmapInfo {
    pub header: BitmapInfoHeader,
    pub colors: [u32; 1],
}

/// The size of a surface, in pixels.
#[repr(C)]
pub struct Size {
    pub width: i32,
    pub height: i32,
}

/// The blend the compositor uses for a layered window.
#[repr(C)]
pub struct BlendFunction {
    pub operation: u8,
    pub flags: u8,
    pub constant_alpha: u8,
    pub alpha_format: u8,
}

// --- the constants the launcher uses -----------------------------------------

pub const WS_POPUP: u32 = 0x8000_0000;
pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
pub const WS_EX_TOPMOST: u32 = 0x0000_0008;
pub const CS_VREDRAW: u32 = 0x0001;
pub const CS_HREDRAW: u32 = 0x0002;

pub const ERROR_CLASS_ALREADY_EXISTS: u32 = 1410;
pub const ERROR_ALREADY_EXISTS: DWORD = 183;
pub const CS_DROPSHADOW: u32 = 0x0002_0000;

pub const SW_HIDE: i32 = 0;
pub const SW_SHOWNOACTIVATE: i32 = 4;

pub const WM_DESTROY: UINT = 0x0002;
pub const WM_SIZE: UINT = 0x0005;
pub const WM_PAINT: UINT = 0x000F;
pub const WM_CLOSE: UINT = 0x0010;
pub const WM_ERASEBKGND: UINT = 0x0014;
pub const WM_TIMER: UINT = 0x0113;
/// Posted to the message queue, so handled in the pump rather than `wnd_proc`.
pub const WM_HOTKEY: UINT = 0x0312;
pub const WM_KEYDOWN: UINT = 0x0100;
pub const WM_KEYUP: UINT = 0x0101;
pub const WM_CHAR: UINT = 0x0102;
pub const WM_SYSKEYDOWN: UINT = 0x0104;
pub const WM_SYSKEYUP: UINT = 0x0105;
pub const WM_ACTIVATEAPP: UINT = 0x001C;
pub const WM_APP: UINT = 0x8000;
pub const WM_LBUTTONDOWN: UINT = 0x0201;
pub const WM_MOUSEMOVE: UINT = 0x0200;
pub const WM_MOUSEWHEEL: UINT = 0x020A;
pub const WHEEL_DELTA: i32 = 120;
pub const CS_DBLCLKS: u32 = 0x0008;
pub const WM_LBUTTONUP: UINT = 0x0202;
pub const WM_LBUTTONDBLCLK: UINT = 0x0203;
pub const WM_RBUTTONUP: UINT = 0x0205;
pub const WM_CONTEXTMENU: UINT = 0x007B;
pub const WM_NULL: UINT = 0x0000;
#[cfg(test)]
pub const WM_QUIT: UINT = 0x0012;
pub const WM_NCHITTEST: UINT = 0x0084;
pub const WM_NCLBUTTONDBLCLK: UINT = 0x00A3;
pub const WM_SETCURSOR: UINT = 0x0020;
pub const WM_ENTERSIZEMOVE: UINT = 0x0231;
pub const WM_EXITSIZEMOVE: UINT = 0x0232;
pub const WM_DPICHANGED: UINT = 0x02E0;
pub const WM_DROPFILES: UINT = 0x0233;
pub const WM_COPYDATA: UINT = 0x004A;
pub const SMTO_ABORTIFHUNG: UINT = 0x0002;
pub const HTCAPTION: LRESULT = 2;
pub const IDC_SIZEALL: *const u16 = 32646 as *const u16;
pub const IDC_IBEAM: *const u16 = 32513 as *const u16;
pub const IDC_SIZEWE: *const u16 = 32644 as *const u16;
pub const IDC_SIZENS: *const u16 = 32645 as *const u16;
pub const MK_LBUTTON: usize = 0x0001;
pub const MK_CONTROL: usize = 0x0008;
pub const EDD_GET_DEVICE_INTERFACE_NAME: DWORD = 0x0000_0001;
pub const DISPLAY_DEVICE_ACTIVE: DWORD = 0x0000_0001;
pub const SRCCOPY: u32 = 0x00CC_0020;
pub const COLORONCOLOR: i32 = 3;

pub const NIM_ADD: DWORD = 0x0000_0000;
pub const NIM_MODIFY: DWORD = 0x0000_0001;
pub const NIM_DELETE: DWORD = 0x0000_0002;
pub const NIM_SETVERSION: DWORD = 0x0000_0004;

pub const NIF_MESSAGE: UINT = 0x0000_0001;
pub const NIF_ICON: UINT = 0x0000_0002;
pub const NIF_TIP: UINT = 0x0000_0004;

/// Delivers mouse message in `lParam` and icon coordinates in `wParam`.
pub const NOTIFYICON_VERSION_4: UINT = 4;

pub const MF_STRING: UINT = 0x0000_0000;
pub const MF_GRAYED: UINT = 0x0000_0001;
pub const MF_DISABLED: UINT = 0x0000_0002;
#[cfg(test)]
pub const MF_BYPOSITION: UINT = 0x0000_0400;
pub const TPM_RIGHTBUTTON: UINT = 0x0000_0002;
pub const TPM_RETURNCMD: UINT = 0x0100;
pub const TPM_NONOTIFY: UINT = 0x0080;

pub const SM_CXSMICON: i32 = 49;

pub const VK_BACK: u32 = 0x08;
pub const VK_TAB: u32 = 0x09;
pub const VK_RETURN: u32 = 0x0D;
pub const VK_SHIFT: u32 = 0x10;
pub const VK_CONTROL: u32 = 0x11;
pub const VK_MENU: u32 = 0x12;
pub const VK_PRIOR: u32 = 0x21;
pub const VK_NEXT: u32 = 0x22;
pub const VK_END: u32 = 0x23;
pub const VK_HOME: u32 = 0x24;
pub const VK_LEFT: u32 = 0x25;
pub const VK_UP: u32 = 0x26;
pub const VK_RIGHT: u32 = 0x27;
pub const VK_DOWN: u32 = 0x28;
pub const VK_ESCAPE: u32 = 0x1B;
/// F1: the help key on every keyboard.
pub const VK_F1: u32 = 0x70;
/// F5: refresh diagnostics in the settings panel.
pub const VK_F5: u32 = 0x74;
pub const VK_OEM_COMMA: u32 = 0xBC;
/// `+/=` key (main keyboard, `Ctrl++` / `Ctrl+=` zoom in).
pub const VK_OEM_PLUS: u32 = 0xBB;
/// `-/_` key (main keyboard, `Ctrl+-` zoom out).
pub const VK_OEM_MINUS: u32 = 0xBD;
/// Numpad `0` (`Ctrl+0` zoom reset).
pub const VK_NUMPAD0: u32 = 0x60;
/// Numpad `+` (`Ctrl+Numpad+` zoom in).
pub const VK_ADD: u32 = 0x6B;
/// Numpad `-` (`Ctrl+Numpad-` zoom out).
pub const VK_SUBTRACT: u32 = 0x6D;
pub const VK_DELETE: u32 = 0x2E;
pub const VK_LCONTROL: u32 = 0xA2;
pub const VK_RCONTROL: u32 = 0xA3;
pub const VK_LSHIFT: u32 = 0xA0;
pub const VK_RSHIFT: u32 = 0xA1;
pub const VK_LMENU: u32 = 0xA4;
pub const VK_RMENU: u32 = 0xA5;

pub const SWP_NOMOVE: UINT = 0x0002;
pub const SWP_NOACTIVATE: UINT = 0x0010;

pub const HWND_TOPMOST: HWND = -1isize as HWND;

/// The window's own data: the pointer the launcher keeps there.
pub const GWL_USERDATA: i32 = -21;

pub const TRANSPARENT: i32 = 1;
pub const CLEARTYPE_QUALITY: u8 = 5;

pub const DEFAULT_CHARSET: u8 = 1;
pub const OUT_DEFAULT_PRECIS: u8 = 0;
pub const CLIP_DEFAULT_PRECIS: u8 = 0;
pub const DEFAULT_PITCH: u8 = 0;
pub const FF_DONTCARE: u8 = 0;
pub const FW_NORMAL: i32 = 400;
pub const FW_SEMIBOLD: i32 = 600;

pub const SM_CXSCREEN: i32 = 0;
pub const SM_CYSCREEN: i32 = 1;

pub const DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2: DPI_AWARENESS_CONTEXT = -4;
pub const MONITOR_DEFAULTTONEAREST: DWORD = 0x0000_0002;

pub const WH_KEYBOARD_LL: i32 = 13;
pub const HC_ACTION: i32 = 0;

pub const SHGFI_ICON: u32 = 0x0000_0100;
pub const SHGFI_SMALLICON: u32 = 0x0000_0001;
pub const SHGFI_USEFILEATTRIBUTES: u32 = 0x0000_0010;

pub const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x0000_0010;
pub const INVALID_FILE_ATTRIBUTES: u32 = u32::MAX;
pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;

pub const OBJ_FONT: UINT = 6;
pub const DIB_RGB_COLORS: u32 = 0;
pub const BI_RGB: u32 = 0;
pub const DI_NORMAL: u32 = 0x0003;

pub const DWMWA_WINDOW_CORNER_PREFERENCE: u32 = 33;
pub const DWMWA_SYSTEM_BACKDROP_TYPE: u32 = 38;
pub const DWMWA_CLOAKED: u32 = 14;
pub const DWMWA_EXTENDED_FRAME_BOUNDS: u32 = 9;

pub const DWMSBT_AUTO: i32 = 0;
pub const DWMSBT_NONE: i32 = 1;
pub const DWMSBT_MAIN_WINDOW: i32 = 2;
pub const DWMSBT_TRANSIENT_WINDOW: i32 = 3;
pub const DWMSBT_TABBED_WINDOW: i32 = 4;
pub const DWMWCP_DONOTROUND: i32 = 1;
pub const DWMWCP_ROUND: i32 = 2;

/// Hit-test result for the client area of a window.
pub const HTCLIENT: LRESULT = 1;
/// System requests cancellation of any active modal capture/drag.
pub const WM_CANCELMODE: UINT = 0x001F;
/// Window lost mouse capture to another window.
pub const WM_CAPTURECHANGED: UINT = 0x0215;
/// Pointer left the client area (requested via `TrackMouseEvent`).
pub const WM_MOUSELEAVE: UINT = 0x02A3;
/// `NOTIFYICON_VERSION_4` left-click selection message (`WM_USER + 0`).
pub const NIN_SELECT: UINT = 0x0400;
/// `NOTIFYICON_VERSION_4` keyboard activation message (`WM_USER + 1`).
pub const NIN_KEYSELECT: UINT = 0x0401;
/// `TrackMouseEvent` flag requesting `WM_MOUSELEAVE`.
pub const TME_LEAVE: DWORD = 0x0000_0002;

#[repr(C)]
pub struct TRACKMOUSEEVENT {
    pub cbSize: DWORD,
    pub dwFlags: DWORD,
    pub hwndTrack: HWND,
    pub dwHoverTime: DWORD,
}

/// Payload descriptor for `WM_COPYDATA`.
#[repr(C)]
pub struct COPYDATASTRUCT {
    pub dwData: usize,
    pub cbData: DWORD,
    pub lpData: *mut c_void,
}

/// The accent policy that asks for the blur behind the window.
#[repr(C)]
pub struct AccentPolicy {
    pub accent_state: u32,
    pub accent_flags: u32,
    pub gradient_color: u32,
    pub animation_id: u32,
}

/// No backdrop at all: the accent is off.
pub const ACCENT_ENABLE_NONE: u32 = 0;
/// The blurred backdrop: Win11's host backdrop, and the Win10 blur.
pub const ACCENT_ENABLE_BLURBEHIND: u32 = 3;
pub const ACCENT_ENABLE_HOSTBACKDROP: u32 = 5;
/// The accent is drawn over the whole window, borders included.
pub const ACCENT_FLAG_DRAW_ALL_BORDERS: u32 = 2;

#[repr(C)]
pub struct WindowCompositionAttributeData {
    pub attribute: u32,
    pub data: *mut c_void,
    pub size_of_data: usize,
}

pub const WCA_ACCENT_POLICY: u32 = 19;

pub type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttributeData) -> BOOL;

// --- the calls ---------------------------------------------------------------

#[link(name = "user32")]
unsafe extern "system" {
    pub fn RegisterClassExW(lpwcx: *const WNDCLASSEXW) -> u16;

    /// Loads a cursor. With a null instance and an `IDC_*` resource the result is a shared system cursor: it is never destroyed by the caller.
    pub fn LoadCursorW(hInstance: HINSTANCE, lpCursorName: *const u16) -> HANDLE;

    pub fn CreateWindowExW(
        dwExStyle: DWORD,
        lpClassName: *const u16,
        lpWindowName: *const u16,
        dwStyle: DWORD,
        x: i32,
        y: i32,
        nWidth: i32,
        nHeight: i32,
        hWndParent: HWND,
        hMenu: HMENU,
        hInstance: HINSTANCE,
        lpParam: *mut c_void,
    ) -> HWND;

    pub fn DefWindowProcW(hWnd: HWND, Msg: UINT, wParam: WPARAM, lParam: LPARAM) -> LRESULT;

    pub fn DestroyWindow(hWnd: HWND) -> BOOL;

    pub fn ShowWindow(hWnd: HWND, nCmdShow: i32) -> BOOL;

    pub fn UpdateWindow(hWnd: HWND) -> BOOL;

    pub fn SetForegroundWindow(hWnd: HWND) -> BOOL;

    pub fn SetFocus(hWnd: HWND) -> HWND;

    pub fn GetForegroundWindow() -> HWND;
    pub fn GetWindowThreadProcessId(hWnd: HWND, lpdwProcessId: *mut DWORD) -> DWORD;
    pub fn AttachThreadInput(idAttach: DWORD, idAttachTo: DWORD, fAttach: BOOL) -> BOOL;
    pub fn BringWindowToTop(hWnd: HWND) -> BOOL;
    pub fn FindWindowW(lpClassName: *const u16, lpWindowName: *const u16) -> HWND;

    pub fn SetWindowPos(
        hWnd: HWND,
        hWndInsertAfter: HWND,
        X: i32,
        Y: i32,
        cx: i32,
        cy: i32,
        uFlags: UINT,
    ) -> BOOL;

    pub fn GetMessageW(
        lpMsg: *mut MSG,
        hWnd: HWND,
        wMsgFilterMin: UINT,
        wMsgFilterMax: UINT,
    ) -> BOOL;

    pub fn TranslateMessage(lpMsg: *const MSG) -> BOOL;

    pub fn DispatchMessageW(lpMsg: *const MSG) -> LRESULT;

    pub fn PostQuitMessage(nExitCode: i32);

    pub fn PostMessageW(hWnd: HWND, Msg: UINT, wParam: WPARAM, lParam: LPARAM) -> BOOL;

    /// Send a synchronous message with a bounded timeout (used for `WM_COPYDATA`).
    pub fn SendMessageTimeoutW(
        hWnd: HWND,
        Msg: UINT,
        wParam: WPARAM,
        lParam: LPARAM,
        fuFlags: UINT,
        uTimeout: UINT,
        lpdwResult: *mut usize,
    ) -> LRESULT;

    pub fn RegisterHotKey(hWnd: HWND, id: i32, fsModifiers: UINT, vk: UINT) -> BOOL;
    pub fn UnregisterHotKey(hWnd: HWND, id: i32) -> BOOL;

    pub fn GetWindowLongPtrW(hWnd: HWND, nIndex: i32) -> isize;

    pub fn SetWindowLongPtrW(hWnd: HWND, nIndex: i32, dwNewLong: isize) -> isize;

    pub fn GetSystemMetrics(nIndex: i32) -> i32;

    pub fn SetCapture(hWnd: HWND) -> HWND;
    pub fn ReleaseCapture() -> BOOL;
    pub fn CreateIconFromResourceEx(
        presbits: *const u8,
        dwResSize: u32,
        fIcon: BOOL,
        dwVer: u32,
        cxDesired: i32,
        cyDesired: i32,
        flags: UINT,
    ) -> HICON;

    pub fn SetProcessDpiAwarenessContext(value: DPI_AWARENESS_CONTEXT) -> BOOL;
    pub fn SetProcessDPIAware() -> BOOL;

    /// The scale of the monitor the window is on, in dots per inch.
    pub fn GetDpiForWindow(hwnd: HWND) -> UINT;

    /// Where the pointer is.
    pub fn GetCursorPos(lpPoint: *mut POINT) -> BOOL;

    /// The monitor that has the point.
    pub fn MonitorFromPoint(pt: POINT, dwFlags: DWORD) -> HMONITOR;

    /// The monitor the window is on.
    pub fn MonitorFromWindow(hwnd: HWND, dwFlags: DWORD) -> HMONITOR;

    /// What the platform says about a monitor.
    pub fn GetMonitorInfoW(hMonitor: HMONITOR, lpmi: *mut MONITORINFO) -> BOOL;

    /// The display devices, or the monitors of one when it is named.
    pub fn EnumDisplayDevicesW(
        lpDevice: *const u16,
        iDevNum: DWORD,
        lpDisplayDevice: *mut DISPLAY_DEVICEW,
        dwFlags: DWORD,
    ) -> BOOL;

    /// Show a cursor.
    pub fn SetCursor(hCursor: HANDLE) -> HANDLE;

    pub fn SetTimer(hWnd: HWND, nIDEvent: usize, uElapse: u32, lpTimerFunc: *mut c_void) -> usize;

    pub fn KillTimer(hWnd: HWND, uIDEvent: usize) -> i32;

    pub fn BeginPaint(hWnd: HWND, lpPs: *mut PAINTSTRUCT) -> HDC;

    pub fn EndPaint(hWnd: HWND, lpPs: *const PAINTSTRUCT) -> BOOL;

    pub fn FillRect(hdc: HDC, lpRect: *const RECT, hBrush: HBRUSH) -> i32;

    pub fn FrameRect(hdc: HDC, lpRect: *const RECT, hBrush: HBRUSH) -> i32;

    pub fn DrawTextW(
        hdc: HDC,
        lpchText: *const u16,
        cchText: i32,
        lpRect: *mut RECT,
        uFormat: UINT,
    ) -> i32;

    pub fn ExtTextOutW(
        hdc: HDC,
        x: i32,
        y: i32,
        options: UINT,
        lprect: *const RECT,
        lpString: *const u16,
        c: UINT,
        lpDx: *const i32,
    ) -> BOOL;

    pub fn DrawIconEx(
        hdc: HDC,
        xLeft: i32,
        yTop: i32,
        hIcon: HICON,
        cxWidth: i32,
        cyWidth: i32,
        istepIfAniCur: UINT,
        hbrFlickerFreeDraw: HBRUSH,
        diFlags: UINT,
    ) -> BOOL;

    pub fn DestroyIcon(hIcon: HICON) -> BOOL;

    /// Exported by `user32.dll` (not `gdi32.dll`).
    pub fn CreateIconIndirect(piconinfo: *const ICONINFO) -> HICON;

    pub fn SetWindowRgn(hWnd: HWND, hRgn: HRGN, bRedraw: BOOL) -> i32;

    pub fn SetWindowsHookExW(
        idHook: i32,
        lpfn: Option<unsafe extern "system" fn(i32, WPARAM, LPARAM) -> LRESULT>,
        hMod: HINSTANCE,
        dwThreadId: DWORD,
    ) -> HHOOK;

    pub fn CallNextHookEx(hhk: HHOOK, nCode: i32, wParam: WPARAM, lParam: LPARAM) -> LRESULT;

    pub fn UnhookWindowsHookEx(hhk: HHOOK) -> BOOL;

    /// The state of a key, as the system's own view of the keyboard has it.
    pub fn GetKeyState(vKey: i32) -> i16;
    /// Whether the window is on the screen.
    pub fn IsWindowVisible(hWnd: HWND) -> BOOL;
    /// Mark the window as needing to be painted again.
    pub fn InvalidateRect(hWnd: HWND, lpRect: *const RECT, bErase: BOOL) -> BOOL;
    /// The window's own rectangle, in the process's own coordinates.
    pub fn GetWindowRect(hWnd: HWND, lpRect: *mut RECT) -> BOOL;
    pub fn GetDC(hWnd: HWND) -> HDC;
    /// Give the context back.
    pub fn ReleaseDC(hWnd: HWND, hDC: HDC) -> i32;
    /// Put the window's own pixels on the screen.
    pub fn UpdateLayeredWindow(
        hWnd: HWND,
        hdcDst: HDC,
        pptDst: *const POINT,
        psize: *const Size,
        hdcSrc: HDC,
        pptSrc: *const POINT,
        crKey: u32,
        pblend: *const BlendFunction,
        dwFlags: u32,
    ) -> BOOL;
    /// The clipboard, opened for the caller.
    pub fn OpenClipboard(hWndNewOwner: HWND) -> i32;
    /// Take everything the clipboard holds.
    pub fn EmptyClipboard() -> i32;
    /// Give the clipboard back.
    pub fn CloseClipboard() -> i32;
    /// Put data in the clipboard, which takes it over.
    pub fn SetClipboardData(uFormat: u32, hMem: HANDLE) -> HANDLE;
    /// What the clipboard holds.
    pub fn GetClipboardData(uFormat: u32) -> HANDLE;
    /// The window station of the process.
    pub fn GetProcessWindowStation() -> *mut c_void;
    /// What the platform says about an object of the user's session.
    pub fn GetUserObjectInformationW(
        hObj: *mut c_void,
        nIndex: i32,
        pvInfo: *mut c_void,
        nLength: u32,
        lpnLengthNeeded: *mut u32,
    ) -> i32;

    pub fn RegisterWindowMessageW(lpString: *const u16) -> UINT;
    pub fn CreatePopupMenu() -> HMENU;
    pub fn AppendMenuW(hMenu: HMENU, uFlags: UINT, uIDNewItem: usize, lpString: *const u16)
    -> BOOL;
    pub fn TrackPopupMenu(
        hMenu: HMENU,
        uFlags: UINT,
        x: i32,
        y: i32,
        nReserved: i32,
        hWnd: HWND,
        lpRect: *const RECT,
    ) -> UINT;
    /// Give the menu back.
    pub fn DestroyMenu(hMenu: HMENU) -> BOOL;
    /// Request `WM_MOUSELEAVE` notifications when the pointer leaves the window.
    pub fn TrackMouseEvent(lpEventTrack: *mut TRACKMOUSEEVENT) -> BOOL;
}

#[cfg(test)]
#[link(name = "user32")]
unsafe extern "system" {
    pub fn GetClassInfoExW(
        hInstance: HINSTANCE,
        lpszClass: *const u16,
        lpwcx: *mut WNDCLASSEXW,
    ) -> BOOL;

    /// Hand a message to a window's procedure, and take its answer.
    pub fn SendMessageW(hWnd: HWND, Msg: UINT, wParam: WPARAM, lParam: LPARAM) -> LRESULT;

    /// How many items the menu holds.
    pub fn GetMenuItemCount(hMenu: HMENU) -> i32;
    /// The word of one item, read into the caller's buffer.
    pub fn GetMenuStringW(
        hMenu: HMENU,
        uIDItem: UINT,
        lpString: *mut u16,
        cchMax: i32,
        flags: UINT,
    ) -> i32;
    /// The state of one item: the flags it was given, as the menu holds them.
    pub fn GetMenuState(hMenu: HMENU, uId: UINT, uFlags: UINT) -> UINT;
}

pub const DC_BRUSH: i32 = 18;
/// The pen that draws nothing: a rounded fill's outline is the fill's own.
pub const NULL_PEN: i32 = 8;

#[link(name = "gdi32")]
unsafe extern "system" {
    pub fn GetStockObject(i: i32) -> HBRUSH;

    pub fn SetDCBrushColor(hdc: HDC, color: u32) -> u32;

    pub fn GetTextExtentPoint32W(hdc: HDC, lpString: *const u16, c: i32, pSize: *mut POINT)
    -> BOOL;

    pub fn SetBkMode(hdc: HDC, mode: i32) -> i32;

    pub fn SetTextColor(hdc: HDC, color: u32) -> u32;

    pub fn CreateFontW(
        nHeight: i32,
        nWidth: i32,
        nEscapement: i32,
        nOrientation: i32,
        fnWeight: i32,
        fdwItalic: DWORD,
        fdwUnderline: DWORD,
        fdwStrikeOut: DWORD,
        fdwCharSet: DWORD,
        fdwOutputPrecision: DWORD,
        fdwClipPrecision: DWORD,
        fdwQuality: DWORD,
        fdwPitchAndFamily: DWORD,
        lpszFace: *const u16,
    ) -> HFONT;

    pub fn SelectObject(hdc: HDC, h: HANDLE) -> HANDLE;

    pub fn DeleteObject(ho: HANDLE) -> BOOL;

    /// A rectangle with rounded corners, filled with the context's brush and outlined with its pen.
    pub fn RoundRect(
        hdc: HDC,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        ellipse_width: i32,
        ellipse_height: i32,
    ) -> BOOL;

    /// The object of a kind that the context has selected.
    pub fn GetCurrentObject(hdc: HDC, iType: UINT) -> HANDLE;

    pub fn CreateRoundRectRgn(
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        widthEllipse: i32,
        heightEllipse: i32,
    ) -> HRGN;

    /// A context that draws into a bitmap of the window's own.
    pub fn CreateCompatibleDC(hdc: HDC) -> HDC;
    /// Give the context back.
    pub fn DeleteDC(hdc: HDC) -> BOOL;
    /// A bitmap the context can draw into, with the pixels of the panel.
    pub fn CreateDIBSection(
        hdc: HDC,
        pbmi: *const BitmapInfo,
        usage: u32,
        ppvBits: *mut *mut c_void,
        hSection: HANDLE,
        offset: u32,
    ) -> HANDLE;
    /// The face of the font the context has selected.
    pub fn GetTextFaceW(hdc: HDC, cFace: i32, lpszFace: *mut u16) -> i32;
    /// Set bitmap stretching mode for a device context.
    pub fn SetStretchBltMode(hdc: HDC, mode: i32) -> i32;
    /// Copy a color rectangle from source DC into destination DC, scaling to fit.
    pub fn StretchBlt(
        hdcDest: HDC,
        xDest: i32,
        yDest: i32,
        wDest: i32,
        hDest: i32,
        hdcSrc: HDC,
        xSrc: i32,
        ySrc: i32,
        wSrc: i32,
        hSrc: i32,
        rop: u32,
    ) -> BOOL;
    /// Blit top-down 32-bit `0xAARRGGBB` pixels directly onto `hdc`.
    pub fn SetDIBitsToDevice(
        hdc: HDC,
        xDest: i32,
        yDest: i32,
        w: u32,
        h: u32,
        xSrc: i32,
        ySrc: i32,
        StartScan: u32,
        cLines: u32,
        lpvBits: *const c_void,
        lpbmi: *const BitmapInfo,
        ColorUse: u32,
    ) -> i32;

    pub fn CreateBitmap(
        nWidth: i32,
        nHeight: i32,
        nPlanes: u32,
        nBitsPerPixel: u32,
        lpBits: *const c_void,
    ) -> HBITMAP;
}

unsafe extern "system" {
    pub fn GetModuleHandleW(lpModuleName: *const u16) -> HINSTANCE;
    pub fn GetProcAddress(hModule: HINSTANCE, lpProcName: *const u8) -> *mut c_void;
    pub fn GetTickCount64() -> u64;

    pub fn Sleep(dwMilliseconds: u32);
    pub fn GetLastError() -> DWORD;
    pub fn SetLastError(code: DWORD) -> DWORD;

    /// The size of a block of the global memory.
    pub fn GlobalSize(hMem: HANDLE) -> usize;
    /// A block of the global memory, moveable so that it can be given away.
    pub fn GlobalAlloc(uFlags: u32, dwBytes: usize) -> HANDLE;
    /// The block's bytes, locked for reading or writing.
    pub fn GlobalLock(hMem: HANDLE) -> *mut c_void;
    /// Give the block back, unlocked.
    pub fn GlobalUnlock(hMem: HANDLE) -> i32;
    /// Give the block back to the memory.
    pub fn GlobalFree(hMem: HANDLE) -> HANDLE;
}

/// The last error of a call that succeeded.
pub const ERROR_SUCCESS: DWORD = 0;

#[link(name = "dwmapi")]
unsafe extern "system" {
    pub fn DwmGetWindowAttribute(
        hwnd: HWND,
        dwAttribute: u32,
        pvAttribute: *mut c_void,
        cbAttribute: u32,
    ) -> i32;
    pub fn DwmSetWindowAttribute(
        hwnd: HWND,
        dwAttribute: u32,
        pvAttribute: *const c_void,
        cbAttribute: u32,
    ) -> i32;
    /// Margins of `-1` extend the glass frame across the client area so DWM composes backdrops.
    pub fn DwmExtendFrameIntoClientArea(hwnd: HWND, pMargrins: *const MARGINS) -> i32;
}

/// The margins the frame is extended by, in pixels.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MARGINS {
    pub cx_left_width: i32,
    pub cy_top_height: i32,
    pub cx_right_width: i32,
    pub cy_bottom_height: i32,
}

#[link(name = "shell32")]
unsafe extern "system" {
    /// Returns `> 32` on success.
    pub fn ShellExecuteW(
        hwnd: HWND,
        lpOperation: *const u16,
        lpFile: *const u16,
        lpParameters: *const u16,
        lpDirectory: *const u16,
        nShowCmd: i32,
    ) -> isize;
    /// With `SHGFI_ICON`, caller must free the returned icon via `DestroyIcon`.
    pub fn SHGetFileInfoW(
        pszPath: *const u16,
        dwFileAttributes: DWORD,
        psfi: *mut SHFILEINFOW,
        cbFileInfo: UINT,
        uFlags: UINT,
    ) -> u32;

    pub fn Shell_NotifyIconW(dwMessage: DWORD, pnid: *const NOTIFYICONDATAW) -> BOOL;

    /// Register or unregister whether the window accepts dropped files.
    pub fn DragAcceptFiles(hWnd: HWND, fAccept: BOOL);

    /// Query a dropped file path from an `HDROP` handle.
    pub fn DragQueryFileW(hDrop: HDROP, iFile: UINT, lpszFile: *mut u16, cch: UINT) -> UINT;

    /// Release the memory allocated by the system for an `HDROP` handle.
    pub fn DragFinish(hDrop: HDROP);
}

#[link(name = "kernel32")]
unsafe extern "system" {
    pub fn CreateMutexW(
        lpMutexAttributes: *const c_void,
        bInitialOwner: BOOL,
        lpName: *const u16,
    ) -> HANDLE;

    pub fn GetFileAttributesW(lpFileName: *const u16) -> DWORD;
    pub fn GetCurrentThreadId() -> DWORD;
    #[cfg(test)]
    pub fn GetConsoleWindow() -> HWND;
    #[cfg(test)]
    pub fn GetConsoleProcessList(lpdwProcessList: *mut DWORD, dwProcessCount: DWORD) -> DWORD;
    pub fn CloseHandle(hObject: HANDLE) -> BOOL;
}

/// The null device is opened for writing, by every one.
#[cfg(test)]
pub const GENERIC_WRITE: DWORD = 0x8000_0000;
/// The null device is opened for sharing, with every one.
#[cfg(test)]
pub const FILE_SHARE_ALL: DWORD = 0x3;
/// The null device is opened as the thing it already is.
#[cfg(test)]
pub const OPEN_EXISTING: DWORD = 3;
/// The standard output, as the platform numbers it.
#[cfg(test)]
pub const STD_OUTPUT_HANDLE: DWORD = 0xFFFF_FFF5;
/// The standard error, as the platform numbers it.
#[cfg(test)]
pub const STD_ERROR_HANDLE: DWORD = 0xFFFF_FFF4;
/// The standard arrow, `MAKEINTRESOURCE(32512)`: a resource id carried in a pointer-sized argument.
pub const IDC_ARROW: *const u16 = 32512 as *const u16;
/// The handle no call answers with on success.
#[cfg(test)]
pub const INVALID_HANDLE_VALUE: HANDLE = -1isize as HANDLE;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_messages_are_the_platform_s_own() {
        assert_eq!(WM_TIMER, 0x0113, "the clock is the platform's");
        assert_eq!(WM_SIZE, 0x0005);
        assert_eq!(WM_PAINT, 0x000F);
        assert_eq!(WM_CLOSE, 0x0010);
        assert_eq!(WM_ERASEBKGND, 0x0014);
        assert_eq!(WM_DESTROY, 0x0002);
        assert_eq!(WM_KEYDOWN, 0x0100);
        assert_eq!(WM_KEYUP, 0x0101);
        assert_eq!(WM_CHAR, 0x0102);
        assert_eq!(WM_SYSKEYDOWN, 0x0104);
        assert_eq!(WM_SYSKEYUP, 0x0105);
        assert_eq!(WM_ACTIVATEAPP, 0x001C);
        assert_eq!(WM_APP, 0x8000);
        assert_eq!(WM_LBUTTONDOWN, 0x0201, "the pointer's press");
        assert_eq!(WM_MOUSEWHEEL, 0x020A, "the wheel");
        assert_eq!(WHEEL_DELTA, 120, "one notch of the wheel");
    }

    #[test]
    fn the_keys_are_the_platform_s_own() {
        assert_eq!(VK_BACK, 0x08);
        assert_eq!(VK_TAB, 0x09);
        assert_eq!(VK_RETURN, 0x0D);
        assert_eq!(VK_CONTROL, 0x11);
        assert_eq!(VK_PRIOR, 0x21);
        assert_eq!(VK_NEXT, 0x22);
        assert_eq!(VK_END, 0x23);
        assert_eq!(VK_HOME, 0x24);
        assert_eq!(VK_LEFT, 0x25);
        assert_eq!(VK_UP, 0x26);
        assert_eq!(VK_RIGHT, 0x27);
        assert_eq!(VK_DOWN, 0x28);
        assert_eq!(VK_ESCAPE, 0x1B);
        assert_eq!(VK_F1, 0x70);
        assert_eq!(VK_DELETE, 0x2E);
        assert_eq!(VK_SHIFT, 0x10);
        assert_eq!(VK_MENU, 0x12);
        assert_eq!(VK_LSHIFT, 0xA0);
        assert_eq!(VK_RSHIFT, 0xA1);
        assert_eq!(VK_LCONTROL, 0xA2);
        assert_eq!(VK_RCONTROL, 0xA3);
        assert_eq!(VK_LMENU, 0xA4);
        assert_eq!(VK_RMENU, 0xA5);
        assert_eq!(WM_HOTKEY, 0x0312);
    }

    #[test]
    fn the_styles_are_the_platform_s_own() {
        assert_eq!(WS_POPUP, 0x8000_0000);
        assert_eq!(WS_EX_TOOLWINDOW, 0x0000_0080);
        assert_eq!(WS_EX_TOPMOST, 0x0000_0008);
        assert_eq!(CS_VREDRAW, 0x0001);
        assert_eq!(CS_HREDRAW, 0x0002);
        assert_eq!(CS_DROPSHADOW, 0x0002_0000);
        assert_eq!(CS_DBLCLKS, 0x0008);
        assert_eq!(SW_HIDE, 0);
        assert_eq!(SW_SHOWNOACTIVATE, 4);
        assert_eq!(SWP_NOMOVE, 0x0002);
        assert_eq!(SWP_NOACTIVATE, 0x0010);
        assert_eq!(GWL_USERDATA, -21);
    }

    #[test]
    fn the_console_numbers_are_the_platform_s_own() {
        assert_eq!(OBJ_FONT, 6);
        assert_eq!(STD_OUTPUT_HANDLE as i32, -11);
        assert_eq!(STD_ERROR_HANDLE as i32, -12);
        assert_eq!(OPEN_EXISTING, 3);
        assert_eq!(GENERIC_WRITE, 0x8000_0000);
        assert_eq!(FILE_SHARE_ALL, 0x1 | 0x2);
        assert!(INVALID_HANDLE_VALUE as isize == -1);
    }
}
