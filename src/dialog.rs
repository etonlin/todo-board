//! Small native auxiliary windows. The board itself has no title bar.
use crate::{
    model::{MAX_FONT_SIZE, MAX_ROW_SPACING, MIN_FONT_SIZE, MIN_ROW_SPACING, State, Theme},
    paint::wide,
};
use std::{
    cell::RefCell,
    ptr::{null, null_mut},
};
use windows_sys::Win32::{
    Foundation::*,
    Graphics::Gdi::*,
    UI::{
        HiDpi::GetDpiForWindow,
        Input::KeyboardAndMouse::{EnableWindow, SetFocus},
        WindowsAndMessaging::*,
    },
};

pub const WM_RESTORE: u32 = WM_APP + 12;
pub const WM_THEME: u32 = WM_APP + 13;
pub const WM_TYPOGRAPHY: u32 = WM_APP + 14;
const CLASS: windows_sys::core::PCWSTR = windows_sys::core::w!("TodoBoard.NativeDialog");
const LIST: usize = 101;
const RESTORE: usize = 102;
const CLOSE: usize = 103;
const GLASS: usize = 104;
const GRAPHITE: usize = 105;
const FONT_SIZE: usize = 106;
const ROW_SPACING: usize = 107;

struct Info {
    owner: HWND,
    hwnd: HWND,
    list: HWND,
    detail: HWND,
    apply: HWND,
    font_size: HWND,
    row_spacing: HWND,
    rows: Vec<(u64, String, String)>,
    font: HFONT,
}
thread_local! { static DIALOG: RefCell<Option<Info>> = const { RefCell::new(None) }; }

pub fn register(instance: HINSTANCE) -> bool {
    let class = WNDCLASSW {
        lpfnWndProc: Some(proc),
        hInstance: instance,
        hCursor: unsafe { LoadCursorW(null_mut(), IDC_ARROW) },
        hbrBackground: (COLOR_BTNFACE + 1) as HBRUSH,
        lpszClassName: CLASS,
        ..WNDCLASSW::default()
    };
    unsafe { RegisterClassW(&class) != 0 }
}

pub fn open(owner: HWND, instance: HINSTANCE, state: &State, archive: bool) {
    if let Some(hwnd) = DIALOG.with(|d| d.borrow().as_ref().map(|x| x.hwnd)) {
        unsafe {
            SetForegroundWindow(hwnd);
        }
        return;
    }
    let mut rc = RECT::default();
    let dpi = unsafe { GetDpiForWindow(owner) }.max(96) as i32;
    let s = |v: i32| (v * dpi + 48) / 96;
    unsafe {
        GetWindowRect(owner, &mut rc);
    }
    let title = wide(if archive { "归档待办" } else { "设置" });
    let (width, height) = if archive { (490, 414) } else { (342, 278) };
    let window = unsafe {
        CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            CLASS,
            title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            s(width),
            s(height),
            owner,
            null_mut(),
            instance,
            null(),
        )
    };
    if window.is_null() {
        return;
    }
    let mut work = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..MONITORINFO::default()
    };
    unsafe {
        GetMonitorInfoW(
            MonitorFromWindow(owner, MONITOR_DEFAULTTONEAREST),
            &mut work,
        );
    }
    let b = work.rcWork;
    unsafe {
        SetWindowPos(
            window,
            HWND_TOPMOST,
            (rc.left - s(60)).clamp(b.left, (b.right - s(width)).max(b.left)),
            (rc.top + s(12)).clamp(b.top, (b.bottom - s(height)).max(b.top)),
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
    let name = wide("Microsoft YaHei UI");
    let font = unsafe {
        CreateFontW(
            -s(14),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            DEFAULT_CHARSET as u32,
            0,
            0,
            0,
            0,
            name.as_ptr(),
        )
    };
    let ctl = |class, label: &str, extra, ex, bounds: (i32, i32, i32, i32), id| {
        let w = wide(label);
        let (x, y, wi, he) = bounds;
        let h = unsafe {
            CreateWindowExW(
                ex,
                class,
                w.as_ptr(),
                WS_CHILD | WS_VISIBLE | extra,
                s(x),
                s(y),
                s(wi),
                s(he),
                window,
                id as HMENU,
                instance,
                null(),
            )
        };
        if !h.is_null() {
            unsafe {
                SendMessageW(h, WM_SETFONT, font as usize, 1);
            }
        }
        h
    };
    let mut info = Info {
        owner,
        hwnd: window,
        list: null_mut(),
        detail: null_mut(),
        apply: null_mut(),
        font_size: null_mut(),
        row_spacing: null_mut(),
        rows: vec![],
        font,
    };
    let button = windows_sys::core::w!("BUTTON");
    let label = windows_sys::core::w!("STATIC");
    let focus;
    if archive {
        ctl(label, "选择要恢复的待办", 0, 0, (16, 12, 440, 25), 0);
        info.list = ctl(
            windows_sys::core::w!("LISTBOX"),
            "",
            LBS_NOTIFY as u32 | LBS_NOINTEGRALHEIGHT as u32 | WS_VSCROLL | WS_TABSTOP,
            WS_EX_CLIENTEDGE,
            (16, 40, 440, 147),
            LIST,
        );
        info.detail = ctl(
            windows_sys::core::w!("EDIT"),
            "",
            ES_MULTILINE as u32
                | ES_AUTOVSCROLL as u32
                | ES_READONLY as u32
                | WS_VSCROLL
                | WS_TABSTOP,
            WS_EX_CLIENTEDGE,
            (16, 200, 440, 111),
            0,
        );
        info.apply = ctl(
            button,
            "恢复到首位",
            BS_DEFPUSHBUTTON as u32 | WS_TABSTOP,
            0,
            (235, 328, 108, 32),
            RESTORE,
        );
        let close = ctl(button, "关闭", WS_TABSTOP, 0, (350, 328, 106, 32), CLOSE);
        for a in &state.archived {
            let mut detail = format!("{}\r\n\r\n归档时关联的对话（仅供查看）：\r\n", a.todo.text);
            if a.todo.attached.is_empty() {
                detail.push('无');
            }
            for c in &a.todo.attached {
                detail.push_str(&c.title);
                detail.push_str("\r\n");
            }
            let title = wide(&a.todo.text);
            unsafe {
                SendMessageW(info.list, LB_ADDSTRING, 0, title.as_ptr() as isize);
            }
            info.rows.push((a.todo.id, a.todo.text.clone(), detail));
        }
        if info.rows.is_empty() {
            unsafe {
                EnableWindow(info.apply, 0);
                SetWindowTextW(info.detail, windows_sys::core::w!("没有已归档的待办。"));
            }
            focus = close;
        } else {
            unsafe {
                SendMessageW(info.list, LB_SETCURSEL, 0, 0);
            }
            display_detail(&info);
            focus = info.list;
        }
    } else {
        let bl = |t: Theme| {
            if t == state.theme {
                format!("当前：{}", t.label())
            } else {
                t.label().to_owned()
            }
        };
        ctl(label, "看板主题", 0, 0, (16, 12, 300, 22), 0);
        focus = ctl(
            button,
            &bl(Theme::Glass),
            WS_TABSTOP,
            0,
            (16, 42, 139, 36),
            GLASS,
        );
        ctl(
            button,
            &bl(Theme::Graphite),
            WS_TABSTOP,
            0,
            (165, 42, 139, 36),
            GRAPHITE,
        );
        let combo = |title: &str, y, id, values: std::ops::RangeInclusive<i32>, selected| {
            ctl(label, title, 0, 0, (16, y + 4, 130, 23), 0);
            let h = ctl(
                windows_sys::core::w!("COMBOBOX"),
                "",
                WS_TABSTOP | WS_VSCROLL | CBS_DROPDOWNLIST as u32,
                0,
                (165, y, 139, 173),
                id,
            );
            let first = *values.start();
            for n in values {
                unsafe {
                    SendMessageW(
                        h,
                        CB_ADDSTRING,
                        0,
                        wide(&format!("{n} px")).as_ptr() as isize,
                    );
                }
            }
            unsafe {
                SendMessageW(h, CB_SETCURSEL, (selected - first) as usize, 0);
            }
            h
        };
        info.font_size = combo(
            "字号",
            100,
            FONT_SIZE,
            MIN_FONT_SIZE..=MAX_FONT_SIZE,
            state.typography.font_size,
        );
        info.row_spacing = combo(
            "行间距",
            141,
            ROW_SPACING,
            MIN_ROW_SPACING..=MAX_ROW_SPACING,
            state.typography.row_spacing,
        );
        ctl(button, "关闭", WS_TABSTOP, 0, (220, 192, 84, 31), CLOSE);
    }
    DIALOG.with(|d| *d.borrow_mut() = Some(info));
    unsafe {
        EnableWindow(owner, 0);
        ShowWindow(window, SW_SHOW);
        SetForegroundWindow(window);
        SetFocus(focus);
    }
}

fn display_detail(info: &Info) {
    let i = unsafe { SendMessageW(info.list, LB_GETCURSEL, 0, 0) };
    let text = if i >= 0 {
        info.rows.get(i as usize).map(|x| x.2.as_str())
    } else {
        None
    };
    let txt = wide(text.unwrap_or(""));
    unsafe {
        SetWindowTextW(info.detail, txt.as_ptr());
        EnableWindow(info.apply, i32::from(text.is_some()));
    }
}

pub fn handle_dialog_key(message: &MSG) -> bool {
    let dialog = DIALOG.with(|d| d.borrow().as_ref().map(|i| i.hwnd));
    if let Some(hwnd) = dialog {
        if message.message == WM_KEYDOWN
            && message.wParam == 27
            && (message.hwnd == hwnd || unsafe { IsChild(hwnd, message.hwnd) } != 0)
        {
            unsafe {
                PostMessageW(hwnd, WM_CLOSE, 0, 0);
            }
            return true;
        }
        unsafe { IsDialogMessageW(hwnd, message) != 0 }
    } else {
        false
    }
}

unsafe extern "system" fn proc(hwnd: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        match m {
            WM_COMMAND => {
                let cmd = w & 0xffff;
                let notification = (w >> 16) & 0xffff;
                let action = DIALOG.with(|d| {
                    let b = d.borrow();
                    let info = b.as_ref()?;
                    match cmd {
                        LIST if notification == LBN_SELCHANGE as usize => {
                            display_detail(info);
                            None
                        }
                        LIST | RESTORE if cmd == RESTORE || notification == LBN_DBLCLK as usize => {
                            let i = SendMessageW(info.list, LB_GETCURSEL, 0, 0);
                            info.rows
                                .get(usize::try_from(i).ok()?)
                                .map(|x| (info.owner, WM_RESTORE, x.0 as usize))
                        }
                        GLASS | GRAPHITE => {
                            Some((info.owner, WM_THEME, usize::from(cmd == GRAPHITE)))
                        }
                        FONT_SIZE | ROW_SPACING if notification == CBN_SELCHANGE as usize => {
                            let font = SendMessageW(info.font_size, CB_GETCURSEL, 0, 0);
                            let spacing = SendMessageW(info.row_spacing, CB_GETCURSEL, 0, 0);
                            if font >= 0 && spacing >= 0 {
                                PostMessageW(
                                    info.owner,
                                    WM_TYPOGRAPHY,
                                    font as usize + MIN_FONT_SIZE as usize,
                                    spacing + MIN_ROW_SPACING as isize,
                                );
                            }
                            None
                        }
                        _ => None,
                    }
                });
                if let Some((owner, msg, arg)) = action {
                    PostMessageW(owner, msg, arg, 0);
                    DestroyWindow(hwnd);
                } else if cmd == CLOSE {
                    DestroyWindow(hwnd);
                }
                0
            }
            WM_CLOSE => {
                DestroyWindow(hwnd);
                0
            }
            WM_DESTROY => {
                if let Some(info) = DIALOG.with(|d| d.borrow_mut().take()) {
                    EnableWindow(info.owner, 1);
                    SetForegroundWindow(info.owner);
                    // Child controls have completed their work; WM_NCDESTROY runs after their teardown.
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, info.font as isize);
                }
                0
            }
            WM_NCDESTROY => {
                let f = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as HFONT;
                if !f.is_null() {
                    DeleteObject(f);
                }
                DefWindowProcW(hwnd, m, w, l)
            }
            _ => DefWindowProcW(hwnd, m, w, l),
        }
    }
}
