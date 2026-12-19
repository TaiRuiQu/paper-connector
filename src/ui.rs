use crate::config::normalize_server_url;
use crate::oauth::open_browser;
use crate::protocol::{Command, ConnectionStatus, PermissionMode};
use crate::state::{SharedState, WM_APP_APPROVAL, WM_APP_REFRESH};
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::ptr;
use tokio::sync::mpsc::UnboundedSender;
use windows_sys::Win32::Foundation::{
    GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{CreateBitmap, CreateFontW, DeleteObject, HFONT, HGDIOBJ};
use windows_sys::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::{
    InitCommonControlsEx, BST_CHECKED, BST_UNCHECKED, ICC_STANDARD_CLASSES, INITCOMMONCONTROLSEX,
};
use windows_sys::Win32::UI::HiDpi::{
    GetDpiForWindow, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::Shell::{
    SHBrowseForFolderW, SHGetPathFromIDListW, Shell_NotifyIconW, BIF_NEWDIALOGSTYLE,
    BIF_RETURNONLYFSDIRS, BROWSEINFOW, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO,
    NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DestroyWindow, DispatchMessageW, GetCursorPos, GetMessageW, GetWindowLongPtrW,
    GetWindowTextLengthW, GetWindowTextW, LoadCursorW, MessageBoxW, PostQuitMessage,
    RegisterClassExW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW, SetWindowTextW,
    ShowWindow, TrackPopupMenu, TranslateMessage, BM_SETCHECK, BS_AUTORADIOBUTTON, BS_GROUPBOX,
    BS_PUSHBUTTON, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, ES_AUTOHSCROLL, ES_AUTOVSCROLL,
    ES_MULTILINE, ES_READONLY, GWLP_USERDATA, HICON, IDC_ARROW, MB_ICONERROR, MB_ICONWARNING,
    MB_OK, MB_YESNO, MF_CHECKED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG, SW_HIDE, SW_RESTORE,
    SW_SHOW, TPM_BOTTOMALIGN, TPM_LEFTALIGN, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY,
    WM_SETFONT, WNDCLASSEXW, WS_BORDER, WS_CAPTION, WS_CHILD, WS_EX_CLIENTEDGE, WS_GROUP,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE, WS_VSCROLL,
};

const SS_LEFT: u32 = 0;

const WM_TRAY: u32 = 0x8010;
const TRAY_ID: u32 = 1;

const ID_SERVER_EDIT: isize = 101;
const ID_BTN_LOGIN: isize = 102;
const ID_BTN_RECONNECT: isize = 103;
const ID_BTN_LOGOUT: isize = 104;
const ID_BTN_OPEN_WEB: isize = 105;
const ID_RADIO_APPROVE: isize = 106;
const ID_RADIO_FULL: isize = 107;
const ID_CWD_EDIT: isize = 108;
const ID_BTN_BROWSE_CWD: isize = 109;
const ID_BTN_SAVE_CFG: isize = 110;
const ID_STATUS_LABEL: isize = 111;
const ID_TELEMETRY_LABEL: isize = 112;
const ID_APPROVAL_HEADER: isize = 113;
const ID_APPROVAL_TEXT: isize = 114;
const ID_BTN_APPROVE: isize = 115;
const ID_BTN_DENY: isize = 116;
const ID_BTN_CANCEL_ACTIVE: isize = 117;
const ID_LOG_EDIT: isize = 118;

const ID_MENU_SHOW: isize = 201;
const ID_MENU_APPROVE: isize = 202;
const ID_MENU_FULL: isize = 203;
const ID_MENU_WEB: isize = 204;
const ID_MENU_EXIT: isize = 205;

struct UiContext {
    state: SharedState,
    cmd_tx: UnboundedSender<Command>,
    hinstance: HINSTANCE,
    font: HFONT,
    bold_font: HFONT,
    mono_font: HFONT,
    icon: HICON,
    tray_added: bool,
    last_pending_id: Option<String>,
    controls: UiControls,
}

#[derive(Default)]
struct UiControls {
    status_label: HWND,
    server_edit: HWND,
    btn_login: HWND,
    btn_reconnect: HWND,
    btn_logout: HWND,
    btn_open_web: HWND,
    radio_approve: HWND,
    radio_full: HWND,
    cwd_edit: HWND,
    btn_browse_cwd: HWND,
    btn_save_cfg: HWND,
    telemetry_label: HWND,
    approval_header: HWND,
    approval_text: HWND,
    btn_approve: HWND,
    btn_deny: HWND,
    btn_cancel_active: HWND,
    log_edit: HWND,
}

fn wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn set_text(hwnd: HWND, text: &str) {
    let w = wide(text);
    unsafe {
        SetWindowTextW(hwnd, w.as_ptr());
    }
}

fn get_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len as usize) + 1];
        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        String::from_utf16_lossy(&buf[..n.max(0) as usize])
    }
}

fn create_ui_font(dpi: u32, height_pt: i32, bold: bool, name: &str) -> HFONT {
    let px = -((height_pt * dpi as i32) / 72);
    let wname = wide(name);
    unsafe {
        CreateFontW(
            px,
            0,
            0,
            0,
            if bold { 600 } else { 400 },
            0,
            0,
            0,
            1, // DEFAULT_CHARSET
            0,
            0,
            5, // CLEARTYPE_QUALITY
            0,
            wname.as_ptr(),
        )
    }
}

fn create_app_icon() -> HICON {
    // 32x32 crisp dark-emerald rounded-square badge with white "P" glyph
    let size = 32usize;
    let mut pixels = vec![0u8; size * size * 4];
    for y in 0..size {
        for x in 0..size {
            let idx = (y * size + x) * 4;
            let dx = if x < 6 {
                6 - x
            } else if x >= 26 {
                x - 25
            } else {
                0
            };
            let dy = if y < 6 {
                6 - y
            } else if y >= 26 {
                y - 25
            } else {
                0
            };
            let inside = dx * dx + dy * dy <= 36;
            if !inside {
                continue;
            }
            let in_p = (x >= 10 && x <= 13 && y >= 8 && y <= 23)
                || (x >= 13 && x <= 21 && (y >= 8 && y <= 11 || y >= 15 && y <= 17))
                || (x >= 19 && x <= 22 && y >= 9 && y <= 16);
            if in_p {
                pixels[idx] = 255;
                pixels[idx + 1] = 255;
                pixels[idx + 2] = 255;
                pixels[idx + 3] = 255;
            } else {
                // BGRA for #15803d
                pixels[idx] = 61;
                pixels[idx + 1] = 128;
                pixels[idx + 2] = 21;
                pixels[idx + 3] = 255;
            }
        }
    }
    unsafe {
        let color_bmp = CreateBitmap(size as i32, size as i32, 1, 32, pixels.as_ptr() as *const _);
        let mask = vec![0u8; size * size / 8];
        let mask_bmp = CreateBitmap(size as i32, size as i32, 1, 1, mask.as_ptr() as *const _);
        let info = windows_sys::Win32::UI::WindowsAndMessaging::ICONINFO {
            fIcon: 1,
            xHotspot: 0,
            yHotspot: 0,
            hbmMask: mask_bmp,
            hbmColor: color_bmp,
        };
        let icon = CreateIconIndirect(&info);
        DeleteObject(color_bmp as HGDIOBJ);
        DeleteObject(mask_bmp as HGDIOBJ);
        icon
    }
}

fn s(px: i32, dpi: u32) -> i32 {
    (px * dpi as i32 + 48) / 96
}

fn make_ctrl(
    parent: HWND,
    hinstance: HINSTANCE,
    class: &str,
    text: &str,
    style: u32,
    ex_style: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    id: isize,
    font: HFONT,
) -> HWND {
    let wclass = wide(class);
    let wtext = wide(text);
    unsafe {
        let ctrl = CreateWindowExW(
            ex_style,
            wclass.as_ptr(),
            wtext.as_ptr(),
            style | WS_CHILD | WS_VISIBLE,
            x,
            y,
            w,
            h,
            parent,
            id as _,
            hinstance,
            ptr::null(),
        );
        if !ctrl.is_null() && !font.is_null() {
            SendMessageW(ctrl, WM_SETFONT, font as WPARAM, 1);
        }
        ctrl
    }
}

fn build_controls(hwnd: HWND, ctx: &mut UiContext) {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    ctx.font = create_ui_font(dpi, 9, false, "Microsoft YaHei UI");
    ctx.bold_font = create_ui_font(dpi, 9, true, "Microsoft YaHei UI");
    ctx.mono_font = create_ui_font(dpi, 9, false, "Consolas");

    let hi = ctx.hinstance;
    let f = ctx.font;
    let fb = ctx.bold_font;
    let fm = ctx.mono_font;
    let mut c = UiControls::default();

    let pad = s(14, dpi);
    let w = s(580, dpi);
    let mut y = s(12, dpi);

    // Account & connection section
    make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "账号与连接",
        BS_GROUPBOX as u32,
        0,
        pad,
        y,
        w,
        s(112, dpi),
        0,
        fb,
    );
    c.status_label = make_ctrl(
        hwnd,
        hi,
        "STATIC",
        "状态：初始化…",
        SS_LEFT,
        0,
        pad + s(12, dpi),
        y + s(22, dpi),
        w - s(24, dpi),
        s(20, dpi),
        ID_STATUS_LABEL,
        fb,
    );
    make_ctrl(
        hwnd,
        hi,
        "STATIC",
        "站点地址：",
        SS_LEFT,
        0,
        pad + s(12, dpi),
        y + s(48, dpi),
        s(70, dpi),
        s(20, dpi),
        0,
        f,
    );
    c.server_edit = make_ctrl(
        hwnd,
        hi,
        "EDIT",
        "",
        ES_AUTOHSCROLL as u32 | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        pad + s(84, dpi),
        y + s(45, dpi),
        s(310, dpi),
        s(24, dpi),
        ID_SERVER_EDIT,
        f,
    );
    c.btn_save_cfg = make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "保存配置",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        pad + s(402, dpi),
        y + s(44, dpi),
        s(80, dpi),
        s(26, dpi),
        ID_BTN_SAVE_CFG,
        f,
    );
    c.btn_open_web = make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "打开网页端",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        pad + s(488, dpi),
        y + s(44, dpi),
        s(80, dpi),
        s(26, dpi),
        ID_BTN_OPEN_WEB,
        f,
    );

    c.btn_login = make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "OAuth 登录",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        pad + s(12, dpi),
        y + s(76, dpi),
        s(110, dpi),
        s(27, dpi),
        ID_BTN_LOGIN,
        f,
    );
    c.btn_reconnect = make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "重新连接",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        pad + s(130, dpi),
        y + s(76, dpi),
        s(95, dpi),
        s(27, dpi),
        ID_BTN_RECONNECT,
        f,
    );
    c.btn_logout = make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "退出登录",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        pad + s(233, dpi),
        y + s(76, dpi),
        s(95, dpi),
        s(27, dpi),
        ID_BTN_LOGOUT,
        f,
    );

    y += s(122, dpi);

    // Permission mode & cwd
    make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "权限模式与工作目录（Auto Mode 请在网页端选择审批模型）",
        BS_GROUPBOX as u32,
        0,
        pad,
        y,
        w,
        s(96, dpi),
        0,
        fb,
    );
    c.radio_approve = make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "Approve（逐步审批，每步操作需手动同意）",
        BS_AUTORADIOBUTTON as u32 | WS_GROUP | WS_TABSTOP,
        0,
        pad + s(12, dpi),
        y + s(22, dpi),
        s(280, dpi),
        s(22, dpi),
        ID_RADIO_APPROVE,
        f,
    );
    c.radio_full = make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "Full Access（完全权限，免审批直接执行）",
        BS_AUTORADIOBUTTON as u32 | WS_TABSTOP,
        0,
        pad + s(296, dpi),
        y + s(22, dpi),
        s(272, dpi),
        s(22, dpi),
        ID_RADIO_FULL,
        f,
    );
    make_ctrl(
        hwnd,
        hi,
        "STATIC",
        "默认目录：",
        SS_LEFT,
        0,
        pad + s(12, dpi),
        y + s(56, dpi),
        s(70, dpi),
        s(20, dpi),
        0,
        f,
    );
    c.cwd_edit = make_ctrl(
        hwnd,
        hi,
        "EDIT",
        "",
        ES_AUTOHSCROLL as u32 | WS_TABSTOP,
        WS_EX_CLIENTEDGE,
        pad + s(84, dpi),
        y + s(53, dpi),
        s(398, dpi),
        s(24, dpi),
        ID_CWD_EDIT,
        f,
    );
    c.btn_browse_cwd = make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "选择…",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        pad + s(488, dpi),
        y + s(52, dpi),
        s(80, dpi),
        s(26, dpi),
        ID_BTN_BROWSE_CWD,
        f,
    );

    y += s(106, dpi);

    // Telemetry strip
    c.telemetry_label = make_ctrl(
        hwnd,
        hi,
        "STATIC",
        "本机遥测：等待采集…",
        SS_LEFT,
        0,
        pad,
        y,
        w,
        s(20, dpi),
        ID_TELEMETRY_LABEL,
        f,
    );

    y += s(26, dpi);

    // Pending approval box
    make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "待审批操作",
        BS_GROUPBOX as u32,
        0,
        pad,
        y,
        w,
        s(142, dpi),
        0,
        fb,
    );
    c.approval_header = make_ctrl(
        hwnd,
        hi,
        "STATIC",
        "当前没有待审批的本地操作。",
        SS_LEFT,
        0,
        pad + s(12, dpi),
        y + s(20, dpi),
        w - s(24, dpi),
        s(18, dpi),
        ID_APPROVAL_HEADER,
        fb,
    );
    c.approval_text = make_ctrl(
        hwnd,
        hi,
        "EDIT",
        "",
        ES_MULTILINE as u32 | ES_READONLY as u32 | ES_AUTOVSCROLL as u32 | WS_VSCROLL | WS_BORDER,
        0,
        pad + s(12, dpi),
        y + s(42, dpi),
        w - s(24, dpi),
        s(62, dpi),
        ID_APPROVAL_TEXT,
        fm,
    );
    c.btn_approve = make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "允许执行",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        pad + s(12, dpi),
        y + s(109, dpi),
        s(95, dpi),
        s(26, dpi),
        ID_BTN_APPROVE,
        f,
    );
    c.btn_deny = make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "拒绝",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        pad + s(115, dpi),
        y + s(109, dpi),
        s(85, dpi),
        s(26, dpi),
        ID_BTN_DENY,
        f,
    );
    c.btn_cancel_active = make_ctrl(
        hwnd,
        hi,
        "BUTTON",
        "中止当前运行中的命令",
        BS_PUSHBUTTON as u32 | WS_TABSTOP,
        0,
        pad + s(418, dpi),
        y + s(109, dpi),
        s(150, dpi),
        s(26, dpi),
        ID_BTN_CANCEL_ACTIVE,
        f,
    );

    y += s(152, dpi);

    // Log box
    make_ctrl(
        hwnd,
        hi,
        "STATIC",
        "运行日志：",
        SS_LEFT,
        0,
        pad,
        y,
        s(120, dpi),
        s(18, dpi),
        0,
        fb,
    );
    y += s(20, dpi);
    c.log_edit = make_ctrl(
        hwnd,
        hi,
        "EDIT",
        "",
        ES_MULTILINE as u32 | ES_READONLY as u32 | ES_AUTOVSCROLL as u32 | WS_VSCROLL | WS_BORDER,
        0,
        pad,
        y,
        w,
        s(138, dpi),
        ID_LOG_EDIT,
        fm,
    );

    {
        let guard = ctx.state.lock().unwrap();
        set_text(c.server_edit, &guard.config.server_url);
        set_text(c.cwd_edit, &guard.config.cwd);
    }
    ctx.controls = c;
}

fn format_gb(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / (1024.0 * 1024.0 * 1024.0))
}

fn refresh_ui(hwnd: HWND, ctx: &mut UiContext, alert_approval: bool) {
    let (
        status_line,
        is_connected,
        is_signed_out,
        mode,
        telemetry_line,
        pending_first,
        pending_count,
        has_active,
        log_text,
    ) = {
        let guard = ctx.state.lock().unwrap();
        let user_part = guard
            .user_name
            .as_deref()
            .map(|u| format!(" · 用户：{u}"))
            .unwrap_or_default();
        let status_line = format!(
            "状态：{} · {}{}",
            guard.status.label(),
            guard.config.mode.label(),
            user_part
        );
        let is_connected = guard.status == ConnectionStatus::Connected;
        let is_signed_out = matches!(guard.status, ConnectionStatus::SignedOut);
        let t = &guard.telemetry;
        let telemetry_line = if t.memory_total_bytes > 0 {
            format!(
                "本机遥测：CPU {:.1}%  |  内存 {} / {}  |  磁盘可用 {}  |  运行中任务 {}",
                t.cpu_percent,
                format_gb(t.memory_used_bytes),
                format_gb(t.memory_total_bytes),
                format_gb(t.disk_free_bytes),
                guard.active_calls.len()
            )
        } else {
            "本机遥测：正在采集中…".to_string()
        };
        let pending_first = guard.pending.first().cloned();
        let pending_count = guard.pending.len();
        let has_active = !guard.active_calls.is_empty();
        let log_text = guard
            .logs
            .iter()
            .map(|l| format!("[{}] {}", l.time, l.text))
            .collect::<Vec<_>>()
            .join("\r\n");
        (
            status_line,
            is_connected,
            is_signed_out,
            guard.config.mode,
            telemetry_line,
            pending_first,
            pending_count,
            has_active,
            log_text,
        )
    };

    let c = &ctx.controls;
    set_text(c.status_label, &status_line);
    set_text(c.telemetry_label, &telemetry_line);
    set_text(c.log_edit, &log_text);

    unsafe {
        SendMessageW(
            c.radio_approve,
            BM_SETCHECK,
            if mode == PermissionMode::Approve {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            } as WPARAM,
            0,
        );
        SendMessageW(
            c.radio_full,
            BM_SETCHECK,
            if mode == PermissionMode::FullAccess {
                BST_CHECKED
            } else {
                BST_UNCHECKED
            } as WPARAM,
            0,
        );
        EnableWindow(c.btn_reconnect, if is_signed_out { 0 } else { 1 });
        EnableWindow(c.btn_logout, if is_signed_out { 0 } else { 1 });
        EnableWindow(c.btn_cancel_active, if has_active { 1 } else { 0 });
    }

    if let Some(p) = &pending_first {
        let header = if pending_count > 1 {
            format!(
                "{}（{}） — 还有 {} 项等待审批",
                p.summary,
                p.received_at,
                pending_count - 1
            )
        } else {
            format!("{}（{}）", p.summary, p.received_at)
        };
        let body = format!(
            "{}\r\n{}",
            p.action,
            serde_json::to_string_pretty(&p.input)
                .unwrap_or_default()
                .replace('\n', "\r\n")
        );
        set_text(c.approval_header, &header);
        if ctx.last_pending_id.as_deref() != Some(&p.call_id) {
            set_text(c.approval_text, &body);
        }
        unsafe {
            EnableWindow(c.btn_approve, 1);
            EnableWindow(c.btn_deny, 1);
        }
        let changed = ctx.last_pending_id.as_deref() != Some(&p.call_id);
        if changed {
            ctx.last_pending_id = Some(p.call_id.clone());
        }
        if changed && alert_approval {
            show_tray_balloon(hwnd, ctx, "Paper 需要本地操作审批", &p.summary);
            unsafe {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
        }
    } else {
        ctx.last_pending_id = None;
        set_text(c.approval_header, "当前没有待审批的本地操作。");
        set_text(c.approval_text, "");
        unsafe {
            EnableWindow(c.btn_approve, 0);
            EnableWindow(c.btn_deny, 0);
        }
    }

    update_tray_tip(
        hwnd,
        ctx,
        if is_connected {
            "Paper Local Connector（已连接）"
        } else {
            "Paper Local Connector（未连接）"
        },
    );
}

fn fill_wide_buf(dst: &mut [u16], src: &str) {
    let encoded: Vec<u16> = OsStr::new(src).encode_wide().collect();
    let copy_len = encoded.len().min(dst.len().saturating_sub(1));
    dst.fill(0);
    dst[..copy_len].copy_from_slice(&encoded[..copy_len]);
}

fn add_tray_icon(hwnd: HWND, ctx: &mut UiContext) {
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    nid.uCallbackMessage = WM_TRAY;
    nid.hIcon = ctx.icon;
    fill_wide_buf(&mut nid.szTip, "Paper Local Connector");
    unsafe {
        if Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
            ctx.tray_added = true;
        }
    }
}

fn update_tray_tip(hwnd: HWND, ctx: &UiContext, tip: &str) {
    if !ctx.tray_added {
        return;
    }
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    nid.uFlags = NIF_TIP;
    fill_wide_buf(&mut nid.szTip, tip);
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn show_tray_balloon(hwnd: HWND, ctx: &UiContext, title: &str, msg: &str) {
    if !ctx.tray_added {
        return;
    }
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    nid.uFlags = NIF_INFO;
    nid.dwInfoFlags = NIIF_INFO;
    fill_wide_buf(&mut nid.szInfoTitle, title);
    fill_wide_buf(&mut nid.szInfo, msg);
    unsafe {
        Shell_NotifyIconW(NIM_MODIFY, &nid);
    }
}

fn remove_tray_icon(hwnd: HWND, ctx: &mut UiContext) {
    if !ctx.tray_added {
        return;
    }
    let mut nid: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
    nid.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
    nid.hWnd = hwnd;
    nid.uID = TRAY_ID;
    unsafe {
        Shell_NotifyIconW(NIM_DELETE, &nid);
    }
    ctx.tray_added = false;
}

fn show_tray_menu(hwnd: HWND, ctx: &UiContext) {
    let mode = ctx.state.lock().unwrap().config.mode;
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let s_show = wide("显示主窗口");
        let s_approve = wide("Approve（逐步审批）");
        let s_full = wide("Full Access（完全权限）");
        let s_web = wide("打开网页监控面板");
        let s_exit = wide("退出");

        AppendMenuW(menu, MF_STRING, ID_MENU_SHOW as usize, s_show.as_ptr());
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
        AppendMenuW(
            menu,
            MF_STRING
                | if mode == PermissionMode::Approve {
                    MF_CHECKED
                } else {
                    0
                },
            ID_MENU_APPROVE as usize,
            s_approve.as_ptr(),
        );
        AppendMenuW(
            menu,
            MF_STRING
                | if mode == PermissionMode::FullAccess {
                    MF_CHECKED
                } else {
                    0
                },
            ID_MENU_FULL as usize,
            s_full.as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, ptr::null());
        AppendMenuW(menu, MF_STRING, ID_MENU_WEB as usize, s_web.as_ptr());
        AppendMenuW(menu, MF_STRING, ID_MENU_EXIT as usize, s_exit.as_ptr());

        let mut pt = POINT { x: 0, y: 0 };
        GetCursorPos(&mut pt);
        SetForegroundWindow(hwnd);
        TrackPopupMenu(
            menu,
            TPM_LEFTALIGN | TPM_BOTTOMALIGN,
            pt.x,
            pt.y,
            0,
            hwnd,
            ptr::null(),
        );
        DestroyMenu(menu);
        let _ = MF_GRAYED;
    }
}

fn pick_folder(hwnd: HWND) -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let title = wide("选择默认工作目录");
        let mut bi: BROWSEINFOW = std::mem::zeroed();
        bi.hwndOwner = hwnd;
        bi.lpszTitle = title.as_ptr();
        bi.ulFlags = BIF_RETURNONLYFSDIRS | BIF_NEWDIALOGSTYLE;
        let pidl = SHBrowseForFolderW(&mut bi);
        if pidl.is_null() {
            return None;
        }
        let mut path_buf = vec![0u16; 4096];
        let ok = SHGetPathFromIDListW(pidl, path_buf.as_mut_ptr());
        CoTaskMemFree(pidl as *const _);
        if ok == 0 {
            return None;
        }
        let len = path_buf
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(path_buf.len());
        Some(String::from_utf16_lossy(&path_buf[..len]))
    }
}

fn confirm_full_access(hwnd: HWND) -> bool {
    let text = wide(
        "开启 Full Access 后，模型可不经确认在本机执行命令、读写文件和截屏。重启或重新登录同一账号后，此设置仍然生效。\n\n确定要切换到 Full Access 吗？",
    );
    let title = wide("安全确认");
    unsafe {
        MessageBoxW(
            hwnd,
            text.as_ptr(),
            title.as_ptr(),
            MB_YESNO | MB_ICONWARNING,
        ) == 6
    }
}

fn show_error(hwnd: HWND, msg: &str) {
    let text = wide(msg);
    let title = wide("提示");
    unsafe {
        MessageBoxW(hwnd, text.as_ptr(), title.as_ptr(), MB_OK | MB_ICONERROR);
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_CREATE {
        let cs = &*(lparam as *const windows_sys::Win32::UI::WindowsAndMessaging::CREATESTRUCTW);
        let ctx_ptr = cs.lpCreateParams as *mut UiContext;
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx_ptr as isize);
        let ctx = &mut *ctx_ptr;
        {
            let mut guard = ctx.state.lock().unwrap();
            guard.hwnd = hwnd as isize;
        }
        build_controls(hwnd, ctx);
        add_tray_icon(hwnd, ctx);
        refresh_ui(hwnd, ctx, false);
        return 0;
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut UiContext;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    let ctx = &mut *ptr;

    match msg {
        WM_APP_REFRESH => {
            refresh_ui(hwnd, ctx, false);
            0
        }
        WM_APP_APPROVAL => {
            refresh_ui(hwnd, ctx, true);
            0
        }
        WM_TRAY => {
            let ev = (lparam & 0xFFFF) as u32;
            const WM_LBUTTONDBLCLK: u32 = 0x0203;
            const WM_RBUTTONUP: u32 = 0x0205;
            if ev == WM_LBUTTONDBLCLK {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            } else if ev == WM_RBUTTONUP {
                show_tray_menu(hwnd, ctx);
            }
            0
        }
        WM_COMMAND => {
            let id = (wparam & 0xFFFF) as isize;
            match id {
                ID_BTN_LOGIN => {
                    let server = get_text(ctx.controls.server_edit);
                    let cwd = get_text(ctx.controls.cwd_edit);
                    if let Err(err) = normalize_server_url(&server) {
                        show_error(hwnd, &err);
                        return 0;
                    }
                    let _ = ctx.cmd_tx.send(Command::UpdateConfig {
                        server_url: server,
                        cwd,
                    });
                    let _ = ctx.cmd_tx.send(Command::Login);
                }
                ID_BTN_RECONNECT => {
                    let _ = ctx.cmd_tx.send(Command::Reconnect);
                }
                ID_BTN_LOGOUT => {
                    let _ = ctx.cmd_tx.send(Command::Logout);
                }
                ID_BTN_OPEN_WEB | ID_MENU_WEB => {
                    let url = ctx.state.lock().unwrap().config.server_url.clone();
                    open_browser(&format!("{url}/chat/"));
                }
                ID_BTN_SAVE_CFG => {
                    let server = get_text(ctx.controls.server_edit);
                    let cwd = get_text(ctx.controls.cwd_edit);
                    match normalize_server_url(&server) {
                        Ok(normalized) => {
                            set_text(ctx.controls.server_edit, &normalized);
                            let _ = ctx.cmd_tx.send(Command::UpdateConfig {
                                server_url: normalized,
                                cwd,
                            });
                        }
                        Err(err) => show_error(hwnd, &err),
                    }
                }
                ID_BTN_BROWSE_CWD => {
                    if let Some(folder) = pick_folder(hwnd) {
                        set_text(ctx.controls.cwd_edit, &folder);
                        let server = get_text(ctx.controls.server_edit);
                        let _ = ctx.cmd_tx.send(Command::UpdateConfig {
                            server_url: server,
                            cwd: folder,
                        });
                    }
                }
                ID_RADIO_APPROVE | ID_MENU_APPROVE => {
                    let _ = ctx.cmd_tx.send(Command::SetMode(PermissionMode::Approve));
                }
                ID_RADIO_FULL | ID_MENU_FULL => {
                    let current_mode = ctx.state.lock().unwrap().config.mode;
                    if current_mode != PermissionMode::FullAccess {
                        if confirm_full_access(hwnd) {
                            let _ = ctx
                                .cmd_tx
                                .send(Command::SetMode(PermissionMode::FullAccess));
                        } else {
                            refresh_ui(hwnd, ctx, false);
                        }
                    }
                }
                ID_BTN_APPROVE => {
                    let call_id = ctx.last_pending_id.clone();
                    if let Some(id) = call_id {
                        let _ = ctx.cmd_tx.send(Command::DecideApproval {
                            call_id: id,
                            approve: true,
                        });
                    }
                }
                ID_BTN_DENY => {
                    let call_id = ctx.last_pending_id.clone();
                    if let Some(id) = call_id {
                        let _ = ctx.cmd_tx.send(Command::DecideApproval {
                            call_id: id,
                            approve: false,
                        });
                    }
                }
                ID_BTN_CANCEL_ACTIVE => {
                    let _ = ctx.cmd_tx.send(Command::CancelActive);
                }
                ID_MENU_SHOW => {
                    ShowWindow(hwnd, SW_RESTORE);
                    SetForegroundWindow(hwnd);
                }
                ID_MENU_EXIT => {
                    let _ = ctx.cmd_tx.send(Command::Shutdown);
                    DestroyWindow(hwnd);
                }
                _ => {}
            }
            0
        }
        WM_CLOSE => {
            ShowWindow(hwnd, SW_HIDE);
            show_tray_balloon(
                hwnd,
                ctx,
                "Paper Local Connector 已最小化到托盘",
                "程序仍在后台运行，右键托盘图标可退出或切换模式。",
            );
            0
        }
        WM_DESTROY => {
            {
                let mut guard = ctx.state.lock().unwrap();
                guard.hwnd = 0;
            }
            remove_tray_icon(hwnd, ctx);
            if !ctx.font.is_null() {
                DeleteObject(ctx.font as HGDIOBJ);
            }
            if !ctx.bold_font.is_null() {
                DeleteObject(ctx.bold_font as HGDIOBJ);
            }
            if !ctx.mono_font.is_null() {
                DeleteObject(ctx.mono_font as HGDIOBJ);
            }
            if !ctx.icon.is_null() {
                DestroyIcon(ctx.icon);
            }
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

pub fn run_ui(state: SharedState, cmd_tx: UnboundedSender<Command>) {
    unsafe {
        SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let icc = INITCOMMONCONTROLSEX {
            dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_STANDARD_CLASSES,
        };
        InitCommonControlsEx(&icc);

        let hinstance = GetModuleHandleW(ptr::null());
        let icon = create_app_icon();
        let class_name = wide("PaperLocalConnectorWindow");
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wnd_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: icon,
            hCursor: LoadCursorW(ptr::null_mut(), IDC_ARROW),
            hbrBackground: (windows_sys::Win32::Graphics::Gdi::COLOR_BTNFACE + 1) as _,
            lpszMenuName: ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: icon,
        };
        if RegisterClassExW(&wc) == 0 {
            let _ = GetLastError();
            return;
        }

        let ctx = Box::new(UiContext {
            state,
            cmd_tx,
            hinstance,
            font: ptr::null_mut(),
            bold_font: ptr::null_mut(),
            mono_font: ptr::null_mut(),
            icon,
            tray_added: false,
            last_pending_id: None,
            controls: UiControls::default(),
        });
        let ctx_ptr = Box::into_raw(ctx);

        let title = wide("Paper Local Connector");
        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX;
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            style,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            626,
            630,
            ptr::null_mut(),
            ptr::null_mut(),
            hinstance,
            ctx_ptr as *const _,
        );
        if hwnd.is_null() {
            drop(Box::from_raw(ctx_ptr));
            return;
        }

        let dpi = GetDpiForWindow(hwnd).max(96);
        windows_sys::Win32::UI::WindowsAndMessaging::SetWindowPos(
            hwnd,
            ptr::null_mut(),
            0,
            0,
            s(626, dpi),
            s(630, dpi),
            windows_sys::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                | windows_sys::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
        );
        ShowWindow(hwnd, SW_SHOW);

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, ptr::null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        drop(Box::from_raw(ctx_ptr));
    }
}
