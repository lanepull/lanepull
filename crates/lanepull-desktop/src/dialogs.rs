//! Native Win32 Dark/Light Modal Dialogs, Owner-Draw Rounded Buttons, Folder Picker,
//! and Privacy-Hardened Clipboard Helpers for Lanepull.
//! Every dialog window and its child controls are created on-demand and destroyed
//! immediately upon close so they retain 0 bytes of RAM at rest.

use crate::format::{extract_domain, format_bytes};
use crate::gdi::{fill_rect, make_font, round_rect, sc, to_wide, Palette};
use crate::state::ThemeMode;
use lanepull_core::config::AppSettings;
use lanepull_core::manager::DownloadManager;
use lanepull_core::models::{
    BatchCreateRequest, CapturePrompt, ConfirmCaptureRequest, CreateDownloadRequest, DownloadKind,
    FileCategory, HlsVariant, ProbeRequest, ProbeResult, RefreshUrlRequest,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Once};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, MAX_PATH, RECT, WPARAM};
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::Controls::{
    BST_CHECKED, BST_UNCHECKED, DRAWITEMSTRUCT, EM_SETCUEBANNER, ODS_DISABLED, ODS_FOCUS,
    ODS_SELECTED, ODT_BUTTON,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, GetFocus, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT,
};
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, BIF_NEWDIALOGSTYLE, BIF_RETURNONLYFSDIRS, BROWSEINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const CF_UNICODETEXT: u32 = 13;
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const WM_MOUSELEAVE_BTN: u32 = 0x02A3;
const WM_APP_PROBE_DONE: u32 = WM_APP + 50;
const DM_GETDEFID_MSG: u32 = 0x0400;
const DM_SETDEFID_MSG: u32 = 0x0401;
const DC_HASDEFID_FLAG: u32 = 0x534B;

const DLG_CLASS_NAME: &str = "LanepullNativeDialogClass";
static REGISTER_DLG_CLASS: Once = Once::new();
static ORIG_BTN_PROC: AtomicUsize = AtomicUsize::new(0);

pub enum AddDialogResult {
    Single(CreateDownloadRequest),
    Batch(BatchCreateRequest),
}

pub struct ConfirmDialogOutcome {
    pub request: ConfirmCaptureRequest,
    pub open_main_window: bool,
}

pub fn apply_dark_titlebar(hwnd: HWND, dark: bool) {
    let val: i32 = if dark { 1 } else { 0 };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &val as *const i32 as *const core::ffi::c_void,
            core::mem::size_of::<i32>() as u32,
        );
    }
}

pub fn copy_to_clipboard(hwnd: HWND, text: &str) -> bool {
    copy_clipboard_inner(hwnd, text, false)
}

/// Copies sensitive tokens while marking them excluded from Windows Clipboard History & Cloud Sync.
pub fn copy_secret_to_clipboard(hwnd: HWND, text: &str) -> bool {
    copy_clipboard_inner(hwnd, text, true)
}

fn copy_clipboard_inner(hwnd: HWND, text: &str, exclude_history: bool) -> bool {
    let wide = to_wide(text);
    let bytes = wide.len() * core::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        EmptyClipboard();
        let hmem = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if hmem.is_null() {
            CloseClipboard();
            return false;
        }
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            CloseClipboard();
            return false;
        }
        core::ptr::copy_nonoverlapping(wide.as_ptr(), ptr, wide.len());
        GlobalUnlock(hmem);
        SetClipboardData(CF_UNICODETEXT, hmem);

        if exclude_history {
            for fmt_name in [
                "CanIncludeInClipboardHistory",
                "CanUploadToCloudClipboard",
                "ExcludeClipboardContentFromMonitorProcessing",
            ] {
                let w = to_wide(fmt_name);
                let fmt = RegisterClipboardFormatW(w.as_ptr());
                if fmt != 0 {
                    let hflag = GlobalAlloc(GMEM_MOVEABLE, 4);
                    if !hflag.is_null() {
                        let p = GlobalLock(hflag) as *mut u32;
                        if !p.is_null() {
                            *p = 0;
                            GlobalUnlock(hflag);
                            SetClipboardData(fmt, hflag);
                        }
                    }
                }
            }
        }
        CloseClipboard();
        true
    }
}

pub fn read_clipboard_http_url(hwnd: HWND) -> Option<String> {
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT);
        let mut out = None;
        if !h.is_null() {
            let ptr = GlobalLock(h) as *const u16;
            if !ptr.is_null() {
                let mut len = 0usize;
                while len < 4096 && *ptr.add(len) != 0 {
                    len += 1;
                }
                let slice = core::slice::from_raw_parts(ptr, len);
                let s = String::from_utf16_lossy(slice).trim().to_string();
                if (s.starts_with("http://") || s.starts_with("https://")) && !s.contains('\n') {
                    out = Some(s);
                }
                GlobalUnlock(h);
            }
        }
        CloseClipboard();
        out
    }
}

pub fn browse_folder(parent: HWND, title: &str) -> Option<String> {
    let title_w = to_wide(title);
    unsafe {
        let _ = CoInitializeEx(core::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let mut bi: BROWSEINFOW = core::mem::zeroed();
        bi.hwndOwner = parent;
        bi.lpszTitle = title_w.as_ptr();
        bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
        let pidl = SHBrowseForFolderW(&mut bi);
        let mut result = None;
        if !pidl.is_null() {
            let mut buf = [0u16; MAX_PATH as usize + 4];
            if SHGetPathFromIDListW(pidl, buf.as_mut_ptr()) != 0 {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                result = Some(String::from_utf16_lossy(&buf[..len]));
            }
            CoTaskMemFree(pidl as *const core::ffi::c_void);
        }
        CoUninitialize();
        result
    }
}

fn ensure_dialog_class() {
    REGISTER_DLG_CLASS.call_once(|| unsafe {
        let hinst = GetModuleHandleW(core::ptr::null());
        let cls_w = to_wide(DLG_CLASS_NAME);
        let wc = WNDCLASSEXW {
            cbSize: core::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(dialog_wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinst,
            hIcon: core::ptr::null_mut(),
            hCursor: LoadCursorW(core::ptr::null_mut(), IDC_ARROW),
            hbrBackground: core::ptr::null_mut(),
            lpszMenuName: core::ptr::null(),
            lpszClassName: cls_w.as_ptr(),
            hIconSm: core::ptr::null_mut(),
        };
        RegisterClassExW(&wc);
    });
}

struct DialogShell {
    dpi: i32,
    palette: Palette,
    bg_brush: HBRUSH,
    input_brush: HBRUSH,
    font_reg: HFONT,
    font_bold: HFONT,
    default_btn_id: u16,
    hovered_btn: HWND,
    done: bool,
    on_command: Box<dyn FnMut(HWND, u16, u16) -> bool>,
    on_custom: Box<dyn FnMut(HWND, u32, WPARAM, LPARAM)>,
}

impl Drop for DialogShell {
    fn drop(&mut self) {
        unsafe {
            if !self.bg_brush.is_null() {
                DeleteObject(self.bg_brush as _);
            }
            if !self.input_brush.is_null() {
                DeleteObject(self.input_brush as _);
            }
            if !self.font_reg.is_null() {
                DeleteObject(self.font_reg as _);
            }
            if !self.font_bold.is_null() {
                DeleteObject(self.font_bold as _);
            }
        }
    }
}

/// Zero-heap static button subclass for owner-draw hover states & native Enter/Tab dialog semantics.
unsafe extern "system" fn owner_btn_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let orig_addr = ORIG_BTN_PROC.load(Ordering::Relaxed);
    let orig: WNDPROC = core::mem::transmute(orig_addr);
    let parent = GetParent(hwnd);
    let shell_ptr = if !parent.is_null() {
        GetWindowLongPtrW(parent, GWLP_USERDATA) as *mut DialogShell
    } else {
        core::ptr::null_mut()
    };

    match msg {
        WM_MOUSEMOVE => {
            if !shell_ptr.is_null() {
                let shell = &mut *shell_ptr;
                if shell.hovered_btn != hwnd {
                    let prev = shell.hovered_btn;
                    shell.hovered_btn = hwnd;
                    if !prev.is_null() {
                        InvalidateRect(prev, core::ptr::null(), 0);
                    }
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: core::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = TrackMouseEvent(&mut tme);
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                }
            }
        }
        WM_MOUSELEAVE_BTN => {
            if !shell_ptr.is_null() {
                let shell = &mut *shell_ptr;
                if shell.hovered_btn == hwnd {
                    shell.hovered_btn = core::ptr::null_mut();
                    InvalidateRect(hwnd, core::ptr::null(), 0);
                }
            }
        }
        WM_GETDLGCODE => {
            let id = GetDlgCtrlID(hwnd) as u16;
            let is_focused = GetFocus() == hwnd;
            let is_def = if !shell_ptr.is_null() {
                (*shell_ptr).default_btn_id == id
            } else {
                id == 1
            };
            return (DLGC_BUTTON
                | if is_focused || is_def {
                    DLGC_DEFPUSHBUTTON
                } else {
                    DLGC_UNDEFPUSHBUTTON
                }) as LRESULT;
        }
        _ => {}
    }

    if let Some(f) = orig {
        CallWindowProcW(Some(f), hwnd, msg, wparam, lparam)
    } else {
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

unsafe fn paint_owner_button(shell: &DialogShell, dis: &DRAWITEMSTRUCT) {
    let hdc = dis.hDC;
    let rc = dis.rcItem;
    let p = &shell.palette;
    let id = dis.CtlID as u16;
    let is_primary = id == 1; // IDOK
    let is_disabled = (dis.itemState & ODS_DISABLED) != 0;
    let is_pressed = (dis.itemState & ODS_SELECTED) != 0;
    let is_focused = (dis.itemState & ODS_FOCUS) != 0;
    let is_hovered = !is_disabled && shell.hovered_btn == dis.hwndItem;

    // Fill behind rounded corners with exact dialog background so corners stay razor-clean
    fill_rect(hdc, rc.left, rc.top, rc.right, rc.bottom, p.bg_sidebar);

    let (fill, border, text_col) = if is_disabled {
        (p.bg_input, p.border, p.text_muted)
    } else if is_primary {
        let f = if is_pressed {
            p.brand
        } else if is_hovered {
            p.brand_hover
        } else {
            p.brand
        };
        let b = if is_focused { p.white } else { p.brand_hover };
        (f, b, p.white)
    } else {
        let f = if is_pressed || is_hovered {
            p.bg_card_hover
        } else {
            p.bg_button
        };
        let b = if is_focused || is_hovered {
            p.brand_hover
        } else {
            p.border
        };
        (f, b, p.text_primary)
    };

    let rad = sc(6, shell.dpi);
    round_rect(hdc, rc.left, rc.top, rc.right, rc.bottom, rad, fill, Some((border, 1)));

    let label = get_ctrl_text(dis.hwndItem);
    let clean_label = label.replace("&&", "&");
    let font = if is_primary {
        shell.font_bold
    } else {
        shell.font_reg
    };
    let y_off = if is_pressed { 1 } else { 0 };
    crate::gdi::draw_text(
        hdc,
        &clean_label,
        font,
        text_col,
        rc.left + sc(6, shell.dpi),
        rc.top + y_off,
        rc.right - sc(6, shell.dpi),
        rc.bottom + y_off,
        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
    );
}

unsafe extern "system" fn dialog_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DialogShell;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let shell = &mut *ptr;
    match msg {
        WM_ERASEBKGND => {
            let hdc = wparam as HDC;
            let mut rc: RECT = core::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            FillRect(hdc, &rc, shell.bg_brush);
            1
        }
        WM_CTLCOLORDLG => shell.bg_brush as LRESULT,
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = wparam as HDC;
            SetTextColor(hdc, shell.palette.text_primary);
            SetBkColor(hdc, shell.palette.bg_sidebar);
            shell.bg_brush as LRESULT
        }
        WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
            let hdc = wparam as HDC;
            SetTextColor(hdc, shell.palette.text_primary);
            SetBkColor(hdc, shell.palette.bg_input);
            shell.input_brush as LRESULT
        }
        WM_DRAWITEM => {
            let dis = &*(lparam as *const DRAWITEMSTRUCT);
            if dis.CtlType == ODT_BUTTON {
                paint_owner_button(shell, dis);
                return 1;
            }
            0
        }
        DM_GETDEFID_MSG => (((DC_HASDEFID_FLAG) << 16) | (shell.default_btn_id as u32)) as LRESULT,
        DM_SETDEFID_MSG => {
            shell.default_btn_id = (wparam & 0xFFFF) as u16;
            1
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as u16;
            let code = ((wparam >> 16) & 0xFFFF) as u16;
            if id == IDCANCEL as u16 {
                shell.done = true;
                return 0;
            }
            if (shell.on_command)(hwnd, id, code) {
                shell.done = true;
            }
            0
        }
        WM_CLOSE => {
            shell.done = true;
            0
        }
        m if m >= WM_APP => {
            (shell.on_custom)(hwnd, m, wparam, lparam);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

fn create_modal_host(
    parent: HWND,
    title: &str,
    client_w: i32,
    client_h: i32,
    theme: ThemeMode,
    dpi: i32,
) -> (HWND, Box<DialogShell>) {
    create_modal_host_ex(
        parent,
        title,
        client_w,
        client_h,
        theme,
        dpi,
        false,
        false,
        core::ptr::null_mut(),
    )
}

#[allow(clippy::too_many_arguments)]
fn create_modal_host_ex(
    parent: HWND,
    title: &str,
    client_w: i32,
    client_h: i32,
    theme: ThemeMode,
    dpi: i32,
    standalone_ownerless: bool,
    topmost: bool,
    icon: HICON,
) -> (HWND, Box<DialogShell>) {
    ensure_dialog_class();
    let p = Palette::for_mode(theme);
    let scale = |pt: i32| -((pt * dpi) / 72);
    let shell = Box::new(DialogShell {
        dpi,
        palette: p,
        bg_brush: unsafe { CreateSolidBrush(p.bg_sidebar) },
        input_brush: unsafe { CreateSolidBrush(p.bg_input) },
        font_reg: make_font("Segoe UI", scale(9), 400),
        font_bold: make_font("Segoe UI", scale(9), 600),
        default_btn_id: 1, // IDOK
        hovered_btn: core::ptr::null_mut(),
        done: false,
        on_command: Box::new(|_, _, _| false),
        on_custom: Box::new(|_, _, _, _| {}),
    });

    let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN;
    let mut ex_style = WS_EX_DLGMODALFRAME;
    if topmost {
        ex_style |= WS_EX_TOPMOST;
    }
    if standalone_ownerless {
        ex_style |= WS_EX_APPWINDOW;
    }
    let mut rc = RECT {
        left: 0,
        top: 0,
        right: sc(client_w, dpi),
        bottom: sc(client_h, dpi),
    };
    unsafe {
        AdjustWindowRectEx(&mut rc, style, 0, ex_style);
    }
    let win_w = rc.right - rc.left;
    let win_h = rc.bottom - rc.top;

    let (px, py) = unsafe {
        if !standalone_ownerless && !parent.is_null() && IsWindowVisible(parent) != 0 {
            let mut prc: RECT = core::mem::zeroed();
            GetWindowRect(parent, &mut prc);
            (
                prc.left + ((prc.right - prc.left) - win_w) / 2,
                prc.top + ((prc.bottom - prc.top) - win_h) / 2,
            )
        } else {
            let sw = GetSystemMetrics(SM_CXSCREEN);
            let sh = GetSystemMetrics(SM_CYSCREEN);
            ((sw - win_w) / 2, (sh - win_h) / 2)
        }
    };

    let owner = if standalone_ownerless {
        core::ptr::null_mut()
    } else {
        parent
    };

    let cls_w = to_wide(DLG_CLASS_NAME);
    let title_w = to_wide(title);
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            cls_w.as_ptr(),
            title_w.as_ptr(),
            style,
            px.max(20),
            py.max(20),
            win_w,
            win_h,
            owner,
            core::ptr::null_mut(),
            GetModuleHandleW(core::ptr::null()),
            core::ptr::null(),
        )
    };
    apply_dark_titlebar(hwnd, theme == ThemeMode::Dark);
    if !icon.is_null() {
        unsafe {
            SendMessageW(hwnd, WM_SETICON, ICON_SMALL as WPARAM, icon as LPARAM);
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as WPARAM, icon as LPARAM);
        }
    }
    (hwnd, shell)
}

fn run_modal_loop(parent: HWND, hwnd: HWND, shell: Box<DialogShell>) {
    run_modal_loop_ex(parent, hwnd, shell, false);
}

fn run_modal_loop_ex(parent: HWND, hwnd: HWND, mut shell: Box<DialogShell>, parent_hidden: bool) {
    unsafe {
        let raw = &mut *shell as *mut DialogShell;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        if !parent_hidden && !parent.is_null() {
            EnableWindow(parent, 0);
        }
        ShowWindow(hwnd, SW_SHOW);
        SetForegroundWindow(hwnd);
        UpdateWindow(hwnd);

        let mut msg: MSG = core::mem::zeroed();
        while !shell.done {
            let ret = GetMessageW(&mut msg, core::ptr::null_mut(), 0, 0);
            if ret <= 0 {
                if ret == 0 {
                    PostQuitMessage(msg.wParam as i32);
                }
                break;
            }
            if IsDialogMessageW(hwnd, &msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if !parent_hidden && !parent.is_null() {
            EnableWindow(parent, 1);
        }
        DestroyWindow(hwnd);
        if !parent_hidden && !parent.is_null() {
            SetForegroundWindow(parent);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn add_ctrl(
    parent: HWND,
    class: &str,
    text: &str,
    style: u32,
    ex_style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: u16,
    font: HFONT,
    dpi: i32,
) -> HWND {
    let cls_w = to_wide(class);
    let txt_w = to_wide(text);
    unsafe {
        let h_ctrl = CreateWindowExW(
            ex_style,
            cls_w.as_ptr(),
            txt_w.as_ptr(),
            WS_CHILD | WS_VISIBLE | style,
            sc(x, dpi),
            sc(y, dpi),
            sc(w, dpi),
            sc(h, dpi),
            parent,
            id as usize as HMENU,
            GetModuleHandleW(core::ptr::null()),
            core::ptr::null(),
        );
        SendMessageW(h_ctrl, WM_SETFONT, font as WPARAM, 1);
        h_ctrl
    }
}

/// Creates a dark/light owner-draw rounded action button with zero heap overhead.
#[allow(clippy::too_many_arguments)]
fn add_btn(
    parent: HWND,
    text: &str,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: u16,
    font: HFONT,
    dpi: i32,
) -> HWND {
    let btn = add_ctrl(
        parent,
        "BUTTON",
        text,
        BS_OWNERDRAW as u32 | WS_TABSTOP,
        0,
        x,
        y,
        w,
        h,
        id,
        font,
        dpi,
    );
    unsafe {
        let prev = SetWindowLongPtrW(
            btn,
            GWLP_WNDPROC,
            owner_btn_subclass_proc as *const () as usize as isize,
        );
        if prev != 0 {
            let _ = ORIG_BTN_PROC.compare_exchange(
                0,
                prev as usize,
                Ordering::Relaxed,
                Ordering::Relaxed,
            );
        }
    }
    btn
}

fn set_cue(ctrl: HWND, placeholder: &str) {
    let w = to_wide(placeholder);
    unsafe {
        SendMessageW(ctrl, EM_SETCUEBANNER, 1, w.as_ptr() as LPARAM);
    }
}

fn get_ctrl_text(ctrl: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(ctrl);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let copied = GetWindowTextW(ctrl, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..copied as usize])
    }
}

fn set_ctrl_text(ctrl: HWND, text: &str) {
    let w = to_wide(text);
    unsafe {
        SetWindowTextW(ctrl, w.as_ptr());
    }
}

fn is_checked(ctrl: HWND) -> bool {
    unsafe { SendMessageW(ctrl, BM_GETCHECK, 0, 0) as u32 == BST_CHECKED }
}

fn set_checked(ctrl: HWND, checked: bool) {
    unsafe {
        SendMessageW(
            ctrl,
            BM_SETCHECK,
            if checked { BST_CHECKED } else { BST_UNCHECKED } as WPARAM,
            0,
        );
    }
}

fn combo_add(ctrl: HWND, text: &str) {
    let w = to_wide(text);
    unsafe {
        SendMessageW(ctrl, CB_ADDSTRING, 0, w.as_ptr() as LPARAM);
    }
}

fn combo_sel(ctrl: HWND) -> i32 {
    unsafe { SendMessageW(ctrl, CB_GETCURSEL, 0, 0) as i32 }
}

fn combo_set_sel(ctrl: HWND, idx: i32) {
    unsafe {
        SendMessageW(ctrl, CB_SETCURSEL, idx as WPARAM, 0);
    }
}

/// Native keyboard shortcut reference.
pub fn show_shortcuts_dialog(parent: HWND, theme: ThemeMode, dpi: i32) {
    const ID_OK: u16 = 1;
    let (hwnd, mut shell) =
        create_modal_host(parent, "Keyboard Shortcuts — Lanepull", 380, 236, theme, dpi);
    if hwnd.is_null() {
        return;
    }
    let fr = shell.font_reg;
    let fb = shell.font_bold;
    let rows = [
        ("F1", "Show keyboard shortcuts"),
        ("Ctrl+N", "Add a download"),
        ("Ctrl+F", "Focus search"),
        ("Esc", "Clear search or close inspector"),
        ("Up / Down", "Move download selection"),
        ("Delete", "Remove selected download"),
    ];
    for (index, (key, action)) in rows.iter().enumerate() {
        let y = 12 + index as i32 * 27;
        add_ctrl(hwnd, "STATIC", key, 0, 0, 16, y, 92, 20, 200 + index as u16 * 2, fb, dpi);
        add_ctrl(hwnd, "STATIC", action, 0, 0, 116, y, 248, 20, 201 + index as u16 * 2, fr, dpi);
    }
    let ok = add_btn(hwnd, "Close", 270, 190, 94, 30, ID_OK, fb, dpi);
    shell.on_command = Box::new(|_, id, _| id == ID_OK);
    unsafe {
        SetFocus(ok);
    }
    run_modal_loop(parent, hwnd, shell);
}

/// 1. Native Add Download / Batch / HLS Inspector Dialog
pub fn show_add_download_dialog(
    parent: HWND,
    rt: &Arc<tokio::runtime::Runtime>,
    manager: &Arc<DownloadManager>,
    theme: ThemeMode,
    dpi: i32,
    settings: &AppSettings,
) -> Option<AddDialogResult> {
    const ID_BATCH_CHK: u16 = 101;
    const ID_URL_EDIT: u16 = 102;
    const ID_INSPECT_BTN: u16 = 103;
    const ID_BATCH_EDIT: u16 = 104;
    const ID_PROBE_LBL: u16 = 105;
    const ID_HLS_COMBO: u16 = 106;
    const ID_NAME_EDIT: u16 = 107;
    const ID_DIR_EDIT: u16 = 108;
    const ID_BROWSE_BTN: u16 = 109;
    const ID_CONN_COMBO: u16 = 110;
    const ID_LIMIT_EDIT: u16 = 111;
    const ID_SHA_EDIT: u16 = 112;
    const ID_REF_EDIT: u16 = 113;
    const ID_COOKIE_EDIT: u16 = 114;
    const ID_AUTOSTART_CHK: u16 = 115;
    const ID_OK_BTN: u16 = 1;
    const ID_CANCEL_BTN: u16 = 2;

    let (hwnd, mut shell) = create_modal_host(parent, "Add Download — Lanepull", 548, 488, theme, dpi);
    let fr = shell.font_reg;
    let fb = shell.font_bold;

    let prefill_url = read_clipboard_http_url(parent).unwrap_or_default();

    let h_batch_chk = add_ctrl(
        hwnd, "BUTTON", "Batch Mode (paste multiple URLs, one per line)",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 0, 16, 12, 340, 20, ID_BATCH_CHK, fb, dpi,
    );
    let h_url_lbl = add_ctrl(
        hwnd, "STATIC", "Download URL (HTTP / HTTPS / HLS .m3u8)",
        0, 0, 16, 36, 420, 16, 200, fb, dpi,
    );
    let h_url = add_ctrl(
        hwnd, "EDIT", &prefill_url,
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 54, 420, 26, ID_URL_EDIT, fr, dpi,
    );
    set_cue(h_url, "https://example.com/file.zip or stream.m3u8");

    let h_inspect = add_btn(hwnd, "Inspect", 444, 54, 88, 26, ID_INSPECT_BTN, fb, dpi);

    let h_batch_edit = add_ctrl(
        hwnd, "EDIT", "",
        (ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32 | WS_VSCROLL | WS_BORDER | WS_TABSTOP,
        0, 16, 54, 516, 94, ID_BATCH_EDIT, fr, dpi,
    );
    unsafe { ShowWindow(h_batch_edit, SW_HIDE); }

    let h_probe_lbl = add_ctrl(
        hwnd, "STATIC", "Ready — click Inspect to check size, resumability, or HLS variants.",
        0, 0, 16, 86, 516, 18, ID_PROBE_LBL, fr, dpi,
    );

    let h_hls_lbl = add_ctrl(
        hwnd, "STATIC", "HLS Stream Quality (enabled after inspecting a master .m3u8)",
        0, 0, 16, 108, 516, 16, 201, fb, dpi,
    );
    let h_hls_combo = add_ctrl(
        hwnd, "COMBOBOX", "",
        CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP, 0, 16, 126, 516, 160, ID_HLS_COMBO, fr, dpi,
    );
    combo_add(h_hls_combo, "Default / Auto-Best");
    combo_set_sel(h_hls_combo, 0);
    unsafe { EnableWindow(h_hls_combo, 0); }

    add_ctrl(hwnd, "STATIC", "Save As Filename (optional — auto-detected if empty)", 0, 0, 16, 158, 516, 16, 202, fb, dpi);
    let h_name = add_ctrl(
        hwnd, "EDIT", "",
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 176, 516, 26, ID_NAME_EDIT, fr, dpi,
    );
    set_cue(h_name, "Leave blank to use server filename");

    add_ctrl(hwnd, "STATIC", "Save Folder", 0, 0, 16, 208, 420, 16, 203, fb, dpi);
    let h_dir = add_ctrl(
        hwnd, "EDIT", &settings.default_download_dir,
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 226, 420, 26, ID_DIR_EDIT, fr, dpi,
    );
    add_btn(hwnd, "Browse...", 444, 226, 88, 26, ID_BROWSE_BTN, fr, dpi);

    add_ctrl(hwnd, "STATIC", "Parallel Lanes", 0, 0, 16, 258, 250, 16, 204, fb, dpi);
    let h_conn = add_ctrl(
        hwnd, "COMBOBOX", "",
        CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP, 0, 16, 276, 250, 160, ID_CONN_COMBO, fr, dpi,
    );
    let conn_opts: [u32; 6] = [1, 2, 4, 8, 16, 32];
    let mut default_conn_idx = 3i32;
    for (idx, &c) in conn_opts.iter().enumerate() {
        combo_add(h_conn, &format!("{}x Parallel Lanes", c));
        if c == settings.default_connections_per_download {
            default_conn_idx = idx as i32;
        }
    }
    combo_set_sel(h_conn, default_conn_idx);

    add_ctrl(hwnd, "STATIC", "Per-File Speed Cap (MB/s, 0 = Unlimited)", 0, 0, 282, 258, 250, 16, 205, fb, dpi);
    let h_limit = add_ctrl(
        hwnd, "EDIT", "0",
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 282, 276, 250, 26, ID_LIMIT_EDIT, fr, dpi,
    );

    add_ctrl(hwnd, "STATIC", "Expected SHA-256 Checksum (optional integrity verification)", 0, 0, 16, 310, 516, 16, 206, fb, dpi);
    let h_sha = add_ctrl(
        hwnd, "EDIT", "",
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 328, 516, 26, ID_SHA_EDIT, fr, dpi,
    );
    set_cue(h_sha, "64-character hex SHA-256 hash");

    add_ctrl(hwnd, "STATIC", "Referer Header (optional)", 0, 0, 16, 360, 250, 16, 207, fb, dpi);
    let h_ref = add_ctrl(
        hwnd, "EDIT", "",
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 378, 250, 26, ID_REF_EDIT, fr, dpi,
    );
    add_ctrl(hwnd, "STATIC", "Cookies (optional, encrypted via DPAPI)", 0, 0, 282, 360, 250, 16, 208, fb, dpi);
    let h_cookie = add_ctrl(
        hwnd, "EDIT", "",
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 282, 378, 250, 26, ID_COOKIE_EDIT, fr, dpi,
    );

    let h_auto = add_ctrl(
        hwnd, "BUTTON", "Start download immediately",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 0, 16, 412, 260, 20, ID_AUTOSTART_CHK, fr, dpi,
    );
    set_checked(h_auto, true);

    add_btn(hwnd, "Cancel", 332, 442, 88, 30, ID_CANCEL_BTN, fr, dpi);
    add_btn(hwnd, "Download", 428, 442, 104, 30, ID_OK_BTN, fb, dpi);

    let outcome: Arc<std::sync::Mutex<Option<AddDialogResult>>> = Arc::new(std::sync::Mutex::new(None));
    let variants_store: Arc<std::sync::Mutex<Vec<HlsVariant>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let probe_slot: Arc<std::sync::Mutex<Option<Result<ProbeResult, String>>>> =
        Arc::new(std::sync::Mutex::new(None));

    let outcome_cmd = outcome.clone();
    let variants_cmd = variants_store.clone();
    let probe_cmd = probe_slot.clone();
    let rt_c = rt.clone();
    let mgr_c = manager.clone();

    shell.on_command = Box::new(move |dlg_hwnd, id, _code| match id {
        ID_BATCH_CHK => {
            let batch = is_checked(h_batch_chk);
            unsafe {
                ShowWindow(h_url, if batch { SW_HIDE } else { SW_SHOW });
                ShowWindow(h_inspect, if batch { SW_HIDE } else { SW_SHOW });
                ShowWindow(h_probe_lbl, if batch { SW_HIDE } else { SW_SHOW });
                ShowWindow(h_hls_lbl, if batch { SW_HIDE } else { SW_SHOW });
                ShowWindow(h_hls_combo, if batch { SW_HIDE } else { SW_SHOW });
                ShowWindow(h_batch_edit, if batch { SW_SHOW } else { SW_HIDE });
                EnableWindow(h_name, if batch { 0 } else { 1 });
                EnableWindow(h_sha, if batch { 0 } else { 1 });
            }
            set_ctrl_text(
                h_url_lbl,
                if batch {
                    "Batch URLs (one HTTP/HTTPS URL per line)"
                } else {
                    "Download URL (HTTP / HTTPS / HLS .m3u8)"
                },
            );
            false
        }
        ID_BROWSE_BTN => {
            if let Some(dir) = browse_folder(dlg_hwnd, "Select Download Folder") {
                set_ctrl_text(h_dir, &dir);
            }
            false
        }
        ID_INSPECT_BTN => {
            let url = get_ctrl_text(h_url).trim().to_string();
            if url.is_empty() {
                set_ctrl_text(h_probe_lbl, "Please enter a valid http:// or https:// URL first.");
                return false;
            }
            set_ctrl_text(h_probe_lbl, "Inspecting URL metadata...");
            unsafe { EnableWindow(h_inspect, 0); }
            let req = ProbeRequest {
                url,
                headers: HashMap::new(),
                referer: opt_non_empty(get_ctrl_text(h_ref)),
                user_agent: None,
                cookies: opt_non_empty(get_ctrl_text(h_cookie)),
            };
            let mgr = mgr_c.clone();
            let slot = probe_cmd.clone();
            let hwnd_num = dlg_hwnd as usize;
            rt_c.spawn(async move {
                let res = mgr.probe(req).await.map_err(|e| e.to_string());
                *slot.lock().unwrap() = Some(res);
                unsafe {
                    PostMessageW(hwnd_num as HWND, WM_APP_PROBE_DONE, 0, 0);
                }
            });
            false
        }
        ID_OK_BTN => {
            let c_idx = combo_sel(h_conn).clamp(0, (conn_opts.len() - 1) as i32) as usize;
            let max_conn = conn_opts[c_idx];
            let limit_mb = get_ctrl_text(h_limit).trim().parse::<f64>().unwrap_or(0.0).max(0.0);
            let limit_bps = if limit_mb > 0.0 {
                (limit_mb * 1024.0 * 1024.0) as u64
            } else {
                0
            };
            let save_dir = opt_non_empty(get_ctrl_text(h_dir));
            let auto_start = is_checked(h_auto);

            if is_checked(h_batch_chk) {
                let urls: Vec<String> = get_ctrl_text(h_batch_edit)
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
                if urls.is_empty() {
                    set_ctrl_text(h_url_lbl, "Please paste at least one valid URL!");
                    return false;
                }
                *outcome_cmd.lock().unwrap() = Some(AddDialogResult::Batch(BatchCreateRequest {
                    urls,
                    save_dir,
                    max_connections: Some(max_conn),
                    speed_limit_bps: if limit_bps > 0 { Some(limit_bps) } else { None },
                    auto_start,
                }));
                return true;
            }

            let mut url = get_ctrl_text(h_url).trim().to_string();
            if url.is_empty() {
                set_ctrl_text(h_probe_lbl, "URL is required.");
                return false;
            }
            let vars = variants_cmd.lock().unwrap();
            if !vars.is_empty() {
                let vsel = combo_sel(h_hls_combo);
                if vsel >= 0 && (vsel as usize) < vars.len() {
                    url = vars[vsel as usize].url.clone();
                }
            }
            drop(vars);

            *outcome_cmd.lock().unwrap() = Some(AddDialogResult::Single(CreateDownloadRequest {
                url,
                filename: opt_non_empty(get_ctrl_text(h_name)),
                save_dir,
                category: None,
                max_connections: Some(max_conn),
                speed_limit_bps: if limit_bps > 0 { Some(limit_bps) } else { None },
                expected_sha256: opt_non_empty(get_ctrl_text(h_sha)),
                headers: HashMap::new(),
                referer: opt_non_empty(get_ctrl_text(h_ref)),
                user_agent: None,
                cookies: opt_non_empty(get_ctrl_text(h_cookie)),
                priority: None,
                auto_start,
            }));
            true
        }
        ID_CANCEL_BTN => true,
        _ => false,
    });

    let probe_rx = probe_slot.clone();
    let variants_rx = variants_store.clone();
    shell.on_custom = Box::new(move |_dlg_hwnd, msg, _wp, _lp| {
        if msg == WM_APP_PROBE_DONE {
            unsafe { EnableWindow(h_inspect, 1); }
            let maybe = probe_rx.lock().unwrap().take();
            match maybe {
                Some(Ok(res)) => {
                    if get_ctrl_text(h_name).trim().is_empty() {
                        set_ctrl_text(h_name, &res.filename);
                    }
                    let size_str = res
                        .total_size
                        .map(format_bytes)
                        .unwrap_or_else(|| "Unknown size".to_string());
                    let summary = if res.kind == DownloadKind::Hls {
                        format!(
                            "HLS Stream detected · {} variants · {} segments",
                            res.hls_variants.len(),
                            res.hls_segment_count.unwrap_or(0)
                        )
                    } else {
                        format!(
                            "{} · {} · {}",
                            size_str,
                            if res.accept_ranges { "206 Resumable" } else { "Single-stream" },
                            res.content_type.as_deref().unwrap_or("binary")
                        )
                    };
                    set_ctrl_text(h_probe_lbl, &summary);

                    let mut vars = variants_rx.lock().unwrap();
                    *vars = res.hls_variants;
                    unsafe { SendMessageW(h_hls_combo, CB_RESETCONTENT, 0, 0); }
                    if !vars.is_empty() {
                        for v in vars.iter() {
                            combo_add(h_hls_combo, &v.label);
                        }
                        combo_set_sel(h_hls_combo, 0);
                        unsafe { EnableWindow(h_hls_combo, 1); }
                    } else {
                        combo_add(h_hls_combo, "Default / Auto-Best");
                        combo_set_sel(h_hls_combo, 0);
                        unsafe { EnableWindow(h_hls_combo, 0); }
                    }
                }
                Some(Err(err)) => {
                    set_ctrl_text(h_probe_lbl, &format!("Inspect failed: {}", err));
                }
                None => {}
            }
        }
    });

    unsafe { SetFocus(h_url); }
    run_modal_loop(parent, hwnd, shell);
    let result = outcome.lock().unwrap().take();
    result
}

/// 2. Refresh Expired Download Link Dialog
pub fn show_refresh_url_dialog(
    parent: HWND,
    theme: ThemeMode,
    dpi: i32,
    filename: &str,
    current_url: &str,
) -> Option<RefreshUrlRequest> {
    const ID_URL: u16 = 101;
    const ID_REF: u16 = 102;
    const ID_COOKIE: u16 = 103;
    const ID_OK: u16 = 1;
    const ID_CANCEL: u16 = 2;

    let (hwnd, mut shell) = create_modal_host(parent, "Refresh Expired Link — Lanepull", 516, 258, theme, dpi);
    let fr = shell.font_reg;
    let fb = shell.font_bold;

    add_ctrl(
        hwnd, "STATIC", &format!("File: {} (keeps all flushed byte offsets)", filename),
        0, 0, 16, 12, 484, 18, 200, fb, dpi,
    );
    add_ctrl(hwnd, "STATIC", "New Download URL", 0, 0, 16, 38, 484, 16, 201, fb, dpi);
    let h_url = add_ctrl(
        hwnd, "EDIT", current_url,
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 56, 484, 26, ID_URL, fr, dpi,
    );
    add_ctrl(hwnd, "STATIC", "New Referer (optional)", 0, 0, 16, 90, 484, 16, 202, fb, dpi);
    let h_ref = add_ctrl(
        hwnd, "EDIT", "",
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 108, 484, 26, ID_REF, fr, dpi,
    );
    add_ctrl(hwnd, "STATIC", "New Cookies (optional, encrypted via DPAPI)", 0, 0, 16, 142, 484, 16, 203, fb, dpi);
    let h_cookie = add_ctrl(
        hwnd, "EDIT", "",
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 160, 484, 26, ID_COOKIE, fr, dpi,
    );

    add_btn(hwnd, "Cancel", 278, 210, 90, 30, ID_CANCEL, fr, dpi);
    add_btn(hwnd, "Update && Resume", 376, 210, 124, 30, ID_OK, fb, dpi);

    let outcome: Arc<std::sync::Mutex<Option<RefreshUrlRequest>>> = Arc::new(std::sync::Mutex::new(None));
    let out_c = outcome.clone();
    shell.on_command = Box::new(move |_dlg, id, _code| match id {
        ID_OK => {
            let url = get_ctrl_text(h_url).trim().to_string();
            if url.is_empty() {
                return false;
            }
            *out_c.lock().unwrap() = Some(RefreshUrlRequest {
                url,
                headers: None,
                referer: opt_non_empty(get_ctrl_text(h_ref)),
                user_agent: None,
                cookies: opt_non_empty(get_ctrl_text(h_cookie)),
                auto_resume: true,
            });
            true
        }
        ID_CANCEL => true,
        _ => false,
    });

    unsafe { SetFocus(h_url); }
    run_modal_loop(parent, hwnd, shell);
    let res = outcome.lock().unwrap().take();
    res
}

/// 3. Per-Download Speed Cap Dialog
pub fn show_speed_limit_dialog(
    parent: HWND,
    theme: ThemeMode,
    dpi: i32,
    filename: &str,
    current_bps: u64,
) -> Option<u64> {
    const ID_LIMIT: u16 = 101;
    const ID_UNLIM: u16 = 102;
    const ID_OK: u16 = 1;
    const ID_CANCEL: u16 = 2;

    let (hwnd, mut shell) = create_modal_host(parent, "Speed Cap — Lanepull", 404, 160, theme, dpi);
    let fr = shell.font_reg;
    let fb = shell.font_bold;

    add_ctrl(hwnd, "STATIC", filename, 0, 0, 16, 12, 372, 18, 200, fb, dpi);
    add_ctrl(hwnd, "STATIC", "Maximum Speed (MB/s, 0 = Unlimited)", 0, 0, 16, 38, 372, 16, 201, fr, dpi);
    let init_val = if current_bps == 0 {
        "0".to_string()
    } else {
        format!("{:.2}", current_bps as f64 / (1024.0 * 1024.0))
    };
    let h_lim = add_ctrl(
        hwnd, "EDIT", &init_val,
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 58, 372, 26, ID_LIMIT, fr, dpi,
    );

    add_btn(hwnd, "Unlimited", 16, 112, 92, 30, ID_UNLIM, fr, dpi);
    add_btn(hwnd, "Cancel", 200, 112, 86, 30, ID_CANCEL, fr, dpi);
    add_btn(hwnd, "Apply", 294, 112, 94, 30, ID_OK, fb, dpi);

    let outcome: Arc<std::sync::Mutex<Option<u64>>> = Arc::new(std::sync::Mutex::new(None));
    let out_c = outcome.clone();
    shell.on_command = Box::new(move |_dlg, id, _code| match id {
        ID_UNLIM => {
            *out_c.lock().unwrap() = Some(0);
            true
        }
        ID_OK => {
            let mb = get_ctrl_text(h_lim).trim().parse::<f64>().unwrap_or(0.0).max(0.0);
            *out_c.lock().unwrap() = Some((mb * 1024.0 * 1024.0) as u64);
            true
        }
        ID_CANCEL => true,
        _ => false,
    });

    unsafe { SetFocus(h_lim); }
    run_modal_loop(parent, hwnd, shell);
    let res = outcome.lock().unwrap().take();
    res
}

/// 4. Settings & Browser Extension Pairing Dialog
pub fn show_settings_dialog(
    parent: HWND,
    theme: ThemeMode,
    dpi: i32,
    current: &AppSettings,
    rpc_endpoint: &str,
    auth_token: &str,
    focus_extension: bool,
) -> Option<AppSettings> {
    const ID_DIR: u16 = 101;
    const ID_BROWSE: u16 = 102;
    const ID_ORG_CHK: u16 = 103;
    const ID_CONC: u16 = 104;
    const ID_CONNS: u16 = 105;
    const ID_SHA_CHK: u16 = 106;
    const ID_HLS_CHK: u16 = 107;
    const ID_PROXY_CHK: u16 = 108;
    const ID_PROXY_URL: u16 = 109;
    const ID_TRAY_CHK: u16 = 115;
    const ID_CONFIRM_CHK: u16 = 116;
    const ID_CLIP_CHK: u16 = 117;
    const ID_RPC_EDIT: u16 = 110;
    const ID_COPY_RPC: u16 = 111;
    const ID_TOK_EDIT: u16 = 112;
    const ID_COPY_TOK: u16 = 113;
    const ID_HINT: u16 = 114;
    const ID_OK: u16 = 1;
    const ID_CANCEL: u16 = 2;

    let (hwnd, mut shell) = create_modal_host(
        parent,
        if focus_extension {
            "Browser Extension Pairing — Lanepull"
        } else {
            "Lanepull Settings"
        },
        548,
        532,
        theme,
        dpi,
    );
    let fr = shell.font_reg;
    let fb = shell.font_bold;

    add_ctrl(hwnd, "STATIC", "DOWNLOAD ENGINE", 0, 0, 16, 12, 300, 16, 200, fb, dpi);
    add_ctrl(hwnd, "STATIC", "Default Download Folder", 0, 0, 16, 30, 420, 16, 201, fr, dpi);
    let h_dir = add_ctrl(
        hwnd, "EDIT", &current.default_download_dir,
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 48, 420, 26, ID_DIR, fr, dpi,
    );
    add_btn(hwnd, "Browse...", 444, 48, 88, 26, ID_BROWSE, fr, dpi);

    let h_org = add_ctrl(
        hwnd, "BUTTON", "Auto-organize files by category (Videos, Archives, Programs, ...)",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 0, 16, 80, 516, 20, ID_ORG_CHK, fr, dpi,
    );
    set_checked(h_org, current.organize_by_category);

    add_ctrl(hwnd, "STATIC", "Max Concurrent Downloads (1-16)", 0, 0, 16, 106, 250, 16, 202, fr, dpi);
    let h_conc = add_ctrl(
        hwnd, "EDIT", &current.max_concurrent_downloads.to_string(),
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 124, 250, 26, ID_CONC, fr, dpi,
    );
    add_ctrl(hwnd, "STATIC", "Default Lanes per File (1-32)", 0, 0, 282, 106, 250, 16, 203, fr, dpi);
    let h_conns = add_ctrl(
        hwnd, "EDIT", &current.default_connections_per_download.to_string(),
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 282, 124, 250, 26, ID_CONNS, fr, dpi,
    );

    let h_sha = add_ctrl(
        hwnd, "BUTTON", "Auto-verify SHA-256 checksum on completion",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 0, 16, 158, 516, 20, ID_SHA_CHK, fr, dpi,
    );
    set_checked(h_sha, current.verify_checksum_on_complete);

    let h_hls = add_ctrl(
        hwnd, "BUTTON", "Auto-remux HLS (.m3u8) streams into MP4 with FFmpeg (if installed)",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 0, 16, 182, 516, 20, ID_HLS_CHK, fr, dpi,
    );
    set_checked(h_hls, current.auto_remux_hls_with_ffmpeg);

    let h_tray_chk = add_ctrl(
        hwnd, "BUTTON", "Minimize & Close to Windows System Tray (Show hidden icons)",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 0, 16, 206, 516, 20, ID_TRAY_CHK, fr, dpi,
    );
    set_checked(h_tray_chk, current.minimize_to_tray);

    let h_confirm_chk = add_ctrl(
        hwnd, "BUTTON", "Show Confirm Download popup when captured from Chrome / Edge",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 0, 16, 230, 516, 20, ID_CONFIRM_CHK, fr, dpi,
    );
    set_checked(h_confirm_chk, current.confirm_extension_downloads);

    let h_clip_chk = add_ctrl(
        hwnd, "BUTTON", "Detect download links in clipboard",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 0, 282, 256, 250, 20, ID_CLIP_CHK, fr, dpi,
    );
    set_checked(h_clip_chk, current.clipboard_monitor);

    let h_proxy_chk = add_ctrl(
        hwnd, "BUTTON", "Enable HTTP / SOCKS5 Proxy",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP, 0, 16, 256, 260, 20, ID_PROXY_CHK, fr, dpi,
    );
    set_checked(h_proxy_chk, current.proxy.enabled);
    let h_proxy_url = add_ctrl(
        hwnd, "EDIT", &current.proxy.url,
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP, 0, 16, 278, 516, 26, ID_PROXY_URL, fr, dpi,
    );
    set_cue(h_proxy_url, "http://127.0.0.1:8080 or socks5://127.0.0.1:1080");
    unsafe { EnableWindow(h_proxy_url, if current.proxy.enabled { 1 } else { 0 }); }

    add_ctrl(hwnd, "STATIC", "BROWSER EXTENSION PAIRING (CHROME & MICROSOFT EDGE)", 0, 0, 16, 316, 516, 16, 204, fb, dpi);
    add_ctrl(hwnd, "STATIC", "Local Connection Address (127.0.0.1 only)", 0, 0, 16, 336, 420, 16, 205, fr, dpi);
    let h_rpc = add_ctrl(
        hwnd, "EDIT", rpc_endpoint,
        (ES_AUTOHSCROLL | ES_READONLY) as u32 | WS_BORDER, 0, 16, 354, 420, 24, ID_RPC_EDIT, fr, dpi,
    );
    add_btn(hwnd, "Copy URL", 444, 354, 88, 24, ID_COPY_RPC, fr, dpi);

    add_ctrl(hwnd, "STATIC", "Pairing Auth Token (Masked · Excluded from Clipboard History)", 0, 0, 16, 386, 420, 16, 206, fr, dpi);
    let h_tok = add_ctrl(
        hwnd, "EDIT", auth_token,
        (ES_AUTOHSCROLL | ES_READONLY | ES_PASSWORD) as u32 | WS_BORDER, 0, 16, 404, 420, 24, ID_TOK_EDIT, fr, dpi,
    );
    add_btn(hwnd, "Copy Token", 444, 404, 88, 24, ID_COPY_TOK, fb, dpi);

    let h_hint = add_ctrl(
        hwnd, "STATIC",
        "Load the Lanepull extension folder in chrome://extensions or edge://extensions.",
        0, 0, 16, 438, 516, 28, ID_HINT, fr, dpi,
    );

    add_btn(hwnd, "Cancel", 324, 484, 88, 30, ID_CANCEL, fr, dpi);
    add_btn(hwnd, "Save Settings", 420, 484, 112, 30, ID_OK, fb, dpi);

    let base_settings = current.clone();
    let rpc_s = rpc_endpoint.to_string();
    let tok_s = auth_token.to_string();
    let outcome: Arc<std::sync::Mutex<Option<AppSettings>>> = Arc::new(std::sync::Mutex::new(None));
    let out_c = outcome.clone();

    shell.on_command = Box::new(move |dlg, id, _code| match id {
        ID_BROWSE => {
            if let Some(dir) = browse_folder(dlg, "Select Default Download Folder") {
                set_ctrl_text(h_dir, &dir);
            }
            false
        }
        ID_PROXY_CHK => {
            let en = is_checked(h_proxy_chk);
            unsafe { EnableWindow(h_proxy_url, if en { 1 } else { 0 }); }
            false
        }
        ID_COPY_RPC => {
            copy_to_clipboard(dlg, &rpc_s);
            set_ctrl_text(h_hint, "Copied local address to clipboard!");
            false
        }
        ID_COPY_TOK => {
            copy_secret_to_clipboard(dlg, &tok_s);
            set_ctrl_text(h_hint, "Copied Auth Token safely (excluded from Windows Clipboard History).");
            false
        }
        ID_OK => {
            let mut next = base_settings.clone();
            let dir = get_ctrl_text(h_dir).trim().to_string();
            if !dir.is_empty() {
                next.default_download_dir = dir;
            }
            next.organize_by_category = is_checked(h_org);
            next.max_concurrent_downloads = get_ctrl_text(h_conc)
                .trim()
                .parse::<usize>()
                .unwrap_or(next.max_concurrent_downloads)
                .clamp(1, 16);
            next.default_connections_per_download = get_ctrl_text(h_conns)
                .trim()
                .parse::<u32>()
                .unwrap_or(next.default_connections_per_download)
                .clamp(1, 32);
            next.verify_checksum_on_complete = is_checked(h_sha);
            next.auto_remux_hls_with_ffmpeg = is_checked(h_hls);
            next.minimize_to_tray = is_checked(h_tray_chk);
            next.confirm_extension_downloads = is_checked(h_confirm_chk);
            next.clipboard_monitor = is_checked(h_clip_chk);
            next.proxy.enabled = is_checked(h_proxy_chk);
            next.proxy.url = get_ctrl_text(h_proxy_url).trim().to_string();
            *out_c.lock().unwrap() = Some(next);
            true
        }
        ID_CANCEL => true,
        _ => false,
    });

    unsafe {
        SetFocus(if focus_extension { h_tok } else { h_dir });
        let _ = h_rpc;
    }
    run_modal_loop(parent, hwnd, shell);
    let res = outcome.lock().unwrap().take();
    res
}

/// 5. Native Browser Extension "Download File Info" Confirmation Dialog.
/// Works even when Lanepull's main window is hibernated in Show Hidden Icons (^).
#[allow(clippy::too_many_arguments)]
pub fn show_confirm_capture_dialog(
    parent: HWND,
    parent_hidden: bool,
    icon: HICON,
    theme: ThemeMode,
    dpi: i32,
    settings: &AppSettings,
    prompt: &CapturePrompt,
) -> Option<ConfirmDialogOutcome> {
    const ID_URL: u16 = 101;
    const ID_NAME: u16 = 102;
    const ID_HLS: u16 = 103;
    const ID_DIR: u16 = 104;
    const ID_BROWSE: u16 = 105;
    const ID_CAT: u16 = 106;
    const ID_CONN: u16 = 107;
    const ID_LIMIT: u16 = 108;
    const ID_OPEN_MAIN: u16 = 109;
    const ID_LATER: u16 = 110;
    const ID_OK: u16 = 1;
    const ID_CANCEL: u16 = 2;

    let (hwnd, mut shell) = create_modal_host_ex(
        parent,
        "Download File Info — Lanepull",
        532,
        346,
        theme,
        dpi,
        parent_hidden,
        true,
        icon,
    );
    let fr = shell.font_reg;
    let fb = shell.font_bold;

    let size_txt = prompt
        .total_size
        .map(format_bytes)
        .unwrap_or_else(|| "Unknown size".to_string());
    let mode_txt = if prompt.kind == DownloadKind::Hls {
        format!("HLS Stream ({} segs)", prompt.hls_segment_count.unwrap_or(0))
    } else if prompt.accept_ranges {
        "Fast Multi-Lane (Resumable)".to_string()
    } else {
        "Single Stream".to_string()
    };
    let domain = extract_domain(&prompt.url);
    let header_summary = format!("Size: {}   ·   {}", size_txt, mode_txt);
    let sub_summary = format!(
        "Source: {}{}",
        domain,
        if prompt.has_cookies {
            "   ·   Login session protected"
        } else {
            ""
        }
    );

    add_ctrl(hwnd, "STATIC", &header_summary, 0, 0, 16, 12, 500, 18, 200, fb, dpi);
    add_ctrl(hwnd, "STATIC", &sub_summary, 0, 0, 16, 30, 500, 16, 201, fr, dpi);

    add_ctrl(hwnd, "STATIC", "Download URL", 0, 0, 16, 54, 500, 16, 202, fb, dpi);
    add_ctrl(
        hwnd,
        "EDIT",
        &prompt.url,
        (ES_AUTOHSCROLL | ES_READONLY) as u32 | WS_BORDER,
        0,
        16,
        72,
        500,
        24,
        ID_URL,
        fr,
        dpi,
    );

    let has_hls = !prompt.hls_variants.is_empty();
    let h_name;
    let h_hls_opt: Option<HWND>;
    if has_hls {
        add_ctrl(hwnd, "STATIC", "Save As (Filename)", 0, 0, 16, 104, 300, 16, 203, fb, dpi);
        h_name = add_ctrl(
            hwnd,
            "EDIT",
            &prompt.filename,
            ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP,
            0,
            16,
            122,
            300,
            26,
            ID_NAME,
            fr,
            dpi,
        );
        add_ctrl(hwnd, "STATIC", "HLS Quality", 0, 0, 326, 104, 190, 16, 204, fb, dpi);
        let hc = add_ctrl(
            hwnd,
            "COMBOBOX",
            "",
            CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP,
            0,
            326,
            122,
            190,
            160,
            ID_HLS,
            fr,
            dpi,
        );
        for v in &prompt.hls_variants {
            combo_add(hc, &v.label);
        }
        combo_set_sel(hc, 0);
        h_hls_opt = Some(hc);
    } else {
        add_ctrl(hwnd, "STATIC", "Save As (Filename)", 0, 0, 16, 104, 500, 16, 203, fb, dpi);
        h_name = add_ctrl(
            hwnd,
            "EDIT",
            &prompt.filename,
            ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP,
            0,
            16,
            122,
            500,
            26,
            ID_NAME,
            fr,
            dpi,
        );
        h_hls_opt = None;
    }

    add_ctrl(hwnd, "STATIC", "Save Folder", 0, 0, 16, 154, 404, 16, 205, fb, dpi);
    let h_dir = add_ctrl(
        hwnd,
        "EDIT",
        &prompt.save_dir,
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP,
        0,
        16,
        172,
        404,
        26,
        ID_DIR,
        fr,
        dpi,
    );
    add_btn(hwnd, "Browse...", 428, 172, 88, 26, ID_BROWSE, fr, dpi);

    let categories: [(FileCategory, &str); 7] = [
        (FileCategory::Videos, "Videos & Streams"),
        (FileCategory::Music, "Audio & Music"),
        (FileCategory::Archives, "Archives"),
        (FileCategory::Programs, "Programs"),
        (FileCategory::Documents, "Documents"),
        (FileCategory::Images, "Images"),
        (FileCategory::Other, "Other Files"),
    ];
    add_ctrl(hwnd, "STATIC", "Category", 0, 0, 16, 206, 158, 16, 206, fb, dpi);
    let h_cat = add_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP,
        0,
        16,
        224,
        158,
        180,
        ID_CAT,
        fr,
        dpi,
    );
    let mut init_cat_idx = 6i32;
    for (i, (c, lbl)) in categories.iter().enumerate() {
        combo_add(h_cat, lbl);
        if *c == prompt.category {
            init_cat_idx = i as i32;
        }
    }
    combo_set_sel(h_cat, init_cat_idx);

    let conn_opts: [u32; 6] = [1, 2, 4, 8, 16, 32];
    add_ctrl(hwnd, "STATIC", "Lanes", 0, 0, 186, 206, 148, 16, 207, fb, dpi);
    let h_conn = add_ctrl(
        hwnd,
        "COMBOBOX",
        "",
        CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP,
        0,
        186,
        224,
        148,
        160,
        ID_CONN,
        fr,
        dpi,
    );
    let mut init_conn_idx = 3i32;
    for (i, &c) in conn_opts.iter().enumerate() {
        combo_add(h_conn, &format!("{}x Parallel", c));
        if c == prompt.max_connections {
            init_conn_idx = i as i32;
        }
    }
    combo_set_sel(h_conn, init_conn_idx);

    add_ctrl(hwnd, "STATIC", "Speed Cap (MB/s, 0=Max)", 0, 0, 346, 206, 170, 16, 208, fb, dpi);
    let h_lim = add_ctrl(
        hwnd,
        "EDIT",
        "0",
        ES_AUTOHSCROLL as u32 | WS_BORDER | WS_TABSTOP,
        0,
        346,
        224,
        170,
        24,
        ID_LIMIT,
        fr,
        dpi,
    );

    let h_open_main = add_ctrl(
        hwnd,
        "BUTTON",
        "Show main Lanepull window when download starts",
        BS_AUTOCHECKBOX as u32 | WS_TABSTOP,
        0,
        16,
        260,
        420,
        20,
        ID_OPEN_MAIN,
        fr,
        dpi,
    );
    set_checked(h_open_main, !parent_hidden);

    add_btn(hwnd, "Download Later", 16, 296, 122, 32, ID_LATER, fr, dpi);
    add_btn(hwnd, "Cancel", 290, 296, 90, 32, ID_CANCEL, fr, dpi);
    add_btn(hwnd, "Start Download", 388, 296, 128, 32, ID_OK, fb, dpi);

    let settings_c = settings.clone();
    let variants_c = prompt.hls_variants.clone();
    let outcome: Arc<std::sync::Mutex<Option<ConfirmDialogOutcome>>> =
        Arc::new(std::sync::Mutex::new(None));
    let out_c = outcome.clone();

    shell.on_command = Box::new(move |dlg, id, code| match id {
        ID_BROWSE => {
            if let Some(dir) = browse_folder(dlg, "Select Save Folder") {
                set_ctrl_text(h_dir, &dir);
            }
            false
        }
        ID_CAT if code == CBN_SELCHANGE as u16 => {
            if settings_c.organize_by_category {
                let idx = combo_sel(h_cat).clamp(0, (categories.len() - 1) as i32) as usize;
                let cat = categories[idx].0;
                let resolved = settings_c.resolve_save_dir(None, cat);
                set_ctrl_text(h_dir, &resolved.to_string_lossy());
            }
            false
        }
        ID_OK | ID_LATER => {
            let auto_start = id == ID_OK;
            let cat_idx = combo_sel(h_cat).clamp(0, (categories.len() - 1) as i32) as usize;
            let conn_idx = combo_sel(h_conn).clamp(0, (conn_opts.len() - 1) as i32) as usize;
            let limit_mb = get_ctrl_text(h_lim).trim().parse::<f64>().unwrap_or(0.0).max(0.0);
            let limit_bps = if limit_mb > 0.0 {
                Some((limit_mb * 1024.0 * 1024.0) as u64)
            } else {
                None
            };
            let override_url = h_hls_opt.and_then(|hc| {
                let vi = combo_sel(hc);
                if vi >= 0 && (vi as usize) < variants_c.len() {
                    Some(variants_c[vi as usize].url.clone())
                } else {
                    None
                }
            });

            *out_c.lock().unwrap() = Some(ConfirmDialogOutcome {
                request: ConfirmCaptureRequest {
                    url: override_url,
                    filename: opt_non_empty(get_ctrl_text(h_name)),
                    save_dir: opt_non_empty(get_ctrl_text(h_dir)),
                    category: Some(categories[cat_idx].0),
                    max_connections: Some(conn_opts[conn_idx]),
                    speed_limit_bps: limit_bps,
                    auto_start,
                },
                open_main_window: is_checked(h_open_main),
            });
            true
        }
        ID_CANCEL => true,
        _ => false,
    });

    unsafe { SetFocus(h_name); }
    run_modal_loop_ex(parent, hwnd, shell, parent_hidden);
    let res = outcome.lock().unwrap().take();
    res
}

fn opt_non_empty(s: String) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}
